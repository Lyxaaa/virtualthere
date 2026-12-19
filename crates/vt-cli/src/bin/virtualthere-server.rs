//! `virtualthere-server`: export USB devices over USB/IP.

use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::{Parser, ValueEnum};
use vt_backend_usbfs::{LinuxUsbEntry, UsbfsDevice, list_linux_devices};
use vt_cli::export::{self, Exporter};
use vt_server::sim::{CdcAcmDevice, EchoDevice, GamepadDevice, Xbox360Device};
use vt_server::{Registry, Server, ServerConfig, ServerEvent};
use vt_usb::UsbDevice;

#[derive(Parser)]
#[command(version, about = "VirtualThere USB/IP server")]
struct Args {
    /// Address to listen on.
    #[arg(long, default_value = "0.0.0.0:3240")]
    listen: SocketAddr,
    /// Only accept clients from this network (repeatable), e.g. 192.168.1.0/24.
    #[arg(long = "allow", value_name = "CIDR")]
    allow: Vec<String>,
    /// Export a simulated device (repeatable): `echo`, `gamepad`, `cdc-acm` or `xbox360`. They get busids 1-1, 1-2, ...
    /// in the order given.
    #[arg(long = "sim", value_enum, value_name = "KIND")]
    sim: Vec<SimKind>,
    /// Export a real USB device through Linux usbfs (repeatable). SPEC is a sysfs busid
    /// (`1-2`, `3-1.4`), a `VID:PID` pair in hex (`045e:02fe`) or a `/dev/bus/usb/BBB/DDD` path.
    /// No root needed when a udev rule gives this user read/write access to the device node.
    /// The server keeps running while the device is absent and exports it again whenever it is
    /// plugged back in (a `VID:PID` spec keeps the busid it was first exported under).
    #[arg(long = "usb", value_name = "SPEC")]
    usb: Vec<String>,
    /// How often to look for `--usb` devices that were plugged in, unplugged or replugged
    /// (seconds; 0 turns hotplug tracking off).
    #[arg(long, value_name = "SECS", default_value_t = 2)]
    rescan: u64,
    /// List the local USB devices that `--usb` can export, then exit.
    #[arg(long)]
    list_usb: bool,
}

#[derive(Clone, Copy, ValueEnum)]
enum SimKind {
    Echo,
    Gamepad,
    CdcAcm,
    Xbox360,
}

fn add_sims(registry: &Registry, sims: &[SimKind]) -> Result<()> {
    for (i, kind) in sims.iter().enumerate() {
        let busid = format!("1-{}", i + 1);
        let device: Arc<dyn vt_usb::UsbDevice> = match kind {
            SimKind::Echo => Arc::new(EchoDevice::new(&busid)),
            SimKind::Gamepad => Arc::new(GamepadDevice::new(&busid)),
            SimKind::CdcAcm => Arc::new(CdcAcmDevice::new(&busid)),
            SimKind::Xbox360 => Arc::new(Xbox360Device::new(&busid)),
        };
        registry
            .add(device)
            .with_context(|| format!("cannot export simulated device {busid}"))?;
    }
    Ok(())
}

/// Open one local device for export through usbfs.
fn open_usbfs(entry: &LinuxUsbEntry, busid: &str) -> io::Result<Arc<dyn UsbDevice>> {
    let device = UsbfsDevice::open_path_as(&entry.path, busid, entry.label())?;
    Ok(Arc::new(device))
}

/// Parse the `--usb` specs and export what is connected now. Devices that are missing, or that
/// come and go later, are handled by [`rescan_forever`].
fn start_real_backends(registry: &Registry, specs: &[String]) -> Result<Exporter> {
    let devices = list_linux_devices();
    let specs = specs
        .iter()
        .map(|s| export::parse_spec(s, &devices))
        .collect::<Result<Vec<_>>>()?;
    let mut exporter = Exporter::new(specs);
    exporter.reconcile(registry, &devices, &mut open_usbfs, true)?;
    Ok(exporter)
}

/// Poll sysfs and re-export devices as they are plugged, unplugged and replugged.
async fn rescan_forever(registry: Registry, mut exporter: Exporter, every: Duration) {
    let mut tick = tokio::time::interval(every);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    tick.tick().await; // the first tick is immediate; start_real_backends just scanned
    loop {
        tick.tick().await;
        let devices = match tokio::task::spawn_blocking(list_linux_devices).await {
            Ok(d) => d,
            Err(_) => continue,
        };
        // UsbfsDevice::open_path_as needs the runtime this task runs on.
        if let Err(e) = exporter.reconcile(&registry, &devices, &mut open_usbfs, false) {
            tracing::warn!("rescan failed: {e:#}");
        }
    }
}

fn print_local_devices() {
    let devices = list_linux_devices();
    if devices.is_empty() {
        println!("no USB devices found in /sys/bus/usb/devices");
    }
    for e in devices {
        let access = if std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&e.path)
            .is_ok()
        {
            "ok"
        } else {
            "no access"
        };
        let kind = if e.is_hub() { " [hub]" } else { "" };
        println!(
            "{:<10} {:04x}:{:04x}  {:<9} {}{}",
            e.busid,
            e.vendor_id,
            e.product_id,
            access,
            e.label(),
            kind
        );
    }
}

/// Resolves on SIGINT or SIGTERM (systemd stops services with SIGTERM).
async fn termination() {
    use tokio::signal::unix::{SignalKind, signal};
    let (Ok(mut term), Ok(mut int)) = (
        signal(SignalKind::terminate()),
        signal(SignalKind::interrupt()),
    ) else {
        return std::future::pending().await;
    };
    tokio::select! {
        _ = term.recv() => {}
        _ = int.recv() => {}
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    vt_cli::init_tracing("info");
    let args = Args::parse();
    if args.list_usb {
        print_local_devices();
        return Ok(());
    }

    let server = Server::new(ServerConfig {
        listen: args.listen,
        allow: args.allow,
    });
    let registry = server.registry();
    add_sims(&registry, &args.sim)?;
    let exporter = start_real_backends(&registry, &args.usb)?;
    if !exporter.is_empty() && args.rescan > 0 {
        tokio::spawn(rescan_forever(
            registry.clone(),
            exporter,
            Duration::from_secs(args.rescan),
        ));
    }
    if registry.list().is_empty() && args.usb.is_empty() {
        tracing::warn!(
            "no devices exported; pass --usb SPEC to export a real device or --sim echo|gamepad|cdc-acm|xbox360 for a simulated one"
        );
    }

    let mut events = registry.subscribe();
    tokio::spawn(async move {
        loop {
            match events.recv().await {
                Ok(ServerEvent::Listening(a)) => tracing::info!("listening on {a}"),
                Ok(ServerEvent::DeviceAdded(d)) => {
                    tracing::info!(
                        "exporting {} {:04x}:{:04x} ({})",
                        d.busid,
                        d.vendor_id,
                        d.product_id,
                        d.label
                    )
                }
                Ok(ServerEvent::DeviceRemoved { busid }) => {
                    tracing::info!("device {busid} removed")
                }
                Ok(ServerEvent::Attached { busid, client }) => {
                    tracing::info!("{busid} attached by {client}")
                }
                Ok(ServerEvent::Detached { busid, client }) => {
                    tracing::info!("{busid} detached from {client}")
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    tracing::warn!("{n} events dropped")
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });

    tokio::select! {
        r = server.run() => r,
        () = termination() => {
            tracing::info!("shutting down");
            Ok(())
        }
    }
}
