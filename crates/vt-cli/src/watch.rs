//! `virtualthere watch`: keep one remote device attached to `vhci_hcd`, reattaching after the
//! server restarts, the network drops or the device is replugged on the server.
//!
//! The kernel tells us when an attachment dies: the vhci port in `vhci_hcd.0/status` goes back to
//! free (or to the error state). We attach, poll that file, and on a drop try again with capped
//! exponential backoff, forever. On SIGTERM/SIGINT (the caller supplies the shutdown future) the
//! device is detached cleanly.

use std::future::Future;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::Result;
use tokio::time::sleep;

use crate::vhci::{
    self, Attached, PortInfo, VDEV_ST_ERROR, VDEV_ST_NOTASSIGNED, VDEV_ST_NULL, VDEV_ST_USED,
};

/// Settings for [`run`].
#[derive(Debug, Clone)]
pub struct WatchConfig {
    pub remote: String,
    pub busid: String,
    /// `/sys/devices/platform/vhci_hcd.0` (a fake directory in tests).
    pub vhci: PathBuf,
    /// Where to keep the `usbip port` records; `None` skips them.
    pub state_dir: Option<PathBuf>,
    /// How often the vhci port is checked.
    pub poll: Duration,
    /// First retry delay; it doubles up to `backoff_max`.
    pub backoff_min: Duration,
    pub backoff_max: Duration,
    /// An attachment that lasted this long resets the backoff to `backoff_min`.
    pub stable_after: Duration,
    /// A port stuck in "connected, no address yet" for this long is torn down and retried.
    pub assign_timeout: Duration,
    /// Try `modprobe vhci-hcd` once at start when the module is not loaded.
    pub modprobe: bool,
}

impl WatchConfig {
    pub fn new(remote: impl Into<String>, busid: impl Into<String>) -> Self {
        Self {
            remote: remote.into(),
            busid: busid.into(),
            vhci: PathBuf::from(vhci::VHCI_SYSFS),
            state_dir: Some(PathBuf::from(vhci::VHCI_STATE_DIR)),
            poll: Duration::from_millis(500),
            backoff_min: Duration::from_secs(1),
            backoff_max: Duration::from_secs(30),
            stable_after: Duration::from_secs(10),
            assign_timeout: Duration::from_secs(15),
            modprobe: true,
        }
    }
}

/// Doubling delay between attach attempts, capped.
#[derive(Debug, Clone)]
pub struct Backoff {
    min: Duration,
    max: Duration,
    next: Duration,
}

impl Backoff {
    pub fn new(min: Duration, max: Duration) -> Self {
        Self {
            min,
            max,
            next: min,
        }
    }

    /// The delay to wait now; the following one is twice as long, up to the cap.
    pub fn next_delay(&mut self) -> Duration {
        let d = self.next.min(self.max);
        self.next = (self.next * 2).min(self.max);
        d
    }

    pub fn reset(&mut self) {
        self.next = self.min;
    }
}

/// State of our vhci port as seen in the status file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Health {
    /// Attached, or still being assigned a USB address.
    Alive { assigned: bool },
    /// The port is free again, or now holds a different device.
    Gone,
    /// The connection broke; the port must be detached before it can be reused.
    Broken,
}

/// Judge the attachment `att` from the current status rows.
pub fn assess(ports: &[PortInfo], att: &Attached) -> Health {
    let Some(p) = ports.iter().find(|p| p.port.port == att.port) else {
        return Health::Gone;
    };
    if p.port.status == VDEV_ST_ERROR {
        return Health::Broken;
    }
    if p.port.status == VDEV_ST_NULL || p.devid != att.devid {
        return Health::Gone;
    }
    match p.port.status {
        VDEV_ST_USED => Health::Alive { assigned: true },
        VDEV_ST_NOTASSIGNED => Health::Alive { assigned: false },
        _ => Health::Gone,
    }
}

enum Outcome {
    Shutdown,
    Dropped(String),
}

