//! One client connection: management phase, then the fully concurrent URB phase.
//!
//! URB phase design:
//! - a **reader** (this task) decodes commands and spawns one task per `CMD_SUBMIT`;
//! - every reply goes through an unbounded channel to a single **writer** task, which serialises
//!   whole frames onto the socket;
//! - URBs on one endpoint complete in submission order: a finished URB waits for the ones ahead of
//!   it on the same endpoint and direction before its `RET_SUBMIT` is queued (real controllers do
//!   this; `cdc_acm` keeps several bulk IN URBs pending and treats completion order as stream
//!   order);
//! - a `seqnum -> Pending` table decides, race-free, who owns the single terminal outcome of a
//!   URB: whoever *removes* the entry (the completing task, or the unlink handler) wins. The
//!   completing task enqueues its `RET_SUBMIT` while still holding the table lock, so a later
//!   `RET_UNLINK(0)` can never overtake the `RET_SUBMIT` it refers to;
//! - memory is bounded by a per-session byte budget covering in-flight URBs *and* replies that are
//!   queued but not yet written.

use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::BoxFuture;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use vt_proto::MAX_ISO_PACKETS;
use vt_proto::mgmt::{self, DeviceRecord, ExportedDevice, InterfaceRecord, MgmtRequest, st};
use vt_proto::urb::{
    self, CmdSubmit, CmdUnlink, Command, IsoDescriptor, Reply, RetSubmit, RetUnlink,
};
use vt_usb::{
    DeviceInfo, Direction, InterfaceInfo, IsoPacket, UrbRequest, UrbResult, UsbDevice, status,
};

use crate::Registry;
use crate::ServerEvent;
use crate::endpoints::EndpointMap;
use crate::registry::{ClaimError, lock};

/// A client has this long to send its first management request.
const MGMT_TIMEOUT: Duration = Duration::from_secs(10);
/// Cap on bytes held by one session (in-flight transfer buffers plus unwritten replies).
const SESSION_BUDGET: usize = 128 * 1024 * 1024;
/// Accounting overhead per URB so that millions of tiny URBs cannot pile up either.
const URB_OVERHEAD: usize = 4096;
/// How long the writer may take to flush after the session ended.
const WRITER_GRACE: Duration = Duration::from_secs(2);
const ENOMEM: i32 = -12;

pub(crate) fn info_to_record(info: &DeviceInfo) -> DeviceRecord {
    DeviceRecord {
        path: truncate(&info.path, 255),
        busid: info.busid.clone(),
        busnum: info.busnum,
        devnum: info.devnum,
        speed: info.speed as u32,
        vendor_id: info.vendor_id,
        product_id: info.product_id,
        bcd_device: info.bcd_device,
        device_class: info.device_class,
        device_subclass: info.device_subclass,
        device_protocol: info.device_protocol,
        configuration_value: info.configuration_value,
        num_configurations: info.num_configurations,
        num_interfaces: info.interfaces.len().min(255) as u8,
    }
}

fn truncate(s: &str, max: usize) -> String {
    let mut end = s.len().min(max);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_owned()
}

fn interface_record(i: &InterfaceInfo) -> InterfaceRecord {
    InterfaceRecord {
        class: i.class,
        subclass: i.subclass,
        protocol: i.protocol,
    }
}

fn devlist(registry: &Registry) -> Vec<ExportedDevice> {
    registry
        .list()
        .into_iter()
        .map(|s| ExportedDevice {
            device: info_to_record(&s.info),
            interfaces: s.info.interfaces.iter().map(interface_record).collect(),
        })
        .collect()
}

/// Serve one connection from the first byte to the last.
pub(crate) async fn serve_connection<S>(registry: Registry, mut stream: S, peer: SocketAddr)
where
    S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
{
    let request =
        match tokio::time::timeout(MGMT_TIMEOUT, mgmt::read_mgmt_request(&mut stream)).await {
            Ok(Ok(r)) => r,
            Ok(Err(e)) => {
                tracing::debug!(%peer, "bad management request: {e}");
                return;
            }
            Err(_) => {
                tracing::debug!(%peer, "no management request within {MGMT_TIMEOUT:?}");
                return;
            }
        };

    match request {
        MgmtRequest::DevList => {
            let devices = devlist(&registry);
            if let Err(e) = mgmt::write_devlist_reply(&mut stream, &devices).await {
                tracing::debug!(%peer, "devlist reply failed: {e}");
            }
            let _ = stream.shutdown().await;
            tracing::debug!(%peer, count = devices.len(), "served DEVLIST");
        }
        MgmtRequest::Import { busid } => import(registry, stream, peer, busid).await,
    }
}

