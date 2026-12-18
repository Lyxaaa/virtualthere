//! Engine tests over real loopback TCP sockets, driven by the `vt-client` userspace client.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicI32, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::BoxFuture;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{Notify, mpsc};
use vt_client::{ClientError, Device, UrbSpec};
use vt_server::{Registry, Server, ServerConfig, ServerEvent};
use vt_usb::{
    DeviceInfo, Direction, InterfaceInfo, Speed, TransferType, UrbRequest, UrbResult, UsbDevice,
    status,
};

// ------------------------------------------------------------------------------ test device

const DEVICE_DESCRIPTOR: [u8; 18] = [
    18, 1, 0, 2, 0xff, 0, 0, 64, 0x34, 0x12, 0x78, 0x56, 0, 1, 0, 0, 0, 1,
];

/// interface 0: alt 0 = interrupt IN 0x81, bulk OUT 0x02, bulk IN 0x82, bulk IN 0x83;
///              alt 1 = bulk IN 0x84.
fn config_descriptor() -> Vec<u8> {
    let mut v = vec![9, 2, 0, 0, 1, 1, 0, 0x80, 50];
    v.extend([9, 4, 0, 0, 4, 0xff, 0, 0, 0]);
    v.extend([7, 5, 0x81, 3, 64, 0, 1]);
    v.extend([7, 5, 0x02, 2, 0, 2, 0]);
    v.extend([7, 5, 0x82, 2, 0, 2, 0]);
    v.extend([7, 5, 0x83, 2, 0, 2, 0]);
    v.extend([9, 4, 0, 1, 1, 0xff, 0, 0, 0]);
    v.extend([7, 5, 0x84, 2, 0, 2, 0]);
    let total = v.len() as u16;
    v[2..4].copy_from_slice(&total.to_le_bytes());
    v
}

#[derive(Default)]
struct Probe {
    /// Names of trait calls, in order ("set_configuration(2)", "submit-control", ...).
    calls: Mutex<Vec<String>>,
    /// Number of submit futures that were dropped before completing.
    cancelled: AtomicUsize,
    opens: AtomicUsize,
    closes: AtomicUsize,
    open_errno: AtomicI32,
    alt: AtomicU8,
    /// Number of submit futures that have started running (reached the backend).
    started: AtomicUsize,
    /// Per-seqnum gates for URBs on endpoint 3 submitted with `interval == -1`.
    gates: Mutex<HashMap<u32, Arc<Notify>>>,
}

impl Probe {
    fn log(&self, s: impl Into<String>) {
        self.calls.lock().unwrap().push(s.into());
    }
    fn gate(&self, seq: u32) -> Arc<Notify> {
        self.gates.lock().unwrap().entry(seq).or_default().clone()
    }
    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

struct DropGuard(Arc<Probe>, bool);
impl Drop for DropGuard {
    fn drop(&mut self) {
        if !self.1 {
            self.0.cancelled.fetch_add(1, Ordering::SeqCst);
        }
    }
}

struct TestDevice {
    busid: String,
    probe: Arc<Probe>,
    out_tx: mpsc::UnboundedSender<Vec<u8>>,
    out_rx: Arc<tokio::sync::Mutex<mpsc::UnboundedReceiver<Vec<u8>>>>,
}

impl TestDevice {
    fn new(busid: &str) -> (Arc<Self>, Arc<Probe>) {
        let probe = Arc::new(Probe::default());
        let (tx, rx) = mpsc::unbounded_channel();
        let dev = Arc::new(Self {
            busid: busid.into(),
            probe: probe.clone(),
            out_tx: tx,
            out_rx: Arc::new(tokio::sync::Mutex::new(rx)),
        });
        (dev, probe)
    }
}

impl UsbDevice for TestDevice {
    fn info(&self) -> DeviceInfo {
        DeviceInfo {
            busid: self.busid.clone(),
            path: "test/device".into(),
            busnum: 1,
            devnum: 7,
            speed: Speed::High,
            vendor_id: 0x1234,
            product_id: 0x5678,
            bcd_device: 0x0100,
            device_class: 0xff,
            device_subclass: 0,
            device_protocol: 0,
            configuration_value: 1,
            num_configurations: 1,
            interfaces: vec![InterfaceInfo {
                class: 0xff,
                subclass: 0,
                protocol: 0,
            }],
            label: "test".into(),
        }
    }

    fn active_config_descriptor(&self) -> Vec<u8> {
        config_descriptor()
    }

    fn open(&self) -> BoxFuture<'_, Result<(), i32>> {
        Box::pin(async move {
            self.probe.opens.fetch_add(1, Ordering::SeqCst);
            match self.probe.open_errno.load(Ordering::SeqCst) {
                0 => Ok(()),
                e => Err(e),
            }
        })
    }