/// Attach and keep attached until `shutdown` completes. Fails only for problems retrying cannot
/// fix: the vhci module is missing or the attach file is not writable. Everything else (server
/// down, device busy or unplugged, network loss) is retried forever.
pub async fn run(cfg: WatchConfig, shutdown: impl Future<Output = ()>) -> Result<()> {
    vhci::ensure_vhci(&cfg.vhci, cfg.modprobe)?;
    vhci::check_attach_access(&cfg.vhci)?;
    tokio::pin!(shutdown);

    let mut backoff = Backoff::new(cfg.backoff_min, cfg.backoff_max);
    tracing::info!(
        "watching {} on {}: will attach now and reattach whenever it drops",
        cfg.busid,
        crate::normalize_remote(&cfg.remote)
    );
    loop {
        let attempt = vhci::attach_with(
            &cfg.vhci,
            cfg.state_dir.as_deref(),
            &cfg.remote,
            &cfg.busid,
            false,
        );
        let result = tokio::select! {
            () = &mut shutdown => return Ok(()),
            r = attempt => r,
        };
        let delay;
        match result {
            Ok(att) => {
                tracing::info!(
                    "attached {} from {} on vhci port {}",
                    cfg.busid,
                    crate::normalize_remote(&cfg.remote),
                    att.port
                );
                let since = Instant::now();
                match monitor(&cfg, &att, &mut shutdown).await {
                    Outcome::Shutdown => {
                        tracing::info!("detached vhci port {}; bye", att.port);
                        return Ok(());
                    }
                    Outcome::Dropped(why) => {
                        if since.elapsed() >= cfg.stable_after {
                            backoff.reset();
                        }
                        delay = backoff.next_delay();
                        tracing::warn!("{why}; reattaching in {delay:?}");
                    }
                }
            }
            Err(e) => {
                delay = backoff.next_delay();
                tracing::warn!("cannot attach {}: {e:#}; retrying in {delay:?}", cfg.busid);
            }
        }
        tokio::select! {
            () = &mut shutdown => return Ok(()),
            () = sleep(delay) => {}
        }
    }
}

fn release(cfg: &WatchConfig, att: &Attached, detach: bool) {
    if detach && let Err(e) = vhci::detach_port(&cfg.vhci, att.port) {
        tracing::warn!("cannot detach vhci port {}: {e:#}", att.port);
    }
    if let Some(dir) = &cfg.state_dir {
        vhci::remove_record(dir, att.port);
    }
}