async fn import<S>(registry: Registry, mut stream: S, peer: SocketAddr, busid: String)
where
    S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
{
    let inner = registry.inner().clone();
    let claim = match inner.claim(&busid, peer) {
        Ok(c) => c,
        Err(e) => {
            let code = if e == ClaimError::Busy {
                st::DEV_BUSY
            } else {
                st::NODEV
            };
            tracing::info!(%peer, %busid, "import refused: {e:?}");
            let _ = mgmt::write_import_reply(&mut stream, &Err(code)).await;
            let _ = stream.shutdown().await;
            return;
        }
    };

    if let Err(errno) = claim.device.open().await {
        tracing::warn!(%peer, %busid, errno, "device open failed");
        inner.release(&busid, claim.id);
        let _ = mgmt::write_import_reply(&mut stream, &Err(st::DEV_ERR)).await;
        let _ = stream.shutdown().await;
        return;
    }

    let info = claim.device.info();
    let record = info_to_record(&info);
    let devid = record.devid();
    if let Err(e) = mgmt::write_import_reply(&mut stream, &Ok(record)).await {
        tracing::debug!(%peer, %busid, "import reply failed: {e}");
        claim.device.close().await;
        inner.release(&busid, claim.id);
        return;
    }

    tracing::info!(%peer, %busid, devid = format_args!("{devid:#010x}"), "device imported");
    inner.emit(ServerEvent::Attached {
        busid: busid.clone(),
        client: peer,
    });

    urb_phase(
        stream,
        claim.device.clone(),
        devid,
        claim.cancel.clone(),
        peer,
    )
    .await;

    // Close first, release second: the device can only be imported again once it is closed.
    claim.device.close().await;
    inner.release(&busid, claim.id);
    inner.emit(ServerEvent::Detached {
        busid: busid.clone(),
        client: peer,
    });
    tracing::info!(%peer, %busid, "device released");
}

struct Pending {
    cancel: CancellationToken,
    cost: usize,
    /// Endpoint lane (number, is-IN) the URB completes in order with; `None` for endpoint 0.
    lane: Option<LaneKey>,
}

type LaneKey = (u8, bool);

/// Submission order of the URBs in flight on one endpoint and direction, plus the replies of
/// those that finished early and wait for their predecessors.
#[derive(Default)]
struct Lane {
    order: VecDeque<u32>,
    done: HashMap<u32, Reply>,
}

#[derive(Default)]
struct PendingTable {
    urbs: HashMap<u32, Pending>,
    lanes: HashMap<LaneKey, Lane>,
}

impl PendingTable {
    /// Take every reply at the head of the lane that is ready, in order.
    fn drain_ready(&mut self, key: LaneKey) -> Vec<(Reply, usize)> {
        let mut ready = Vec::new();
        let Some(lane) = self.lanes.get_mut(&key) else {
            return ready;
        };
        while let Some(&head) = lane.order.front() {
            let Some(reply) = lane.done.remove(&head) else {
                break;
            };
            lane.order.pop_front();
            if let Some(p) = self.urbs.remove(&head) {
                ready.push((reply, p.cost));
            }
        }
        if lane.order.is_empty() {
            self.lanes.remove(&key);
        }
        ready
    }
}

struct Outgoing {
    bytes: Vec<u8>,
    cost: usize,
}

struct Session {
    device: Arc<dyn UsbDevice>,
    devid: u32,
    pending: Mutex<PendingTable>,
    tx: mpsc::UnboundedSender<Outgoing>,
    /// Bytes accounted to in-flight URBs and queued replies.
    inflight: Arc<AtomicUsize>,
    endpoints: Mutex<Arc<EndpointMap>>,
    active_alt: Mutex<HashMap<u8, u8>>,
    tracker: TaskTracker,
    token: CancellationToken,
}