    fn close(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            self.probe.closes.fetch_add(1, Ordering::SeqCst);
        })
    }

    fn submit(&self, urb: UrbRequest) -> BoxFuture<'static, UrbResult> {
        let probe = self.probe.clone();
        let tx = self.out_tx.clone();
        let rx = self.out_rx.clone();
        Box::pin(async move {
            probe.started.fetch_add(1, Ordering::SeqCst);
            let mut guard = DropGuard(probe.clone(), false);
            let result = match (urb.endpoint, urb.direction) {
                (0, _) => {
                    probe.log(format!(
                        "submit-control-{:02x}-{:02x}",
                        urb.setup[0], urb.setup[1]
                    ));
                    if urb.setup[0] == 0x80 && urb.setup[1] == 6 {
                        UrbResult::input(
                            DEVICE_DESCRIPTOR[..(urb.length as usize).min(18)].to_vec(),
                        )
                    } else {
                        UrbResult::output(0)
                    }
                }
                (1, Direction::In) => {
                    assert_eq!(urb.transfer_type, TransferType::Interrupt);
                    std::future::pending::<UrbResult>().await
                }
                (2, Direction::Out) => {
                    assert_eq!(urb.transfer_type, TransferType::Bulk);
                    let _ = tx.send(urb.data.clone());
                    UrbResult::output(urb.data.len() as u32)
                }
                (2, Direction::In) => {
                    let data = rx.lock().await.recv().await.unwrap_or_default();
                    UrbResult::input(data)
                }
                (3, Direction::In) if urb.interval < 0 => {
                    probe.gate(urb.seqnum).notified().await;
                    UrbResult::input(vec![1, 2, 3, 4])
                }
                (3, Direction::In) => {
                    // delay in microseconds carried in `interval`
                    tokio::time::sleep(Duration::from_micros(urb.interval.max(0) as u64)).await;
                    UrbResult::input(vec![1, 2, 3, 4])
                }
                (4, Direction::In) => UrbResult::input(vec![0xaa]),
                _ => UrbResult::status(status::STALL),
            };
            guard.1 = true;
            result
        })
    }

    fn set_configuration(&self, value: u8) -> BoxFuture<'_, i32> {
        Box::pin(async move {
            self.probe.log(format!("set_configuration({value})"));
            if value > 1 { status::INVALID } else { 0 }
        })
    }

    fn set_interface(&self, interface: u8, alt: u8) -> BoxFuture<'_, i32> {
        Box::pin(async move {
            self.probe.log(format!("set_interface({interface},{alt})"));
            self.probe.alt.store(alt, Ordering::SeqCst);
            0
        })
    }

    fn clear_halt(&self, endpoint_address: u8) -> BoxFuture<'_, i32> {
        Box::pin(async move {
            self.probe
                .log(format!("clear_halt({endpoint_address:#04x})"));
            0
        })
    }

    fn reset(&self) -> BoxFuture<'_, i32> {
        Box::pin(async move {
            self.probe.log("reset");
            0
        })
    }
}

// ------------------------------------------------------------------------------ harness

struct Harness {
    addr: SocketAddr,
    registry: Registry,
    _server: tokio::task::JoinHandle<()>,
}

async fn start(allow: &[&str], devices: Vec<Arc<dyn UsbDevice>>) -> Harness {
    let server = Server::new(ServerConfig {
        listen: SocketAddr::from(([127, 0, 0, 1], 0)),
        allow: allow.iter().map(|s| s.to_string()).collect(),
    });
    let registry = server.registry();
    for d in devices {
        registry.add(d).unwrap();
    }
    let bound = server.bind().await.unwrap();
    let addr = bound.local_addr();
    let handle = tokio::spawn(async move {
        let _ = bound.serve().await;
    });
    Harness {
        addr,
        registry,
        _server: handle,
    }
}

async fn wait_until(what: &str, mut cond: impl FnMut() -> bool) {
    for _ in 0..4000 {
        if cond() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    panic!("timed out waiting for: {what}");
}

async fn import(h: &Harness, busid: &str) -> Device {
    vt_client::import(h.addr, busid).await.unwrap()
}

fn attached(h: &Harness, busid: &str) -> Option<SocketAddr> {
    h.registry
        .list()
        .into_iter()
        .find(|s| s.info.busid == busid)
        .unwrap()
        .attached_to
}

// ------------------------------------------------------------------------------ tests

#[tokio::test]
async fn devlist_lists_devices_with_interfaces() {
    let (a, _) = TestDevice::new("1-1");
    let (b, _) = TestDevice::new("1-2");
    let h = start(&[], vec![a, b]).await;
    let list = vt_client::list_devices(h.addr).await.unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].device.busid, "1-1");
    assert_eq!(list[0].device.vendor_id, 0x1234);
    assert_eq!(list[0].device.speed, 3);
    assert_eq!(list[0].device.devid(), 0x0001_0007);
    assert_eq!(list[0].interfaces.len(), 1);
    assert_eq!(list[0].interfaces[0].class, 0xff);
    assert_eq!(list[1].device.busid, "1-2");
}

#[tokio::test]
async fn pending_interrupt_in_does_not_block_other_urbs() {
    let (dev, probe) = TestDevice::new("1-1");
    let h = start(&[], vec![dev]).await;
    let d = import(&h, "1-1").await;

    // Park several interrupt IN URBs that never complete.
    let parked: Vec<_> = (0..4)
        .map(|_| d.submit(UrbSpec::input(1, 64)).unwrap())
        .collect();

    // Bulk echo and control still work, promptly.
    let started = std::time::Instant::now();
    for round in 0..20u8 {
        let payload = vec![round; 100 + round as usize];
        d.transfer_out(2, payload.clone()).await.unwrap();
        assert_eq!(d.transfer_in(2, 4096).await.unwrap(), payload);
    }
    assert_eq!(d.get_device_descriptor().await.unwrap().vendor_id, 0x1234);
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "bulk traffic was delayed"
    );
    assert_eq!(
        probe.cancelled.load(Ordering::SeqCst),
        0,
        "parked URBs must still be pending"
    );
    drop(parked);
}