async fn monitor(
    cfg: &WatchConfig,
    att: &Attached,
    shutdown: &mut (impl Future<Output = ()> + Unpin),
) -> Outcome {
    let mut unassigned_since: Option<Instant> = None;
    loop {
        tokio::select! {
            () = &mut *shutdown => {
                // Detach only what is still ours; a free port needs no write.
                let ours = vhci::read_port_info(&cfg.vhci)
                    .map(|p| !matches!(assess(&p, att), Health::Gone))
                    .unwrap_or(false);
                release(cfg, att, ours);
                return Outcome::Shutdown;
            }
            () = sleep(cfg.poll) => {}
        }
        let ports = match vhci::read_port_info(&cfg.vhci) {
            Ok(p) => p,
            Err(e) => {
                release(cfg, att, false);
                return Outcome::Dropped(format!("cannot read the vhci status ({e:#})"));
            }
        };
        match assess(&ports, att) {
            Health::Alive { assigned: true } => unassigned_since = None,
            Health::Alive { assigned: false } => {
                let since = *unassigned_since.get_or_insert_with(Instant::now);
                if since.elapsed() >= cfg.assign_timeout {
                    release(cfg, att, true);
                    return Outcome::Dropped(format!(
                        "vhci port {} never finished enumerating the device",
                        att.port
                    ));
                }
            }
            Health::Gone => {
                release(cfg, att, false);
                return Outcome::Dropped(format!(
                    "{} was detached (vhci port {} is free)",
                    cfg.busid, att.port
                ));
            }
            Health::Broken => {
                release(cfg, att, true);
                return Outcome::Dropped(format!(
                    "connection to the server broke (vhci port {} in error state)",
                    att.port
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vhci::{Hub, Port};
    use std::fs;
    use std::net::SocketAddr;
    use std::path::Path;
    use std::sync::Arc;
    use tokio::sync::oneshot;
    use vt_server::sim::EchoDevice;
    use vt_server::{Server, ServerConfig};

    fn info(port: u32, status: u32, devid: u32) -> PortInfo {
        PortInfo {
            port: Port {
                hub: Hub::HighSpeed,
                port,
                status,
            },
            speed: 3,
            devid,
            local_busid: "0-0".into(),
        }
    }

    #[test]
    fn backoff_doubles_to_the_cap_and_resets() {
        let mut b = Backoff::new(Duration::from_secs(1), Duration::from_secs(30));
        let got: Vec<u64> = (0..8).map(|_| b.next_delay().as_secs()).collect();
        assert_eq!(got, [1, 2, 4, 8, 16, 30, 30, 30]);
        b.reset();
        assert_eq!(b.next_delay(), Duration::from_secs(1));
    }

    #[test]
    fn assess_follows_the_kernel_states() {
        let att = Attached {
            port: 2,
            devid: 0x0001_0005,
        };
        let alive = |s| assess(&[info(0, 4, 0), info(2, s, 0x0001_0005)], &att);
        assert_eq!(alive(VDEV_ST_USED), Health::Alive { assigned: true });
        assert_eq!(
            alive(VDEV_ST_NOTASSIGNED),
            Health::Alive { assigned: false }
        );
        assert_eq!(alive(VDEV_ST_NULL), Health::Gone);
        assert_eq!(alive(VDEV_ST_ERROR), Health::Broken);
        // Port reused for another device (someone ran usbip detach + attach): not ours any more.
        assert_eq!(
            assess(&[info(2, VDEV_ST_USED, 0x0001_0009)], &att),
            Health::Gone
        );
        assert_eq!(assess(&[], &att), Health::Gone);
    }

    /// A stand-in for the kernel: watches the fake `attach` and `detach` files and keeps the
    /// fake `status` file the way vhci_hcd would.
    struct FakeKernel {
        dir: PathBuf,
    }

    impl FakeKernel {
        fn new(dir: &Path) -> Self {
            fs::create_dir_all(dir).unwrap();
            let k = Self { dir: dir.into() };
            fs::write(dir.join("attach"), "").unwrap();
            fs::write(dir.join("detach"), "").unwrap();
            k.set_status(&[]);
            k
        }

        /// Rewrite the status file; `used` lists (port, devid) pairs, every other port is free.
        fn set_status(&self, used: &[(u32, u32)]) {
            let mut text = String::from("hub port sta spd dev      sockfd local_busid\n");
            for hub in ["hs", "ss"] {
                for n in 0..4 {
                    let port = if hub == "hs" { n } else { n + 4 };
                    match used.iter().find(|(p, _)| *p == port) {
                        Some((_, devid)) => {
                            text += &format!("{hub}  {port:04} 006 003 {devid:08x} 000003 1-1\n")
                        }
                        None => text += &format!("{hub}  {port:04} 004 000 00000000 000000 0-0\n"),
                    }
                }
            }
            fs::write(self.dir.join("status"), text).unwrap();
        }

        fn attaches(&self) -> Vec<String> {
            fs::read_to_string(self.dir.join("attach"))
                .unwrap()
                .lines()
                .map(str::to_owned)
                .collect()
        }
    }

    /// Serve the kernel side until the test ends: an `attach` write marks the port used.
    fn run_fake_kernel(k: Arc<FakeKernel>) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let stamp = |name: &str| {
                let p = k.dir.join(name);
                (
                    fs::metadata(&p).and_then(|m| m.modified()).ok(),
                    fs::read_to_string(&p).unwrap_or_default(),
                )
            };
            let mut seen = stamp("attach");
            let mut detached = stamp("detach");
            loop {
                sleep(Duration::from_millis(5)).await;
                let now = stamp("attach");
                if !now.1.is_empty() && now != seen {
                    let a = now.1.clone();
                    seen = now;
                    let f: Vec<&str> = a.split_whitespace().collect();
                    let (port, devid): (u32, u32) = (f[0].parse().unwrap(), f[2].parse().unwrap());
                    k.set_status(&[(port, devid)]);
                }
                let d = stamp("detach");
                if !d.1.is_empty() && d != detached {
                    detached = d;
                    k.set_status(&[]);
                }
            }
        })
    }

    async fn wait_for(what: &str, mut cond: impl FnMut() -> bool) {
        for _ in 0..600 {
            if cond() {
                return;
            }
            sleep(Duration::from_millis(10)).await;
        }
        panic!("timed out waiting for {what}");
    }

    fn start_server(addr: SocketAddr) -> tokio::task::JoinHandle<()> {
        let server = Server::new(ServerConfig {
            listen: addr,
            allow: vec![],
        });
        server
            .registry()
            .add(Arc::new(EchoDevice::new("1-1")))
            .unwrap();
        tokio::spawn(async move {
            let _ = server.run().await;
        })
    }

    #[tokio::test]
    async fn reattaches_after_drop_and_server_restart_then_detaches_on_shutdown() {
        let tmp = std::env::temp_dir().join(format!("vt-watch-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let vhci_dir = tmp.join("vhci_hcd.0");
        let state_dir = tmp.join("state");
        let kernel = Arc::new(FakeKernel::new(&vhci_dir));
        let _k = run_fake_kernel(kernel.clone());

        // Pick a free port, then serve on it (restartable on the same address).
        let addr = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap()
        };
        let mut server = start_server(addr);

        let mut cfg = WatchConfig::new(addr.to_string(), "1-1");
        cfg.vhci = vhci_dir.clone();
        cfg.state_dir = Some(state_dir.clone());
        cfg.poll = Duration::from_millis(20);
        cfg.backoff_min = Duration::from_millis(40);
        cfg.backoff_max = Duration::from_millis(160);
        cfg.modprobe = false;
        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        let watcher = tokio::spawn(run(cfg, async move {
            let _ = stop_rx.await;
        }));

        // 1. first attach, with the `usbip port` record
        let is_used = || {
            fs::read_to_string(vhci_dir.join("status"))
                .map(|s| s.contains(" 006 "))
                .unwrap_or(false)
        };
        wait_for("first attach", || kernel.attaches().len() == 1 && is_used()).await;
        let attach: Vec<String> = kernel.attaches()[0]
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        assert_eq!(attach[0], "0", "first free high-speed port");
        let record = fs::read_to_string(state_dir.join("port0")).unwrap();
        assert_eq!(record, format!("127.0.0.1 {} 1-1\n", addr.port()));

        // 2. the kernel reports the port free (network blip): reattached on the same port
        kernel.set_status(&[]);
        wait_for("port free", || !is_used()).await;
        wait_for("reattach after drop", is_used).await;

        // 3. server goes away and the connection breaks: attempts fail, then succeed again
        server.abort();
        let _ = (&mut server).await;
        kernel.set_status(&[]);
        sleep(Duration::from_millis(400)).await; // several refused attempts
        assert!(!is_used(), "cannot be attached while the server is down");
        assert!(!watcher.is_finished(), "watch keeps running");
        let _server = start_server(addr);
        wait_for("reattach after server restart", is_used).await;

        // 4. SIGTERM-style shutdown: detach, drop the record, exit Ok
        stop_tx.send(()).unwrap();
        let r = tokio::time::timeout(Duration::from_secs(5), watcher)
            .await
            .expect("watch exits promptly")
            .unwrap();
        r.unwrap();
        assert_eq!(fs::read_to_string(vhci_dir.join("detach")).unwrap(), "0");
        assert!(!state_dir.join("port0").exists(), "record removed");
        fs::remove_dir_all(&tmp).unwrap();
    }

    #[tokio::test]
    async fn error_state_port_is_detached_before_retrying() {
        let tmp = std::env::temp_dir().join(format!("vt-watch-err-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let vhci_dir = tmp.join("vhci_hcd.0");
        let kernel = Arc::new(FakeKernel::new(&vhci_dir));
        let _k = run_fake_kernel(kernel.clone());
        let addr = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap()
        };
        let _server = start_server(addr);
        let mut cfg = WatchConfig::new(addr.to_string(), "1-1");
        cfg.vhci = vhci_dir.clone();
        cfg.state_dir = None;
        cfg.poll = Duration::from_millis(20);
        cfg.backoff_min = Duration::from_millis(30);
        cfg.backoff_max = Duration::from_millis(60);
        cfg.modprobe = false;
        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        let watcher = tokio::spawn(run(cfg, async move {
            let _ = stop_rx.await;
        }));
        wait_for("attach", || {
            fs::read_to_string(vhci_dir.join("status")).is_ok_and(|s| s.contains(" 006 "))
        })
        .await;
        // Port 0 goes to the error state (what vhci_hcd shows after a socket error).
        let status = fs::read_to_string(vhci_dir.join("status"))
            .unwrap()
            .replacen("006 003", "007 003", 1);
        fs::write(vhci_dir.join("status"), status).unwrap();
        wait_for("detach written for the broken port", || {
            fs::read_to_string(vhci_dir.join("detach")).unwrap() == "0"
        })
        .await;
        stop_tx.send(()).unwrap();
        watcher.await.unwrap().unwrap();
        fs::remove_dir_all(&tmp).unwrap();
    }

    #[tokio::test]
    async fn missing_vhci_or_permissions_are_reported_not_retried() {
        let cfg = WatchConfig {
            vhci: PathBuf::from("/nonexistent/vhci_hcd.0"),
            modprobe: false,
            ..WatchConfig::new("127.0.0.1", "1-1")
        };
        let e = run(cfg, std::future::pending())
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("not loaded"), "{e}");
    }
}
