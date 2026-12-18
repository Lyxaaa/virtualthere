//! The Rust side of the Android app: one tokio runtime, one USB/IP server, the exported devices.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::os::fd::{FromRawFd, OwnedFd};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::runtime::Runtime;
use tokio::task::JoinHandle;
use tracing::{error, info, warn};
use vt_backend_usbfs::{UsbfsDevice, diagnose_fd};
use vt_server::{Registry, Server, ServerConfig, ServerEvent};
use vt_usb::UsbDevice;

use crate::busid::{BusidAllocator, identity_key};
use crate::logbuf;

pub struct Engine {
    rt: Runtime,
    inner: Mutex<Inner>,
    busids: Mutex<BusidAllocator>,
    shared: Arc<Shared>,
}

#[derive(Default)]
struct Shared {
    listening: Mutex<Vec<String>>,
    run_error: Mutex<Option<String>>,
    last_error: Mutex<String>,
}

#[derive(Default)]
struct Inner {
    running: Option<Running>,
    devices: HashMap<String, Exported>,
}

struct Running {
    registry: Registry,
    run_task: JoinHandle<()>,
    events_task: JoinHandle<()>,
    port: u16,
    allow: Vec<String>,
}

struct Exported {
    dev: Arc<UsbfsDevice>,
    key: String,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn panic_text(p: Box<dyn std::any::Any + Send>) -> String {
    p.downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| p.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown panic".into())
}

/// Duplicate a descriptor so Java keeps its own (UsbDeviceConnection stays open).
fn dup_fd(fd: i32) -> Result<OwnedFd, String> {
    if fd < 0 {
        return Err("invalid file descriptor".into());
    }
    // SAFETY: plain fcntl on an integer; the result is wrapped immediately.
    let n = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) };
    if n < 0 {
        return Err(format!(
            "dup({fd}) failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    // SAFETY: `n` is a fresh descriptor that nothing else owns.
    Ok(unsafe { OwnedFd::from_raw_fd(n) })
}

impl Engine {
    pub fn global() -> &'static Engine {
        static ENGINE: OnceLock<Engine> = OnceLock::new();
        ENGINE.get_or_init(|| {
            logbuf::init();
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .thread_name("vt-rt")
                .enable_all()
                .build()
                .expect("tokio runtime");
            Engine {
                rt,
                inner: Mutex::new(Inner::default()),
                busids: Mutex::new(BusidAllocator::default()),
                shared: Arc::new(Shared::default()),
            }
        })
    }

    fn set_error(&self, msg: &str) {
        *lock(&self.shared.last_error) = msg.to_string();
    }

    /// Start (or restart) the USB/IP listener.
    pub fn start(&self, port: u16, allow_csv: &str) -> Result<(), String> {
        let allow: Vec<String> = allow_csv
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();
        let mut inner = lock(&self.inner);
        if let Some(r) = &inner.running {
            if !r.run_task.is_finished() && r.port == port && r.allow == allow {
                return Ok(());
            }
            self.stop_locked(&mut inner);
        }
        if port == 0 {
            return Err("port must be 1..=65535".into());
        }
        let addr = SocketAddr::from(([0, 0, 0, 0], port));
        // Fail fast with a readable error; the real bind happens inside the server.
        if let Err(e) = std::net::TcpListener::bind(addr) {
            let msg = format!("cannot listen on port {port}: {e}");
            self.set_error(&msg);
            return Err(msg);
        }
        *lock(&self.shared.run_error) = None;
        lock(&self.shared.listening).clear();

        let _enter = self.rt.enter();
        let cfg = ServerConfig {
            listen: addr,
            allow: allow.clone(),
        };
        let built = catch_unwind(AssertUnwindSafe(|| {
            let server = Server::new(cfg);
            let registry = server.registry();
            let events = registry.subscribe();
            (server, registry, events)
        }));
        let (server, registry, mut events) = match built {
            Ok(v) => v,
            Err(p) => {
                let msg = format!("server engine failed to start: {}", panic_text(p));
                error!("{msg}");
                self.set_error(&msg);
                return Err(msg);
            }
        };

        let shared = self.shared.clone();
        let run = self.rt.spawn(async move { server.run().await });
        let run_task = self.rt.spawn({
            let shared = shared.clone();
            async move {
                match run.await {
                    Ok(Ok(())) => info!("usbip server stopped"),
                    Ok(Err(e)) => {
                        error!("usbip server failed: {e:#}");
                        *lock(&shared.run_error) = Some(format!("{e:#}"));
                    }
                    Err(e) if e.is_cancelled() => info!("usbip server task cancelled"),
                    Err(e) => {
                        error!("usbip server task panicked: {e}");
                        *lock(&shared.run_error) = Some(format!("server task panicked: {e}"));
                    }
                }
            }
        });
        let events_task = self.rt.spawn({
            let shared = shared.clone();
            async move {
                loop {
                    match events.recv().await {
                        Ok(ev) => log_event(&shared, ev),
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                            warn!("dropped {n} server events")
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        });
        info!("starting usbip server on {addr}");
        inner.running = Some(Running {
            registry,
            run_task,
            events_task,
            port,
            allow,
        });
        Ok(())
    }

    fn stop_locked(&self, inner: &mut Inner) {
        if let Some(r) = inner.running.take() {
            r.run_task.abort();
            r.events_task.abort();
            info!("usbip server stopped");
        }
        for (busid, e) in inner.devices.drain() {
            info!("releasing {busid}");
            let dev = e.dev;
            self.rt.spawn(async move {
                dev.close().await;
            });
        }
        lock(&self.shared.listening).clear();
    }

    pub fn stop(&self) {
        let mut inner = lock(&self.inner);
        self.stop_locked(&mut inner);
    }

    /// Export the device behind `fd` (duplicated here). Returns its busid.
    pub fn add_device(&self, fd: i32, label: &str) -> Result<String, String> {
        let owned = dup_fd(fd)?;
        let result = self.add_device_inner(owned, label);
        if let Err(e) = &result {
            warn!("addDevice failed: {e}");
            self.set_error(e);
        }
        result
    }

    fn add_device_inner(&self, fd: OwnedFd, label: &str) -> Result<String, String> {
        let _enter = self.rt.enter();
        // Snapshot under the lock, then probe the device *without* it: probing does control
        // transfers (up to a second each) and the UI polls `status_json` from the main thread.
        let (registry, live) = {
            let inner = lock(&self.inner);
            let Some(running) = &inner.running else {
                return Err("server is not running".into());
            };
            let live: Vec<String> = inner
                .devices
                .values()
                .filter(|e| !e.dev.is_gone())
                .map(|e| e.key.clone())
                .collect();
            (running.registry.clone(), live)
        };

        // Decide the busid once the device is identified: stable per VID/PID/serial.
        let mut chosen_key = String::new();
        let dev = UsbfsDevice::from_fd_with(fd, label, |id| {
            let base = identity_key(id.vendor_id, id.product_id, id.serial.as_deref());
            let mut key = base.clone();
            if id.serial.is_none() {
                // Identical devices without a serial cannot be told apart: a second live one
                // gets its own key (and busid). With a serial, the same key is the same device
                // re-appearing, and it replaces its stale export below.
                let mut n = 2;
                while live.contains(&key) {
                    key = format!("{base}#{n}");
                    n += 1;
                }
            }
            chosen_key = key.clone();
            lock(&self.busids).busid_for(&key)
        })
        .map_err(|e| format!("cannot use the USB device: {e}"))?;
        let busid = dev.busid().to_string();

        let mut inner = lock(&self.inner);
        if inner.running.is_none() {
            return Err("server was stopped".into());
        }
        // The same device re-appeared before the old export was removed: replace it.
        if let Some(old) = inner.devices.remove(&busid) {
            let _ = catch_unwind(AssertUnwindSafe(|| registry.remove(&busid)));
            let d = old.dev;
            self.rt.spawn(async move { d.close().await });
        }
        let dev = Arc::new(dev);
        let as_dyn: Arc<dyn UsbDevice> = dev.clone();
        catch_unwind(AssertUnwindSafe(|| registry.add(as_dyn)))
            .map_err(|p| format!("registry panicked: {}", panic_text(p)))?
            .map_err(|e| e.to_string())?;
        info!("exporting {busid}: {label} ({chosen_key})");
        inner.devices.insert(
            busid.clone(),
            Exported {
                dev,
                key: chosen_key,
            },
        );
        Ok(busid)
    }

    pub fn remove_device(&self, busid: &str) -> bool {
        let mut inner = lock(&self.inner);
        let removed = inner.devices.remove(busid);
        if let Some(r) = &inner.running {
            let _ = catch_unwind(AssertUnwindSafe(|| r.registry.remove(busid)));
        }
        match removed {
            Some(e) => {
                info!("stopped exporting {busid}");
                let dev = e.dev;
                self.rt.spawn(async move { dev.close().await });
                true
            }
            None => false,
        }
    }

    /// Run the on-device ioctl self test on a duplicate of `fd`; returns a JSON report.
    pub fn diagnose(&self, fd: i32, set_alt0: bool) -> String {
        let owned = match dup_fd(fd) {
            Ok(o) => o,
            Err(e) => return json!({ "error": e }).to_string(),
        };
        let report = self.rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(30), diagnose_fd(owned, set_alt0)).await
        });
        match report {
            Ok(r) => {
                info!("diagnose: {}", r.verdict);
                serde_json::to_string(&r)
                    .unwrap_or_else(|e| json!({ "error": e.to_string() }).to_string())
            }
            Err(_) => json!({ "error": "diagnose timed out after 30 s" }).to_string(),
        }
    }

    pub fn status_json(&self) -> String {
        let inner = lock(&self.inner);
        let running = inner.running.as_ref();
        let mut exports = Vec::new();
        let mut export_error = None;
        if let Some(r) = running {
            match catch_unwind(AssertUnwindSafe(|| r.registry.list())) {
                Ok(list) => {
                    for s in list {
                        let key = inner.devices.get(&s.info.busid).map(|e| e.key.clone());
                        exports.push(json!({
                            "busid": s.info.busid,
                            "vid": format!("{:04x}", s.info.vendor_id),
                            "pid": format!("{:04x}", s.info.product_id),
                            "label": s.info.label,
                            "speed": format!("{:?}", s.info.speed),
                            "path": s.info.path,
                            "configuration": s.info.configuration_value,
                            "interfaces": s.info.interfaces.len(),
                            "attached_to": s.attached_to.map(|a| a.to_string()),
                            "key": key,
                        }));
                    }
                }
                Err(p) => export_error = Some(panic_text(p)),
            }
        }
        let is_running = running.is_some_and(|r| !r.run_task.is_finished());
        let attached: Vec<Value> = exports
            .iter()
            .filter_map(|e| e.get("attached_to").filter(|v| !v.is_null()).cloned())
            .collect();
        json!({
            "version": env!("CARGO_PKG_VERSION"),
            "running": is_running,
            "port": running.map(|r| r.port),
            "listen": *lock(&self.shared.listening),
            "run_error": *lock(&self.shared.run_error),
            "last_error": *lock(&self.shared.last_error),
            "export_error": export_error,
            "exports": exports,
            "attached": attached,
            "logs": logbuf::recent(150),
        })
        .to_string()
    }
}

fn log_event(shared: &Shared, ev: ServerEvent) {
    match ev {
        ServerEvent::Listening(a) => {
            info!("listening on {a}");
            lock(&shared.listening).push(a.to_string());
        }
        ServerEvent::DeviceAdded(i) => info!(
            "device {} exported ({:04x}:{:04x})",
            i.busid, i.vendor_id, i.product_id
        ),
        ServerEvent::DeviceRemoved { busid } => info!("device {busid} no longer exported"),
        ServerEvent::Attached { busid, client } => info!("{client} attached to {busid}"),
        ServerEvent::Detached { busid, client } => info!("{client} detached from {busid}"),
    }
}

#[cfg(test)]
mod tests {
    use std::os::fd::AsRawFd;

    use super::*;

    /// The engine is a process singleton: serialise the tests that touch it.
    static SERIAL: Mutex<()> = Mutex::new(());

    fn socket_pair() -> (OwnedFd, OwnedFd) {
        let mut fds = [0; 2];
        // SAFETY: fds has room for two descriptors; both are wrapped immediately.
        assert_eq!(
            unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, fds.as_mut_ptr()) },
            0
        );
        unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) }
    }

    #[test]
    fn status_json_is_valid_json_when_stopped() {
        let _g = lock(&SERIAL);
        let e = Engine::global();
        e.stop();
        let v: Value = serde_json::from_str(&e.status_json()).unwrap();
        assert_eq!(v["running"], false);
        assert!(v["exports"].as_array().unwrap().is_empty());
        assert!(v["logs"].is_array());
        assert!(v["listen"].is_array());
    }

    #[test]
    fn start_reports_a_busy_port_and_rejects_port_zero() {
        let _g = lock(&SERIAL);
        let e = Engine::global();
        e.stop();
        let l = std::net::TcpListener::bind("0.0.0.0:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let err = e.start(port, "").unwrap_err();
        assert!(err.contains("cannot listen"), "{err}");
        let v: Value = serde_json::from_str(&e.status_json()).unwrap();
        assert!(v["last_error"].as_str().unwrap().contains("cannot listen"));
        assert!(e.start(0, "").is_err());
    }

    #[test]
    fn start_never_panics_even_if_the_server_engine_does() {
        let _g = lock(&SERIAL);
        let e = Engine::global();
        e.stop();
        let free = std::net::TcpListener::bind("0.0.0.0:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        // Today vt-server is a todo!() stub: start returns Err instead of unwinding. Once the
        // engine is real it returns Ok. Both are fine, a panic is not.
        let r = e.start(free, "192.168.0.0/16, 10.0.0.0/8");
        let v: Value = serde_json::from_str(&e.status_json()).unwrap();
        if r.is_ok() {
            assert_eq!(v["port"], free);
        }
        e.stop();
    }

    #[test]
    fn add_device_validates_input_and_requires_a_running_server() {
        let _g = lock(&SERIAL);
        let e = Engine::global();
        e.stop();
        assert!(
            e.add_device(-1, "x")
                .unwrap_err()
                .contains("invalid file descriptor")
        );
        let (a, _b) = socket_pair();
        assert!(
            e.add_device(a.as_raw_fd(), "x")
                .unwrap_err()
                .contains("not running")
        );
        assert!(!e.remove_device("1-5"));
    }

    #[test]
    fn diagnose_reports_errors_as_json_and_never_closes_the_callers_fd() {
        let _g = lock(&SERIAL);
        let e = Engine::global();
        let (a, b) = socket_pair();
        // Nothing to read: make read() return EOF instead of blocking.
        unsafe { libc::shutdown(b.as_raw_fd(), libc::SHUT_WR) };
        let v: Value = serde_json::from_str(&e.diagnose(a.as_raw_fd(), false)).unwrap();
        assert!(v["failed"].as_u64().unwrap() >= 1, "{v}");
        assert_eq!(v["steps"][0]["name"], "read_descriptors");
        // The caller's descriptor is still open (we only closed our duplicate).
        assert!(unsafe { libc::fcntl(a.as_raw_fd(), libc::F_GETFD) } >= 0);
        let v: Value = serde_json::from_str(&e.diagnose(-5, false)).unwrap();
        assert!(v["error"].as_str().unwrap().contains("invalid"));
    }

    #[test]
    fn started_engine_answers_usbip_devlist_over_tcp() {
        use std::io::{Read, Write};
        let _g = lock(&SERIAL);
        let e = Engine::global();
        e.stop();
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        e.start(port, "").expect("engine starts");
        // The bind happens on the runtime; retry briefly.
        let mut sock = None;
        for _ in 0..50 {
            if let Ok(s) = std::net::TcpStream::connect(("127.0.0.1", port)) {
                sock = Some(s);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let mut s = sock.expect("server accepts connections");
        // OP_REQ_DEVLIST: version 0x0111, command 0x8005, status 0.
        s.write_all(&[0x01, 0x11, 0x80, 0x05, 0, 0, 0, 0]).unwrap();
        let mut reply = [0u8; 12];
        s.read_exact(&mut reply).unwrap();
        // OP_REP_DEVLIST, status 0, zero devices exported.
        assert_eq!(reply, [0x01, 0x11, 0x00, 0x05, 0, 0, 0, 0, 0, 0, 0, 0]);
        let v: Value = serde_json::from_str(&e.status_json()).unwrap();
        assert_eq!(v["running"], true, "{v}");
        assert_eq!(v["port"], port);
        e.stop();
    }

    #[test]
    fn panic_text_extracts_messages() {
        assert_eq!(panic_text(Box::new("boom")), "boom");
        assert_eq!(panic_text(Box::new(String::from("bang"))), "bang");
    }
}