async fn urb_phase<S>(
    stream: S,
    device: Arc<dyn UsbDevice>,
    devid: u32,
    token: CancellationToken,
    peer: SocketAddr,
) where
    S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
{
    let (rd, wr) = tokio::io::split(stream);
    let mut rd = BufReader::with_capacity(64 * 1024, rd);
    let (tx, rx) = mpsc::unbounded_channel();
    let inflight = Arc::new(AtomicUsize::new(0));

    let session = Arc::new(Session {
        endpoints: Mutex::new(Arc::new(EndpointMap::parse(
            &device.active_config_descriptor(),
            &HashMap::new(),
        ))),
        device,
        devid,
        pending: Mutex::new(PendingTable::default()),
        tx,
        inflight: inflight.clone(),
        active_alt: Mutex::new(HashMap::new()),
        tracker: TaskTracker::new(),
        token: token.clone(),
    });

    let writer = tokio::spawn(writer_task(wr, rx, inflight, token.clone()));

    loop {
        let cmd = tokio::select! {
            biased;
            _ = token.cancelled() => break,
            c = urb::read_command(&mut rd) => c,
        };
        match cmd {
            Ok(Command::Submit(s)) => {
                if !session.handle_submit(s) {
                    break;
                }
            }
            Ok(Command::Unlink(u)) => {
                if !session.handle_unlink(&u) {
                    break;
                }
            }
            Err(e) if e.is_eof() => {
                tracing::debug!(%peer, "client closed the connection");
                break;
            }
            Err(e) => {
                tracing::warn!(%peer, "protocol error, closing connection: {e}");
                break;
            }
        }
    }

    // Abort every in-flight URB, wait until their futures are dropped, then let the writer drain.
    token.cancel();
    session.tracker.close();
    session.tracker.wait().await;
    drop(session);
    let abort = writer.abort_handle();
    if tokio::time::timeout(WRITER_GRACE, writer).await.is_err() {
        abort.abort();
    }
}

async fn writer_task<W: AsyncWrite + Unpin>(
    mut wr: W,
    mut rx: mpsc::UnboundedReceiver<Outgoing>,
    inflight: Arc<AtomicUsize>,
    token: CancellationToken,
) {
    while let Some(msg) = rx.recv().await {
        let res = wr.write_all(&msg.bytes).await;
        inflight.fetch_sub(msg.cost, Ordering::AcqRel);
        if res.is_err() {
            // Peer is gone: end the session.
            token.cancel();
            break;
        }
    }
    let _ = wr.shutdown().await;
}

/// The four standard requests the stub driver intercepts instead of forwarding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Special {
    SetConfiguration(u8),
    SetInterface { interface: u8, alt: u8 },
    ClearHalt(u8),
    PortReset,
}

/// Mirrors `is_clear_halt_cmd`, `is_set_interface_cmd`, `is_set_configuration_cmd` and
/// `is_reset_device_cmd` in drivers/usb/usbip/stub_rx.c.
fn classify_special(setup: &[u8; 8]) -> Option<Special> {
    let request_type = setup[0];
    let request = setup[1];
    let value = u16::from_le_bytes([setup[2], setup[3]]);
    let index = u16::from_le_bytes([setup[4], setup[5]]);
    match (request_type, request) {
        // USB_RECIP_ENDPOINT, CLEAR_FEATURE, ENDPOINT_HALT
        (0x02, 0x01) if value == 0 => Some(Special::ClearHalt(index as u8)),
        // USB_RECIP_INTERFACE, SET_INTERFACE
        (0x01, 0x0b) => Some(Special::SetInterface {
            interface: index as u8,
            alt: value as u8,
        }),
        // USB_RECIP_DEVICE, SET_CONFIGURATION
        (0x00, 0x09) => Some(Special::SetConfiguration(value as u8)),
        // USB_RT_PORT, SET_FEATURE, USB_PORT_FEAT_RESET
        (0x23, 0x03) if value == 4 => Some(Special::PortReset),
        _ => None,
    }
}

fn to_direction(d: urb::Direction) -> Direction {
    match d {
        urb::Direction::Out => Direction::Out,
        urb::Direction::In => Direction::In,
    }
}

fn error_reply(seqnum: u32, status: i32) -> Reply {
    Reply::Submit(RetSubmit {
        seqnum,
        status,
        ..Default::default()
    })
}

fn build_reply(seqnum: u32, dir: urb::Direction, requested: usize, res: UrbResult) -> Reply {
    let (data, actual_length) = match dir {
        urb::Direction::In => {
            let mut data = res.data;
            // A backend must not return more than was asked for.
            data.truncate(requested);
            let n = data.len() as u32;
            (data, n)
        }
        urb::Direction::Out => (Vec::new(), res.actual_length),
    };
    let iso = res
        .iso_packets
        .iter()
        .take(MAX_ISO_PACKETS)
        .map(|p| IsoDescriptor {
            offset: p.offset,
            length: p.length,
            actual_length: p.actual_length,
            status: p.status,
        })
        .collect();
    Reply::Submit(RetSubmit {
        seqnum,
        status: res.status,
        actual_length,
        start_frame: res.start_frame,
        error_count: res.error_count,
        data,
        iso,
    })
}