#[tokio::test]
async fn pending_bulk_in_on_echo_device_does_not_block_out() {
    let h = start(&[], vec![Arc::new(vt_server::sim::EchoDevice::new("1-1"))]).await;
    let d = import(&h, "1-1").await;
    // IN first: stays pending until data arrives.
    let pending = d.submit(UrbSpec::input(1, 512)).unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    d.transfer_out(1, b"ping".to_vec()).await.unwrap();
    let got = tokio::time::timeout(Duration::from_secs(2), pending.wait())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(got.status, 0);
    assert_eq!(got.data, b"ping");
    assert_eq!(got.actual_length, 4);
}

#[tokio::test]
async fn unlink_before_completion_cancels_and_sends_no_ret_submit() {
    let (dev, probe) = TestDevice::new("1-1");
    let h = start(&[], vec![dev]).await;
    let d = import(&h, "1-1").await;

    let urb = d.submit(UrbSpec::input(1, 64)).unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;
    let status = d.unlink(urb.seqnum()).await.unwrap();
    assert_eq!(
        status, -104,
        "RET_UNLINK for a pending URB must be -ECONNRESET"
    );
    assert!(matches!(urb.wait().await, Err(ClientError::Unlinked)));
    wait_until("backend future dropped", || {
        probe.cancelled.load(Ordering::SeqCst) == 1
    })
    .await;

    // No stray RET_SUBMIT: the client treats an unknown seqnum as fatal, so a working connection
    // after a grace period proves none arrived.
    tokio::time::sleep(Duration::from_millis(100)).await;
    d.transfer_out(2, b"still alive".to_vec()).await.unwrap();
    assert_eq!(d.transfer_in(2, 64).await.unwrap(), b"still alive");
}

