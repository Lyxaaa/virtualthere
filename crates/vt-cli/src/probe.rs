//! Class-appropriate self tests run by `virtualthere probe`.
//!
//! The tests only run against VirtualThere's own simulated devices (recognised by their serial
//! number string) or when forced with `--test`; unknown real devices are enumerated but never
//! written to.

use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use rand::Rng;
use tokio::sync::mpsc;
use vt_client::{ClientError, Device};
use vt_server::sim::gamepad::{self, Report, parse_report};

/// Time allowed for any single URB in a test.
const URB_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum TestKind {
    /// Pick from the device's serial number (simulated devices only), else do nothing.
    Auto,
    Echo,
    Gamepad,
    None,
}

/// Decide which test applies to the device behind `dev`.
pub async fn detect(dev: &Device) -> Result<TestKind> {
    let dd = dev.get_device_descriptor().await?;
    if dd.serial_index == 0 {
        return Ok(TestKind::None);
    }
    let serial = dev
        .get_string(dd.serial_index, 0x0409)
        .await
        .unwrap_or_default();
    Ok(if serial.starts_with("VT-SIM-ECHO") {
        TestKind::Echo
    } else if serial.starts_with("VT-SIM-GAMEPAD") {
        TestKind::Gamepad
    } else {
        TestKind::None
    })
}

async fn timed<T>(what: &str, fut: impl Future<Output = Result<T, ClientError>>) -> Result<T> {
    match tokio::time::timeout(URB_TIMEOUT, fut).await {
        Ok(r) => r.with_context(|| what.to_owned()),
        Err(_) => bail!("{what}: no completion within {URB_TIMEOUT:?}"),
    }
}

fn summarize(samples: &[Duration]) -> String {
    let min = samples.iter().min().copied().unwrap_or_default();
    let max = samples.iter().max().copied().unwrap_or_default();
    let avg = samples.iter().sum::<Duration>() / samples.len().max(1) as u32;
    format!(
        "min {:.3} ms / avg {:.3} ms / max {:.3} ms over {} samples",
        min.as_secs_f64() * 1e3,
        avg.as_secs_f64() * 1e3,
        max.as_secs_f64() * 1e3,
        samples.len()
    )
}

/// Bulk loopback: write random buffers to OUT EP1, read them back from IN EP1, compare byte for
/// byte. The first buffer is 4 KiB; a few odd sizes around packet boundaries follow.
pub async fn echo(dev: &Device) -> Result<()> {
    let mut rng = rand::rng();
    let mut latencies = Vec::new();
    for size in [4096usize, 1, 63, 64, 65, 511, 512, 513, 1500] {
        let mut sent = vec![0u8; size];
        rng.fill(&mut sent[..]);

        let t0 = Instant::now();
        let n = timed("bulk OUT", dev.transfer_out(1, sent.clone())).await?;
        ensure!(n as usize == size, "bulk OUT accepted {n} of {size} bytes");

        let mut got = Vec::with_capacity(size);
        while got.len() < size {
            let chunk = timed("bulk IN", dev.transfer_in(1, (size - got.len()) as u32)).await?;
            ensure!(!chunk.is_empty(), "bulk IN returned no data");
            got.extend_from_slice(&chunk);
        }
        latencies.push(t0.elapsed());
        if got != sent {
            let first = got.iter().zip(&sent).position(|(a, b)| a != b);
            bail!("echo MISMATCH for {size}-byte buffer (first differing byte: {first:?})");
        }
        println!(
            "echo: {size:>5} bytes OUT -> IN, byte-for-byte match ({:.3} ms)",
            latencies
                .last()
                .map(|d| d.as_secs_f64() * 1e3)
                .unwrap_or(0.0)
        );
    }
    println!("echo: round trip {}", summarize(&latencies));
    Ok(())
}

/// Read `reports` input reports from interrupt IN EP1, then send `rumbles` random interrupt OUT
/// packets and check each one comes back in an IN report. Prints round-trip latency.
pub async fn gamepad(dev: &Device, reports: usize, rumbles: usize) -> Result<()> {
    // A background reader keeps an interrupt IN URB pending at all times, like a real driver.
    let (tx, mut rx) = mpsc::unbounded_channel::<(Instant, Result<Vec<u8>, ClientError>)>();
    let reader = {
        let dev = dev.clone();
        tokio::spawn(async move {
            loop {
                let r = dev.transfer_in(1, 64).await;
                let failed = r.is_err();
                if tx.send((Instant::now(), r)).is_err() || failed {
                    break;
                }
            }
        })
    };
    let result = gamepad_inner(dev, &mut rx, reports, rumbles).await;
    reader.abort();
    result
}

async fn recv(
    rx: &mut mpsc::UnboundedReceiver<(Instant, Result<Vec<u8>, ClientError>)>,
) -> Result<(Instant, Report)> {
    let (at, raw) = tokio::time::timeout(URB_TIMEOUT, rx.recv())
        .await
        .context("no input report within the timeout")?
        .context("report reader ended")?;
    let raw = raw.context("interrupt IN failed")?;
    let report = parse_report(&raw)
        .with_context(|| format!("malformed input report ({} bytes)", raw.len()))?;
    Ok((at, report))
}

async fn gamepad_inner(
    dev: &Device,
    rx: &mut mpsc::UnboundedReceiver<(Instant, Result<Vec<u8>, ClientError>)>,
    reports: usize,
    rumbles: usize,
) -> Result<()> {
    ensure!(reports >= 2, "need at least 2 reports");
    let started = Instant::now();
    let mut prev: Option<Report> = None;
    for _ in 0..reports {
        let (_, r) = recv(rx).await?;
        if let Some(p) = &prev {
            ensure!(
                r.counter == p.counter.wrapping_add(1),
                "report counter jumped from {} to {}",
                p.counter,
                r.counter
            );
            ensure!(
                r.timestamp_us >= p.timestamp_us,
                "report timestamps went backwards"
            );
        }
        ensure!(
            r.rumble.is_none(),
            "unexpected rumble echo before any rumble was sent"
        );
        prev = Some(r);
    }
    let elapsed = started.elapsed();
    println!(
        "gamepad: {reports} input reports, counters contiguous, {:.1} reports/s ({} bytes each)",
        reports as f64 / elapsed.as_secs_f64(),
        gamepad::REPORT_LEN
    );

    let mut rng = rand::rng();
    let mut rtts = Vec::new();
    for round in 0..rumbles {
        let mut rumble = [0u8; 8];
        rng.fill(&mut rumble);
        rumble[0] = round as u8; // distinguishes consecutive rounds
        let t0 = Instant::now();
        let n = timed(
            "interrupt OUT (rumble)",
            dev.transfer_out(1, rumble.to_vec()),
        )
        .await?;
        ensure!(n == 8, "interrupt OUT accepted {n} of 8 bytes");
        let echoed = loop {
            let (at, r) = recv(rx).await?;
            if let Some(e) = r.rumble {
                break (at, e);
            }
        };
        ensure!(
            echoed.1 == rumble,
            "rumble MISMATCH in round {round}: sent {rumble:02x?}, got {:02x?}",
            echoed.1
        );
        rtts.push(echoed.0.duration_since(t0));
    }
    println!(
        "gamepad: {rumbles} rumble packets echoed intact; round trip {}",
        summarize(&rtts)
    );
    Ok(())
}