impl Session {
    fn enqueue(&self, reply: &Reply, cost: usize) {
        let bytes = match urb::encode_reply(reply) {
            Ok(b) => b,
            Err(e) => {
                // Cannot happen with the truncation in build_reply; fail the URB, not the session.
                tracing::error!("cannot encode reply: {e}");
                let seq = match reply {
                    Reply::Submit(s) => s.seqnum,
                    Reply::Unlink(u) => u.seqnum,
                };
                match urb::encode_reply(&error_reply(seq, status::IO)) {
                    Ok(b) => b,
                    Err(_) => return,
                }
            }
        };
        if self.tx.send(Outgoing { bytes, cost }).is_err() {
            self.inflight.fetch_sub(cost, Ordering::AcqRel);
        }
    }

    /// Returns false when the session must end (protocol violation).
    fn handle_submit(self: &Arc<Self>, s: CmdSubmit) -> bool {
        if s.devid != self.devid {
            tracing::warn!(
                devid = s.devid,
                expected = self.devid,
                "CMD_SUBMIT for wrong devid"
            );
            return false;
        }
        let dir = to_direction(s.direction);
        let requested = s.transfer_buffer_length as usize;

        let transfer_type = lock(&self.endpoints).lookup(s.ep, dir);
        let Some(transfer_type) = transfer_type else {
            tracing::debug!(
                seq = s.seqnum,
                ep = s.ep,
                ?dir,
                "URB for endpoint not in active config"
            );
            self.enqueue(&error_reply(s.seqnum, status::STALL), 0);
            return true;
        };

        let cost = requested + URB_OVERHEAD;
        if self.inflight.fetch_add(cost, Ordering::AcqRel) + cost > SESSION_BUDGET {
            self.inflight.fetch_sub(cost, Ordering::AcqRel);
            self.enqueue(&error_reply(s.seqnum, ENOMEM), 0);
            return true;
        }

        let cancel = self.token.child_token();
        {
            let mut pending = lock(&self.pending);
            if pending.urbs.contains_key(&s.seqnum) {
                drop(pending);
                self.inflight.fetch_sub(cost, Ordering::AcqRel);
                tracing::warn!(seq = s.seqnum, "duplicate seqnum in flight");
                return false;
            }
            let lane = (s.ep != 0).then_some((s.ep, dir == Direction::In));
            if let Some(key) = lane {
                pending
                    .lanes
                    .entry(key)
                    .or_default()
                    .order
                    .push_back(s.seqnum);
            }
            pending.urbs.insert(
                s.seqnum,
                Pending {
                    cancel: cancel.clone(),
                    cost,
                    lane,
                },
            );
        }

        let seqnum = s.seqnum;
        let req = UrbRequest {
            seqnum,
            endpoint: s.ep,
            direction: dir,
            transfer_type,
            transfer_flags: s.transfer_flags,
            length: s.transfer_buffer_length,
            setup: s.setup,
            data: s.data,
            interval: s.interval,
            start_frame: s.start_frame,
            iso_packets: s
                .iso
                .iter()
                .map(|d| IsoPacket {
                    offset: d.offset,
                    length: d.length,
                    actual_length: d.actual_length,
                    status: d.status,
                })
                .collect(),
        };
        let wire_dir = s.direction;
        let session = self.clone();
        // `UsbDevice::submit` is called here, on the reader task, so devices see URBs in exactly
        // the order the client sent them (USB requires in-order processing per endpoint; the
        // kernel's cdc_acm queues many bulk OUT URBs back to back). Only waiting for the result
        // happens on the spawned task.
        let work = self.start(req);
        self.tracker.spawn(async move {
            let result = tokio::select! {
                biased;
                // Unlinked or session ended: dropping the future cancels the backend transfer.
                _ = cancel.cancelled() => return,
                r = work => r,
            };
            let reply = build_reply(seqnum, wire_dir, requested, result);
            // Claim the single terminal outcome and enqueue under the same lock: if the entry is
            // gone, an unlink (or session teardown) owns the outcome and this reply is discarded.
            let mut pending = lock(&session.pending);
            let Some(lane) = pending.urbs.get(&seqnum).map(|p| p.lane) else {
                return;
            };
            match lane {
                None => {
                    pending.urbs.remove(&seqnum);
                    session.enqueue(&reply, cost);
                }
                Some(key) => {
                    if let Some(l) = pending.lanes.get_mut(&key) {
                        l.done.insert(seqnum, reply);
                    }
                    for (reply, cost) in pending.drain_ready(key) {
                        session.enqueue(&reply, cost);
                    }
                }
            }
        });
        true
    }

