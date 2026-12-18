//! End to end: real server engine + simulated devices + the probe tests and the real binaries.

use std::net::SocketAddr;
use std::process::Command;
use std::sync::Arc;

use futures::future::BoxFuture;
use vt_cli::probe;
use vt_server::sim::{EchoDevice, GamepadDevice};
use vt_server::{Server, ServerConfig};
use vt_usb::{DeviceInfo, UrbRequest, UrbResult, UsbDevice};

/// An echo device that flips one bit of every IN payload, to prove the probe notices.
struct Corrupting(EchoDevice);

impl UsbDevice for Corrupting {
    fn info(&self) -> DeviceInfo {
        self.0.info()
    }
    fn active_config_descriptor(&self) -> Vec<u8> {
        self.0.active_config_descriptor()
    }
    fn open(&self) -> BoxFuture<'_, Result<(), i32>> {
        self.0.open()
    }
    fn close(&self) -> BoxFuture<'_, ()> {
        self.0.close()
    }
    fn submit(&self, urb: UrbRequest) -> BoxFuture<'static, UrbResult> {
        let is_bulk_in = urb.endpoint == 1 && urb.direction == vt_usb::Direction::In;
        let fut = self.0.submit(urb);
        Box::pin(async move {
            let mut r = fut.await;
            if is_bulk_in && let Some(b) = r.data.get_mut(0) {
                *b ^= 0x01;
            }
            r
        })
    }
    fn set_configuration(&self, v: u8) -> BoxFuture<'_, i32> {
        self.0.set_configuration(v)
    }
    fn set_interface(&self, i: u8, a: u8) -> BoxFuture<'_, i32> {
        self.0.set_interface(i, a)
    }
    fn clear_halt(&self, e: u8) -> BoxFuture<'_, i32> {
        self.0.clear_halt(e)
    }
    fn reset(&self) -> BoxFuture<'_, i32> {
        self.0.reset()
    }
}

async fn serve() -> SocketAddr {
    let devices: Vec<Arc<dyn UsbDevice>> = vec![
        Arc::new(EchoDevice::new("1-1")),
        Arc::new(GamepadDevice::new("1-2")),
        Arc::new(Corrupting(EchoDevice::new("1-3"))),
    ];
    let server = Server::new(ServerConfig {
        listen: SocketAddr::from(([127, 0, 0, 1], 0)),
        allow: vec![],
    });
    for d in devices {
        server.registry().add(d).unwrap();
    }
    let bound = server.bind().await.unwrap();
    let addr = bound.local_addr();
    tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    addr
}

#[tokio::test]
async fn probe_functions_pass_on_sims_and_fail_on_corruption() {
    let addr = serve().await;

    let echo = vt_client::import(addr, "1-1").await.unwrap();
    assert_eq!(probe::detect(&echo).await.unwrap(), probe::TestKind::Echo);
    probe::echo(&echo).await.unwrap();

    let pad = vt_client::import(addr, "1-2").await.unwrap();
    assert_eq!(probe::detect(&pad).await.unwrap(), probe::TestKind::Gamepad);
    probe::gamepad(&pad, 30, 5).await.unwrap();

    let bad = vt_client::import(addr, "1-3").await.unwrap();
    let err = probe::echo(&bad).await.unwrap_err().to_string();
    assert!(err.contains("MISMATCH"), "{err}");
}

fn run_bin(args: Vec<String>) -> (bool, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_virtualthere"))
        .args(args)
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.success(), text)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn virtualthere_binary_exit_codes() {
    let addr = serve().await;
    let remote = addr.to_string();
    let run = |args: &'static [&'static str]| {
        let mut v: Vec<String> = args.iter().map(|s| s.to_string()).collect();
        v.extend(["-r".into(), remote.clone()]);
        tokio::task::spawn_blocking(move || run_bin(v))
    };

    let (ok, out) = run(&["list"]).await.unwrap();
    assert!(ok, "{out}");
    assert!(
        out.contains("1-1") && out.contains("1209:0001") && out.contains("045e:02fe"),
        "{out}"
    );

    let (ok, out) = run(&["probe", "-b", "1-1"]).await.unwrap();
    assert!(
        ok && out.contains("PROBE OK") && out.contains("4096 bytes OUT -> IN, byte-for-byte match"),
        "{out}"
    );

    let (ok, out) = run(&["probe", "-b", "1-2"]).await.unwrap();
    assert!(
        ok && out.contains("rumble packets echoed intact") && out.contains("min"),
        "{out}"
    );

    let (ok, out) = run(&["probe", "-b", "1-3"]).await.unwrap();
    assert!(
        !ok && out.contains("MISMATCH"),
        "corrupting device must fail the probe: {out}"
    );

    let (ok, out) = run(&["probe", "-b", "7-7"]).await.unwrap();
    assert!(!ok && out.contains("no such device"), "{out}");
}