#[tokio::test]
async fn unlink_after_completion_returns_zero() {
    let (dev, _) = TestDevice::new("1-1");
    let h = start(&[], vec![dev]).await;
    let d = import(&h, "1-1").await;

    let urb = d
        .submit(UrbSpec::control([0x80, 6, 0, 1, 0, 0, 18, 0], Vec::new()))
        .unwrap();
    let seq = urb.seqnum();
    let done = urb.wait().await.unwrap();
    assert_eq!(done.data.len(), 18);
    assert_eq!(d.unlink(seq).await.unwrap(), 0);
    // unknown seqnum behaves the same
    assert_eq!(d.unlink(0xdead_beef).await.unwrap(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unlink_race_has_exactly_one_terminal_outcome() {
    let (dev, probe) = TestDevice::new("1-1");
    let h = start(&[], vec![dev]).await;
    let d = import(&h, "1-1").await;

    let (mut completed, mut unlinked) = (0, 0);
    for i in 0..400u32 {
        // endpoint 3 with interval -1 completes when the test releases its gate, which happens
        // concurrently with the unlink and with a varying head start for either side.
        let mut spec = UrbSpec::input(3, 16);
        spec.interval = -1;
        let urb = d.submit(spec).unwrap();
        let seq = urb.seqnum();
        wait_until("URB reached the backend", || {
            probe.started.load(Ordering::SeqCst) == i as usize + 1
        })
        .await;
        let release = {
            let probe = probe.clone();
            async move {
                for _ in 0..(i % 6) {
                    tokio::task::yield_now().await;
                }
                probe.gate(seq).notify_one();
            }
        };
        let unlink = {
            let d = d.clone();
            async move {
                for _ in 0..(i / 6 % 6) {
                    tokio::task::yield_now().await;
                }
                d.unlink(seq).await
            }
        };
        let (st, ()) = tokio::join!(unlink, release);
        let st = st.unwrap();
        let outcome = tokio::time::timeout(Duration::from_secs(2), urb.wait())
            .await
            .expect("URB neither completed nor was unlinked");
        match (st, outcome) {
            (-104, Err(ClientError::Unlinked)) => unlinked += 1,
            (0, Ok(c)) => {
                assert_eq!(c.data, [1, 2, 3, 4]);
                completed += 1;
            }
            other => panic!("inconsistent outcome: {other:?}"),
        }
    }
    println!("unlink race: {completed} completed first, {unlinked} unlinked first");
    assert_eq!(completed + unlinked, 400);
    // An unlinked URB's backend future is either dropped mid-flight (counted as cancelled) or had
    // just finished when the unlink won the claim (result discarded, never delivered). Both are
    // fine; what must never happen is more cancellations than unlinks.
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(probe.cancelled.load(Ordering::SeqCst) <= unlinked);
}

#[tokio::test]
async fn second_import_refused_until_first_disconnects() {
    let (dev, probe) = TestDevice::new("1-1");
    let h = start(&[], vec![dev]).await;
    let first = import(&h, "1-1").await;
    wait_until("attached", || attached(&h, "1-1").is_some()).await;

    match vt_client::import(h.addr, "1-1").await {
        Err(ClientError::ImportRefused(2)) => {}
        Err(e) => panic!("wrong error {e}"),
        Ok(_) => panic!("second import must be refused"),
    }
    assert_eq!(
        probe.opens.load(Ordering::SeqCst),
        1,
        "refused import must not open the device"
    );

    drop(first);
    wait_until("released", || attached(&h, "1-1").is_none()).await;
    assert_eq!(probe.closes.load(Ordering::SeqCst), 1);
    let again = import(&h, "1-1").await;
    assert_eq!(
        again.get_device_descriptor().await.unwrap().product_id,
        0x5678
    );
}

#[tokio::test]
async fn unknown_busid_gets_nonzero_status() {
    let (dev, _) = TestDevice::new("1-1");
    let h = start(&[], vec![dev]).await;
    match vt_client::import(h.addr, "9-9").await {
        Err(ClientError::ImportRefused(4)) => {}
        Err(e) => panic!("wrong error {e}"),
        Ok(_) => panic!("unknown busid must fail"),
    }
    // and the server keeps working
    assert_eq!(vt_client::list_devices(h.addr).await.unwrap().len(), 1);
}

#[tokio::test]
async fn open_failure_reports_device_error_and_frees_the_export() {
    let (dev, probe) = TestDevice::new("1-1");
    probe.open_errno.store(-16, Ordering::SeqCst);
    let h = start(&[], vec![dev]).await;
    assert!(matches!(
        vt_client::import(h.addr, "1-1").await,
        Err(ClientError::ImportRefused(3))
    ));
    assert!(attached(&h, "1-1").is_none());
    probe.open_errno.store(0, Ordering::SeqCst);
    import(&h, "1-1").await;
}

#[tokio::test]
async fn hostile_and_truncated_input_closes_connection_without_panic() {
    let (dev, probe) = TestDevice::new("1-1");
    let h = start(&[], vec![dev]).await;

    // helper: send bytes, then expect the server to close (read returns 0 within a second)
    async fn expect_closed(addr: SocketAddr, bytes: &[u8], half_close: bool) {
        let mut s = TcpStream::connect(addr).await.unwrap();
        s.write_all(bytes).await.unwrap();
        if half_close {
            s.shutdown().await.unwrap();
        }
        let mut sink = Vec::new();
        let r = tokio::time::timeout(Duration::from_secs(2), s.read_to_end(&mut sink)).await;
        assert!(r.is_ok(), "server did not close the connection");
    }

    // management phase: garbage, wrong version, unknown opcode, truncated import
    expect_closed(h.addr, b"GET / HTTP/1.1\r\n\r\n", false).await;
    expect_closed(h.addr, &[0x01, 0x10, 0x80, 0x05, 0, 0, 0, 0], false).await;
    expect_closed(h.addr, &[0x01, 0x11, 0x80, 0x99, 0, 0, 0, 0], false).await;
    expect_closed(
        h.addr,
        &[0x01, 0x11, 0x80, 0x03, 0, 0, 0, 0, b'1', b'-'],
        true,
    )
    .await;
    expect_closed(h.addr, &[0x01, 0x11], true).await;

    // URB phase: import for real, then send bad frames on the imported connection
    let import_req = {
        let mut v = vec![0x01, 0x11, 0x80, 0x03, 0, 0, 0, 0];
        let mut busid = b"1-1".to_vec();
        busid.resize(32, 0);
        v.extend(busid);
        v
    };
    let submit_header = |len: u32, packets: u32, cmd: u32, devid: u32| {
        let mut v = Vec::new();
        for x in [cmd, 1, devid, 0, 2, 0, len, 0, packets, 0] {
            v.extend(x.to_be_bytes());
        }
        v.extend([0u8; 8]);
        v
    };
    let devid = 0x0001_0007u32;
    let cases: Vec<(&str, Vec<u8>, bool)> = vec![
        (
            "oversized transfer buffer",
            submit_header(16 * 1024 * 1024 + 1, 0xffff_ffff, 1, devid),
            false,
        ),
        (
            "too many iso packets",
            submit_header(64, 1025, 1, devid),
            false,
        ),
        (
            "unknown command",
            submit_header(0, 0xffff_ffff, 9, devid),
            false,
        ),
        (
            "wrong devid",
            submit_header(0, 0xffff_ffff, 1, 0x0002_0002),
            false,
        ),
        (
            "truncated header",
            submit_header(0, 0xffff_ffff, 1, devid)[..30].to_vec(),
            true,
        ),
        (
            "truncated payload",
            {
                let mut v = submit_header(1000, 0xffff_ffff, 1, devid);
                v.extend([7u8; 10]);
                v
            },
            true,
        ),
    ];
    for (name, frame, half_close) in cases {
        let mut s = TcpStream::connect(h.addr).await.unwrap();
        s.write_all(&import_req).await.unwrap();
        let mut reply = [0u8; 8 + 312];
        s.read_exact(&mut reply).await.unwrap();
        assert_eq!(
            &reply[..8],
            &[0x01, 0x11, 0x00, 0x03, 0, 0, 0, 0],
            "import ok for {name}"
        );
        s.write_all(&frame).await.unwrap();
        if half_close {
            s.shutdown().await.unwrap();
        }
        let mut sink = Vec::new();
        let r = tokio::time::timeout(Duration::from_secs(2), s.read_to_end(&mut sink)).await;
        assert!(r.is_ok(), "server did not close the connection for: {name}");
        wait_until("export released after hostile client", || {
            attached(&h, "1-1").is_none()
        })
        .await;
    }
    assert_eq!(
        probe.opens.load(Ordering::SeqCst),
        probe.closes.load(Ordering::SeqCst)
    );

    // the server is still healthy afterwards
    let d = import(&h, "1-1").await;
    assert_eq!(d.get_device_descriptor().await.unwrap().vendor_id, 0x1234);
}

#[tokio::test]
async fn intercepted_requests_reach_trait_methods_not_submit() {
    let (dev, probe) = TestDevice::new("1-1");
    let h = start(&[], vec![dev]).await;
    let d = import(&h, "1-1").await;

    d.set_configuration(1).await.unwrap();
    d.set_interface(0, 1).await.unwrap();
    d.clear_halt(0x81).await.unwrap();
    d.port_reset().await.unwrap();
    assert_eq!(
        probe.calls(),
        [
            "set_configuration(1)",
            "set_interface(0,1)",
            "clear_halt(0x81)",
            "reset"
        ],
        "intercepted requests must reach the trait methods and never submit()"
    );

    // a failing trait method surfaces its status in a normal RET_SUBMIT, and the session survives
    match d.set_configuration(2).await {
        Err(ClientError::Urb(s)) => assert_eq!(s, status::INVALID),
        other => panic!("{other:?}"),
    }
    // other control requests still go through submit
    d.get_device_descriptor().await.unwrap();
    assert_eq!(probe.calls().last().unwrap(), "submit-control-80-06");
}

#[tokio::test]
async fn endpoint_types_follow_set_interface() {
    let (dev, probe) = TestDevice::new("1-1");
    let h = start(&[], vec![dev]).await;
    let d = import(&h, "1-1").await;

    // endpoint 4 only exists in alternate setting 1
    match d.transfer_in(4, 8).await {
        Err(ClientError::Urb(s)) => assert_eq!(s, status::STALL),
        other => panic!("{other:?}"),
    }
    d.set_interface(0, 1).await.unwrap();
    assert_eq!(probe.alt.load(Ordering::SeqCst), 1);
    assert_eq!(d.transfer_in(4, 8).await.unwrap(), [0xaa]);
    // ...and endpoint 2 (alt 0 only) is gone now
    assert!(matches!(d.transfer_in(2, 8).await, Err(ClientError::Urb(s)) if s == status::STALL));
    // SET_CONFIGURATION resets the alternate settings
    d.set_configuration(1).await.unwrap();
    d.transfer_out(2, b"x".to_vec()).await.unwrap();
}

#[tokio::test]
async fn client_disconnect_aborts_urbs_closes_device_and_emits_events() {
    let (dev, probe) = TestDevice::new("1-1");
    let h = start(&[], vec![dev]).await;
    let mut events = h.registry.subscribe();

    let d = import(&h, "1-1").await;
    let _parked: Vec<_> = (0..3)
        .map(|_| d.submit(UrbSpec::input(1, 64)).unwrap())
        .collect();
    wait_until("URBs reached the backend", || {
        probe.started.load(Ordering::SeqCst) == 3
    })
    .await;
    drop(d);
    drop(_parked);

    wait_until("released", || attached(&h, "1-1").is_none()).await;
    assert_eq!(
        probe.cancelled.load(Ordering::SeqCst),
        3,
        "in-flight URBs must be dropped"
    );
    assert_eq!(probe.closes.load(Ordering::SeqCst), 1);

    let mut seen = Vec::new();
    while let Ok(e) = events.try_recv() {
        seen.push(e);
    }
    assert!(
        seen.iter()
            .any(|e| matches!(e, ServerEvent::Attached { busid, .. } if busid == "1-1"))
    );
    assert!(
        seen.iter()
            .any(|e| matches!(e, ServerEvent::Detached { busid, .. } if busid == "1-1"))
    );
}

#[tokio::test]
async fn registry_remove_ends_the_session() {
    let (dev, probe) = TestDevice::new("1-1");
    let h = start(&[], vec![dev]).await;
    let d = import(&h, "1-1").await;
    let parked = d.submit(UrbSpec::input(1, 64)).unwrap();
    wait_until("URB reached the backend", || {
        probe.started.load(Ordering::SeqCst) == 1
    })
    .await;

    assert!(h.registry.remove("1-1"));
    assert!(!h.registry.remove("1-1"));
    assert!(matches!(parked.wait().await, Err(ClientError::Closed)));
    wait_until("device closed", || probe.closes.load(Ordering::SeqCst) == 1).await;
    assert_eq!(probe.cancelled.load(Ordering::SeqCst), 1);
    assert!(d.get_device_descriptor().await.is_err());
    assert!(vt_client::list_devices(h.addr).await.unwrap().is_empty());
    assert!(matches!(
        vt_client::import(h.addr, "1-1").await,
        Err(ClientError::ImportRefused(4))
    ));
}

#[tokio::test]
async fn allow_list_filters_by_source_address() {
    let (dev, _) = TestDevice::new("1-1");
    let denied = start(&["10.0.0.0/8"], vec![dev]).await;
    assert!(
        vt_client::list_devices(denied.addr).await.is_err(),
        "loopback is not in 10/8"
    );

    let (dev, _) = TestDevice::new("1-1");
    let allowed = start(&["127.0.0.0/8"], vec![dev]).await;
    assert_eq!(
        vt_client::list_devices(allowed.addr).await.unwrap().len(),
        1
    );
}

#[tokio::test]
async fn invalid_allow_entry_fails_to_start() {
    let server = Server::new(ServerConfig {
        listen: SocketAddr::from(([127, 0, 0, 1], 0)),
        allow: vec!["not-a-cidr".into()],
    });
    assert!(server.bind().await.is_err());
}

#[tokio::test]
async fn registry_validates_busids() {
    use vt_server::RegistryError;
    let registry = Registry::new();
    let (a, _) = TestDevice::new("1-1");
    registry.add(a).unwrap();
    let (dup, _) = TestDevice::new("1-1");
    assert!(matches!(
        registry.add(dup),
        Err(RegistryError::DuplicateBusid(_))
    ));
    for bad in ["", "has space", &"x".repeat(32)] {
        let (d, _) = TestDevice::new(bad);
        assert!(
            matches!(registry.add(d), Err(RegistryError::InvalidBusid(_))),
            "{bad:?}"
        );
    }
    let (ok, _) = TestDevice::new(&"y".repeat(31));
    registry.add(ok).unwrap();
}

#[tokio::test]
async fn many_concurrent_urbs_complete_independently() {
    let (dev, _) = TestDevice::new("1-1");
    let h = start(&[], vec![dev]).await;
    let d = import(&h, "1-1").await;
    let mut tasks = Vec::new();
    for i in 0..64u32 {
        let d = d.clone();
        tasks.push(tokio::spawn(async move {
            let mut spec = UrbSpec::input(3, 16);
            spec.interval = ((64 - i) * 300) as i32; // finish in reverse submission order
            d.transfer(spec).await.unwrap().data
        }));
    }
    for t in tasks {
        assert_eq!(t.await.unwrap(), [1, 2, 3, 4]);
    }
}

// ------------------------------------------------------------------------------ simulated devices

#[tokio::test]
async fn sim_echo_round_trip_and_descriptors() {
    let h = start(&[], vec![Arc::new(vt_server::sim::EchoDevice::new("1-1"))]).await;
    let d = import(&h, "1-1").await;

    let dd = d.get_device_descriptor().await.unwrap();
    assert_eq!(
        (dd.vendor_id, dd.product_id, dd.device_class),
        (0x1209, 0x0001, 0xff)
    );
    assert_eq!(dd.max_packet_size0, 64);
    let cfg = d.get_config_descriptor(0).await.unwrap();
    assert_eq!(cfg.value, 1);
    let eps: Vec<_> = cfg
        .default_endpoints()
        .map(|e| (e.address, e.attributes))
        .collect();
    assert_eq!(eps, [(0x01, 2), (0x81, 2)]);
    let raw = d.get_config_descriptor_raw(0).await.unwrap();
    assert_eq!(
        raw.len(),
        u16::from_le_bytes([raw[2], raw[3]]) as usize,
        "wTotalLength is exact"
    );

    assert_eq!(d.get_langids().await.unwrap(), [0x0409]);
    assert_eq!(
        d.get_string(dd.manufacturer_index, 0x0409).await.unwrap(),
        "VirtualThere"
    );
    assert!(
        d.get_string(dd.serial_index, 0x0409)
            .await
            .unwrap()
            .starts_with("VT-SIM-ECHO")
    );
    // status / configuration
    assert_eq!(
        d.control_in([0x80, 0x00, 0, 0, 0, 0, 2, 0]).await.unwrap(),
        [0, 0]
    );
    assert_eq!(
        d.control_in([0x80, 0x08, 0, 0, 0, 0, 1, 0]).await.unwrap(),
        [1]
    );
    assert_eq!(
        d.control_in([0x82, 0x00, 0, 0, 0x81, 0, 2, 0])
            .await
            .unwrap(),
        [0, 0]
    );
    // unsupported descriptor type stalls without ending the session
    assert!(matches!(
        d.get_descriptor(0x0f, 0, 0, 5).await,
        Err(ClientError::Urb(s)) if s == status::STALL
    ));

    // 4 KiB round trip, fragmented IN reads
    let payload: Vec<u8> = (0..4096u32).map(|i| (i * 31 + 7) as u8).collect();
    d.transfer_out(1, payload.clone()).await.unwrap();
    let mut back = Vec::new();
    while back.len() < payload.len() {
        back.extend(d.transfer_in(1, 1000).await.unwrap());
    }
    assert_eq!(back, payload);

    // halt: SET_FEATURE(ENDPOINT_HALT) stalls the endpoint until CLEAR_FEATURE (intercepted)
    d.control_out([0x02, 0x03, 0, 0, 0x01, 0, 0, 0], Vec::new())
        .await
        .unwrap();
    assert!(
        matches!(d.transfer_out(1, vec![1]).await, Err(ClientError::Urb(s)) if s == status::STALL)
    );
    d.clear_halt(0x01).await.unwrap();
    d.transfer_out(1, vec![1]).await.unwrap();
    // SET_CONFIGURATION 0 unconfigures: endpoints disappear from the active descriptor
    d.set_configuration(0).await.unwrap();
    assert!(
        matches!(d.transfer_out(1, vec![1]).await, Err(ClientError::Urb(s)) if s == status::STALL)
    );
    d.set_configuration(1).await.unwrap();
    d.transfer_out(1, vec![2]).await.unwrap();
}

#[tokio::test]
async fn sim_gamepad_reports_and_rumble_round_trip() {
    use vt_server::sim::gamepad::{self, parse_report};
    let h = start(
        &[],
        vec![Arc::new(vt_server::sim::GamepadDevice::new("1-1"))],
    )
    .await;
    let d = import(&h, "1-1").await;

    let dd = d.get_device_descriptor().await.unwrap();
    assert_eq!((dd.vendor_id, dd.product_id), (0x045e, 0x02fe));
    assert_eq!(
        d.get_string(dd.product_index, 0x0409).await.unwrap(),
        "Xbox Wireless Adapter for Windows"
    );
    let cfg = d.get_config_descriptor(0).await.unwrap();
    assert!(
        cfg.default_endpoints()
            .any(|e| e.address == 0x81 && e.max_packet_size == 64 && e.interval == 1)
    );
    assert_eq!(h.registry.list()[0].info.speed, Speed::High);

    // deterministic stream: counters strictly +1, timestamps non-decreasing
    let mut last: Option<gamepad::Report> = None;
    let started = std::time::Instant::now();
    for _ in 0..25 {
        let raw = d.transfer_in(1, 64).await.unwrap();
        let r = parse_report(&raw).expect("report");
        assert!(r.rumble.is_none());
        if let Some(prev) = &last {
            assert_eq!(r.counter, prev.counter + 1);
            assert!(
                r.timestamp_us >= prev.timestamp_us + 3_000,
                "reports are paced"
            );
        }
        last = Some(r);
    }
    assert!(
        started.elapsed() >= Duration::from_millis(80),
        "25 reports at 4 ms cannot be faster"
    );

    // rumble goes out on interrupt OUT and shows up in a following IN report
    let rumble = [0x00, 0x08, 0x00, 0x7f, 0x40, 0x01, 0x02, 0x03];
    assert_eq!(d.transfer_out(1, rumble.to_vec()).await.unwrap(), 8);
    let mut echoed = None;
    for _ in 0..10 {
        let r = parse_report(&d.transfer_in(1, 64).await.unwrap()).unwrap();
        if let Some(e) = r.rumble {
            echoed = Some(e);
            break;
        }
    }
    assert_eq!(echoed.as_deref(), Some(&rumble[..]));
    // ...exactly once
    let next = parse_report(&d.transfer_in(1, 64).await.unwrap()).unwrap();
    assert!(next.rumble.is_none());

    // a too-small IN buffer overflows instead of silently truncating
    match d.transfer_in(1, 8).await {
        Err(ClientError::Urb(s)) => assert_eq!(s, status::OVERFLOW),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn sim_cdc_acm_class_requests_and_loopback_over_the_wire() {
    let dev = vt_server::sim::CdcAcmDevice::new("1-1");
    let h = start(&[], vec![Arc::new(dev.clone())]).await;
    let d = import(&h, "1-1").await;

    let dd = d.get_device_descriptor().await.unwrap();
    assert_eq!(
        (dd.vendor_id, dd.product_id, dd.device_class),
        (0x1209, 0x0002, 0x02)
    );
    let info = &h.registry.list()[0].info;
    assert_eq!(info.interfaces.len(), 2);
    let cfg = d.get_config_descriptor(0).await.unwrap();
    let eps: Vec<_> = cfg
        .default_endpoints()
        .map(|e| (e.address, e.attributes))
        .collect();
    assert_eq!(eps, [(0x83, 3), (0x81, 2), (0x02, 2)]);

    // what cdc_acm does: SET_INTERFACE on both interfaces is intercepted and accepted
    d.set_interface(0, 0).await.unwrap();
    d.set_interface(1, 0).await.unwrap();
    // SET_LINE_CODING 115200 8N1, GET_LINE_CODING, SET_CONTROL_LINE_STATE (DTR|RTS)
    let coding = vec![0x00, 0xc2, 0x01, 0x00, 0x00, 0x00, 0x08];
    d.control_out([0x21, 0x20, 0, 0, 0, 0, 7, 0], coding.clone())
        .await
        .unwrap();
    assert_eq!(
        d.control_in([0xa1, 0x21, 0, 0, 0, 0, 7, 0]).await.unwrap(),
        coding
    );
    d.control_out([0x21, 0x22, 3, 0, 0, 0, 0, 0], Vec::new())
        .await
        .unwrap();
    assert_eq!(dev.control_line_state(), 3);
    // the modem-status notification arrives on the interrupt endpoint
    let n = d.transfer_in(3, 16).await.unwrap();
    assert_eq!(n, [0xa1, 0x20, 0, 0, 0, 0, 2, 0, 3, 0]);

    // 64 KiB through bulk OUT 0x02 / bulk IN 0x81 comes back byte for byte
    let payload: Vec<u8> = (0..65536u32)
        .map(|i| (i.wrapping_mul(2654435761) >> 11) as u8)
        .collect();
    for chunk in payload.chunks(16384) {
        d.transfer_out(2, chunk.to_vec()).await.unwrap();
    }
    let mut back = Vec::new();
    while back.len() < payload.len() {
        back.extend(d.transfer_in(1, 1024).await.unwrap());
    }
    assert_eq!(back, payload);
}

#[tokio::test]
async fn sim_xbox360_streams_pattern_and_logs_output_packets() {
    use vt_server::sim::xbox360::{self, Output, Rumble, parse_output, parse_report};
    let dev = vt_server::sim::Xbox360Device::new("1-1");
    let h = start(&[], vec![Arc::new(dev.clone())]).await;
    let d = import(&h, "1-1").await;

    let dd = d.get_device_descriptor().await.unwrap();
    assert_eq!((dd.vendor_id, dd.product_id), (0x045e, 0x028e));
    let info = &h.registry.list()[0].info;
    assert_eq!(
        (
            info.interfaces[0].class,
            info.interfaces[0].subclass,
            info.interfaces[0].protocol
        ),
        (0xff, 0x5d, 0x01)
    );

    // what xpad sends when input starts
    let init = d
        .control_in([0xc1, 0x01, 0x00, 0x01, 0, 0, 20, 0])
        .await
        .unwrap();
    assert_eq!(init, vec![0u8; 20]);

    let mut presses = 0;
    let mut last_a = false;
    for counter in 0..45u32 {
        let raw = d.transfer_in(1, 32).await.unwrap();
        assert_eq!(raw.len(), 20);
        let r = parse_report(&raw).expect("report");
        assert_eq!(r, xbox360::pattern(counter));
        presses += (r.a && !last_a) as u32;
        last_a = r.a;
    }
    assert_eq!(presses, 2, "A pressed at reports 10 and 30");

    // LED and rumble packets are accepted and decoded
    assert_eq!(d.transfer_out(1, vec![1, 3, 6]).await.unwrap(), 3);
    assert_eq!(parse_output(&[1, 3, 6]), Some(Output::Led(6)));
    let rumble = vec![0, 8, 0, 0xc0, 0x40, 0, 0, 0];
    assert_eq!(d.transfer_out(1, rumble).await.unwrap(), 8);
    assert_eq!(dev.last_led(), Some(6));
    assert_eq!(
        dev.last_rumble(),
        Some(Rumble {
            strong: 0xc0,
            weak: 0x40
        })
    );
}

/// Regression test: URBs queued back to back on one endpoint (cdc_acm keeps 16 bulk OUT URBs in
/// flight) must reach the device in submission order. The first version of the engine spawned a
/// task per URB and called `UsbDevice::submit` inside it, which reordered them under load and
/// corrupted the stock kernel's `/dev/ttyACM0` loopback.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pipelined_bulk_out_urbs_reach_the_device_in_order() {
    let h = start(
        &[],
        vec![Arc::new(vt_server::sim::CdcAcmDevice::new("1-1"))],
    )
    .await;
    let d = import(&h, "1-1").await;
    let mut expected = Vec::new();
    let mut pending = Vec::new();
    for i in 0..600u32 {
        let chunk: Vec<u8> = (0..512u32).map(|j| (i * 7 + j) as u8).collect();
        expected.extend_from_slice(&chunk);
        pending.push(d.submit(UrbSpec::output(2, chunk)).unwrap());
    }
    for p in pending {
        p.wait().await.unwrap().ok().unwrap();
    }
    let mut back = Vec::new();
    while back.len() < expected.len() {
        back.extend(d.transfer_in(1, 4096).await.unwrap());
    }
    assert_eq!(back.len(), expected.len());
    let first_bad = back.iter().zip(&expected).position(|(a, b)| a != b);
    assert_eq!(first_bad, None, "first reordered byte");
}

/// Counterpart for IN: several bulk IN URBs pending at once (cdc_acm keeps two) must be completed
/// in submission order, each with the next bytes of the stream.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pending_bulk_in_urbs_complete_in_submission_order() {
    let h = start(
        &[],
        vec![Arc::new(vt_server::sim::CdcAcmDevice::new("1-1"))],
    )
    .await;
    let d = import(&h, "1-1").await;
    for round in 0..20u32 {
        let pending: Vec<_> = (0..4)
            .map(|_| d.submit(UrbSpec::input(1, 256)).unwrap())
            .collect();
        tokio::time::sleep(Duration::from_millis(5)).await;
        let stream: Vec<u8> = (0..1024u32).map(|i| (i + round) as u8).collect();
        d.transfer_out(2, stream.clone()).await.unwrap();
        for (i, p) in pending.into_iter().enumerate() {
            let data = p.wait().await.unwrap().ok().unwrap().data;
            assert_eq!(
                data,
                &stream[i * 256..(i + 1) * 256],
                "round {round} URB {i}"
            );
        }
    }
}

/// A real controller completes the URBs of one endpoint in submission order, and `cdc_acm` relies
/// on it (it keeps two bulk IN URBs pending and appends their data in completion order). A URB
/// that the backend finishes early must therefore wait for the ones ahead of it on the same
/// endpoint, without holding up other endpoints.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn replies_on_one_endpoint_are_sent_in_submission_order() {
    let (dev, probe) = TestDevice::new("1-1");
    let h = start(&[], vec![dev]).await;
    let d = import(&h, "1-1").await;

    let (done_tx, mut done_rx) = mpsc::unbounded_channel();
    let mut seqs = Vec::new();
    for i in 0..3u32 {
        let mut spec = UrbSpec::input(3, 16);
        spec.interval = -1; // completes when the test opens its gate
        let urb = d.submit(spec).unwrap();
        seqs.push(urb.seqnum());
        let done_tx = done_tx.clone();
        tokio::spawn(async move {
            urb.wait().await.unwrap();
            let _ = done_tx.send(i);
        });
    }
    wait_until("all three URBs reached the backend", || {
        probe.started.load(Ordering::SeqCst) == 3
    })
    .await;

    // finish them back to front: nothing may be delivered until the first one is done
    probe.gate(seqs[2]).notify_one();
    probe.gate(seqs[1]).notify_one();
    assert!(
        tokio::time::timeout(Duration::from_millis(100), done_rx.recv())
            .await
            .is_err(),
        "a later URB overtook the first one"
    );
    // other endpoints are not held up by the stalled head of endpoint 3
    assert_eq!(d.transfer_out(2, vec![9]).await.unwrap(), 1);
    probe.gate(seqs[0]).notify_one();
    // once the head is done, the two behind it follow
    let mut done = Vec::new();
    for _ in 0..3 {
        done.push(
            tokio::time::timeout(Duration::from_secs(2), done_rx.recv())
                .await
                .unwrap()
                .unwrap(),
        );
    }
    done.sort_unstable();
    assert_eq!(done, [0, 1, 2]);
}