    /// Returns false when the session must end (protocol violation).
    fn handle_unlink(&self, u: &CmdUnlink) -> bool {
        if u.devid != self.devid {
            tracing::warn!(
                devid = u.devid,
                expected = self.devid,
                "CMD_UNLINK for wrong devid"
            );
            return false;
        }
        let mut pending = lock(&self.pending);
        let removed = pending.urbs.remove(&u.unlink_seqnum);
        let status = match removed {
            Some(p) => {
                p.cancel.cancel();
                self.inflight.fetch_sub(p.cost, Ordering::AcqRel);
                if let Some(key) = p.lane {
                    if let Some(l) = pending.lanes.get_mut(&key) {
                        l.order.retain(|&q| q != u.unlink_seqnum);
                        l.done.remove(&u.unlink_seqnum);
                    }
                    // URBs queued behind the unlinked one may now be at the head
                    for (reply, cost) in pending.drain_ready(key) {
                        self.enqueue(&reply, cost);
                    }
                }
                status::UNLINKED
            }
            // Already completed (its RET_SUBMIT was enqueued first) or never seen.
            None => 0,
        };
        self.enqueue(
            &Reply::Unlink(RetUnlink {
                seqnum: u.seqnum,
                status,
            }),
            0,
        );
        true
    }

    /// Begin executing one URB. Calls the device synchronously (see `handle_submit`) and returns
    /// the future that completes it.
    fn start(self: &Arc<Self>, req: UrbRequest) -> BoxFuture<'static, UrbResult> {
        if req.endpoint == 0
            && req.direction == Direction::Out
            && let Some(special) = classify_special(&req.setup)
        {
            let session = self.clone();
            return Box::pin(async move { UrbResult::status(session.run_special(special).await) });
        }
        self.device.submit(req)
    }

    async fn run_special(&self, special: Special) -> i32 {
        let st = match special {
            Special::SetConfiguration(v) => self.device.set_configuration(v).await,
            Special::SetInterface { interface, alt } => {
                self.device.set_interface(interface, alt).await
            }
            Special::ClearHalt(ep) => self.device.clear_halt(ep).await,
            Special::PortReset => self.device.reset().await,
        };
        if st == status::OK {
            {
                let mut alt = lock(&self.active_alt);
                match special {
                    Special::SetConfiguration(_) => alt.clear(),
                    Special::SetInterface { interface, alt: a } => {
                        alt.insert(interface, a);
                    }
                    Special::ClearHalt(_) | Special::PortReset => {}
                }
            }
            if !matches!(special, Special::ClearHalt(_)) {
                self.refresh_endpoints();
            }
        }
        tracing::debug!(?special, status = st, "intercepted control request");
        st
    }

    fn refresh_endpoints(&self) {
        let alt = lock(&self.active_alt).clone();
        let map = EndpointMap::parse(&self.device.active_config_descriptor(), &alt);
        *lock(&self.endpoints) = Arc::new(map);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_matches_stub_rx() {
        // SET_CONFIGURATION(1)
        assert_eq!(
            classify_special(&[0x00, 0x09, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00]),
            Some(Special::SetConfiguration(1))
        );
        // SET_INTERFACE(interface 2, alt 3)
        assert_eq!(
            classify_special(&[0x01, 0x0b, 0x03, 0x00, 0x02, 0x00, 0x00, 0x00]),
            Some(Special::SetInterface {
                interface: 2,
                alt: 3
            })
        );
        // CLEAR_FEATURE(ENDPOINT_HALT) ep 0x81
        assert_eq!(
            classify_special(&[0x02, 0x01, 0x00, 0x00, 0x81, 0x00, 0x00, 0x00]),
            Some(Special::ClearHalt(0x81))
        );
        // CLEAR_FEATURE with another feature selector is forwarded
        assert_eq!(
            classify_special(&[0x02, 0x01, 0x01, 0x00, 0x81, 0x00, 0x00, 0x00]),
            None
        );
        // SET_FEATURE(PORT_RESET) to the (virtual) port
        assert_eq!(
            classify_special(&[0x23, 0x03, 0x04, 0x00, 0x01, 0x00, 0x00, 0x00]),
            Some(Special::PortReset)
        );
        // SET_FEATURE(PORT_POWER) is not a reset
        assert_eq!(
            classify_special(&[0x23, 0x03, 0x08, 0x00, 0x01, 0x00, 0x00, 0x00]),
            None
        );
        // GET_DESCRIPTOR passes through
        assert_eq!(
            classify_special(&[0x80, 0x06, 0x00, 0x01, 0x00, 0x00, 0x12, 0x00]),
            None
        );
    }

    #[test]
    fn truncate_respects_char_boundaries() {
        assert_eq!(truncate("héllo", 2), "h");
        assert_eq!(truncate("abc", 10), "abc");
    }
}
