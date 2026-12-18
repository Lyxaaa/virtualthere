//! Userspace USB/IP client.
//!
//! No kernel module needed: this speaks the protocol over a plain TCP socket, so it works in
//! containers and unprivileged processes. It can list a server's exports, import a device, submit
//! any number of URBs concurrently (replies are matched by sequence number), unlink them, and run
//! the usual enumeration requests.
//!
//! ```no_run
//! # async fn demo() -> Result<(), vt_client::ClientError> {
//! let devices = vt_client::list_devices("server:3240").await?;
//! let dev = vt_client::import("server:3240", &devices[0].device.busid).await?;
//! let desc = dev.get_device_descriptor().await?;
//! println!("{:04x}:{:04x}", desc.vendor_id, desc.product_id);
//! # Ok(()) }
//! ```

pub mod descriptors;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{TcpStream, ToSocketAddrs};
use tokio::sync::{mpsc, oneshot};
use tokio::task::AbortHandle;
pub use vt_proto::mgmt::{DeviceRecord, ExportedDevice, InterfaceRecord};
use vt_proto::urb::{self, CmdSubmit, CmdUnlink, Command, Reply};
pub use vt_proto::urb::{Direction, IsoDescriptor};
use vt_proto::{ProtoError, mgmt};

use descriptors::{ConfigDescriptor, DeviceDescriptor, decode_string_descriptor};

/// `-ECONNRESET`: an unlinked URB.
pub const STATUS_UNLINKED: i32 = -104;

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("protocol error: {0}")]
    Proto(#[from] ProtoError),
    /// The server refused the import (`status` as in `OP_REP_IMPORT`: 2 busy, 3 device error,
    /// 4 no such device, others generic).
    #[error("import refused by server: {}", import_status_text(*.0))]
    ImportRefused(u32),
    /// The connection is closed (by the server, by an error, or locally).
    #[error("connection closed")]
    Closed,
    /// The URB was cancelled by an unlink.
    #[error("URB was unlinked")]
    Unlinked,
    /// The device completed the URB with a nonzero (negative errno) status.
    #[error("URB failed with status {0}")]
    Urb(i32),
    #[error("malformed descriptor: {0}")]
    BadDescriptor(&'static str),
}

fn import_status_text(status: u32) -> String {
    match status {
        mgmt::st::DEV_BUSY => "device is busy (already imported)".into(),
        mgmt::st::DEV_ERR => "device could not be opened".into(),
        mgmt::st::NODEV => "no such device".into(),
        other => format!("status {other}"),
    }
}

/// Ask a server for its exported devices (`OP_REQ_DEVLIST`). Uses a short-lived connection.
pub async fn list_devices(addr: impl ToSocketAddrs) -> Result<Vec<ExportedDevice>, ClientError> {
    let mut stream = TcpStream::connect(addr).await?;
    stream.set_nodelay(true)?;
    list_devices_on(&mut stream).await
}

/// [`list_devices`] over an already connected stream.
pub async fn list_devices_on<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
) -> Result<Vec<ExportedDevice>, ClientError> {
    mgmt::write_mgmt_request(stream, &mgmt::MgmtRequest::DevList).await?;
    Ok(mgmt::read_devlist_reply(stream).await?)
}

/// Import a device (`OP_REQ_IMPORT`) over a fresh TCP connection and start the URB phase.
pub async fn import(addr: impl ToSocketAddrs, busid: &str) -> Result<Device, ClientError> {
    let stream = TcpStream::connect(addr).await?;
    stream.set_nodelay(true)?;
    Device::import_over(stream, busid).await
}

/// What to send as one `CMD_SUBMIT`.
#[derive(Debug, Clone)]
pub struct UrbSpec {
    /// Endpoint number 0..=15, without the direction bit.
    pub endpoint: u8,
    pub direction: Direction,
    pub transfer_flags: u32,
    /// IN: bytes requested. OUT: ignored, the payload length is used.
    pub length: u32,
    pub setup: [u8; 8],
    /// OUT payload.
    pub data: Vec<u8>,
    pub interval: i32,
    pub start_frame: i32,
    pub iso: Vec<IsoDescriptor>,
}

impl UrbSpec {
    pub fn control(setup: [u8; 8], data: Vec<u8>) -> Self {
        let direction = if setup[0] & 0x80 != 0 {
            Direction::In
        } else {
            Direction::Out
        };
        let length = if direction == Direction::In {
            u16::from_le_bytes([setup[6], setup[7]]) as u32
        } else {
            data.len() as u32
        };
        Self {
            endpoint: 0,
            direction,
            transfer_flags: 0,
            length,
            setup,
            data,
            interval: 0,
            start_frame: 0,
            iso: Vec::new(),
        }
    }

    /// An IN transfer of up to `length` bytes on endpoint `endpoint` (number, no direction bit).
    pub fn input(endpoint: u8, length: u32) -> Self {
        Self {
            endpoint,
            direction: Direction::In,
            transfer_flags: 0,
            length,
            setup: [0; 8],
            data: Vec::new(),
            interval: 0,
            start_frame: 0,
            iso: Vec::new(),
        }
    }

    /// An OUT transfer of `data` on endpoint `endpoint`.
    pub fn output(endpoint: u8, data: Vec<u8>) -> Self {
        Self {
            endpoint,
            direction: Direction::Out,
            transfer_flags: 0,
            length: data.len() as u32,
            setup: [0; 8],
            data,
            interval: 0,
            start_frame: 0,
            iso: Vec::new(),
        }
    }
}

/// A completed URB (`RET_SUBMIT`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Completion {
    /// 0 or a negative errno.
    pub status: i32,
    pub actual_length: u32,
    /// IN payload.
    pub data: Vec<u8>,
    pub start_frame: i32,
    pub error_count: i32,
    pub iso: Vec<IsoDescriptor>,
}

impl Completion {
    /// `Ok(self)` when the status is 0, `Err(ClientError::Urb)` otherwise.
    pub fn ok(self) -> Result<Self, ClientError> {
        if self.status == 0 {
            Ok(self)
        } else {
            Err(ClientError::Urb(self.status))
        }
    }
}

type UrbOutcome = Result<Completion, ClientError>;

struct PendingUrb {
    is_in: bool,
    tx: oneshot::Sender<UrbOutcome>,
}

struct UnlinkWait {
    target: u32,
    tx: oneshot::Sender<i32>,
}

#[derive(Default)]
struct Table {
    urbs: HashMap<u32, PendingUrb>,
    unlinks: HashMap<u32, UnlinkWait>,
    closed: bool,
}

struct Shared {
    devid: u32,
    next_seq: AtomicU32,
    table: Mutex<Table>,
    writer: mpsc::UnboundedSender<Vec<u8>>,
}

fn lock(t: &Mutex<Table>) -> MutexGuard<'_, Table> {
    t.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    fn seq(&self) -> u32 {
        self.next_seq.fetch_add(1, Ordering::Relaxed)
    }

    /// Fail everything outstanding and refuse new work.
    fn close_all(&self) {
        let mut t = lock(&self.table);
        t.closed = true;
        for (_, p) in t.urbs.drain() {
            let _ = p.tx.send(Err(ClientError::Closed));
        }
        t.unlinks.clear(); // dropping the senders wakes the waiters with Closed
    }
}

struct Tasks(Vec<AbortHandle>);

impl Drop for Tasks {
    fn drop(&mut self) {
        for t in &self.0 {
            t.abort();
        }
    }
}

/// An imported device: submit URBs from any number of tasks concurrently. Cheap to clone; the
/// connection closes when the last clone is dropped.
#[derive(Clone)]
pub struct Device {
    shared: Arc<Shared>,
    record: Arc<DeviceRecord>,
    _tasks: Arc<Tasks>,
}

/// A URB that has been sent and is waiting for its completion.
pub struct Submitted {
    seqnum: u32,
    rx: oneshot::Receiver<UrbOutcome>,
}

impl Submitted {
    pub fn seqnum(&self) -> u32 {
        self.seqnum
    }

    /// Wait for the completion. `Err(Unlinked)` if it was cancelled by [`Device::unlink`].
    pub async fn wait(self) -> Result<Completion, ClientError> {
        self.rx.await.unwrap_or(Err(ClientError::Closed))
    }
}

impl Device {
    /// Run `OP_REQ_IMPORT` on `stream` and, on success, start the URB phase on it.
    pub async fn import_over<S>(mut stream: S, busid: &str) -> Result<Self, ClientError>
    where
        S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
    {
        mgmt::write_mgmt_request(
            &mut stream,
            &mgmt::MgmtRequest::Import {
                busid: busid.to_owned(),
            },
        )
        .await?;
        let record = match mgmt::read_import_reply(&mut stream).await? {
            Ok(r) => r,
            Err(status) => return Err(ClientError::ImportRefused(status)),
        };

        let (rd, mut wr) = tokio::io::split(stream);
        let (tx, mut rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let shared = Arc::new(Shared {
            devid: record.devid(),
            next_seq: AtomicU32::new(1),
            table: Mutex::new(Table::default()),
            writer: tx,
        });

        // One writer task owns the socket write half, so a dropped caller can never leave a
        // half-written frame behind.
        let sh = shared.clone();
        let writer = tokio::spawn(async move {
            while let Some(frame) = rx.recv().await {
                if wr.write_all(&frame).await.is_err() {
                    break;
                }
            }
            sh.close_all();
            let _ = wr.shutdown().await;
        });

        let sh = shared.clone();
        let reader = tokio::spawn(async move {
            let mut rd = BufReader::with_capacity(64 * 1024, rd);
            loop {
                let sh2 = sh.clone();
                let reply = urb::read_reply(&mut rd, move |seq| {
                    lock(&sh2.table).urbs.get(&seq).is_some_and(|p| p.is_in)
                })
                .await;
                match reply {
                    Ok(Reply::Submit(r)) => {
                        let pending = lock(&sh.table).urbs.remove(&r.seqnum);
                        match pending {
                            Some(p) => {
                                let _ = p.tx.send(Ok(Completion {
                                    status: r.status,
                                    actual_length: r.actual_length,
                                    data: r.data,
                                    start_frame: r.start_frame,
                                    error_count: r.error_count,
                                    iso: r.iso,
                                }));
                            }
                            None => {
                                tracing::warn!(seq = r.seqnum, "RET_SUBMIT for unknown seqnum");
                                break;
                            }
                        }
                    }
                    Ok(Reply::Unlink(u)) => {
                        let (wait, target) = {
                            let mut t = lock(&sh.table);
                            let wait = t.unlinks.remove(&u.seqnum);
                            let target = match &wait {
                                Some(w) if u.status == STATUS_UNLINKED => t.urbs.remove(&w.target),
                                _ => None,
                            };
                            (wait, target)
                        };
                        if let Some(p) = target {
                            let _ = p.tx.send(Err(ClientError::Unlinked));
                        }
                        if let Some(w) = wait {
                            let _ = w.tx.send(u.status);
                        }
                    }
                    Err(e) => {
                        if !e.is_eof() {
                            tracing::debug!("read error: {e}");
                        }
                        break;
                    }
                }
            }
            sh.close_all();
        });

        Ok(Self {
            shared,
            record: Arc::new(record),
            _tasks: Arc::new(Tasks(vec![writer.abort_handle(), reader.abort_handle()])),
        })
    }

    /// The device record returned by the server.
    pub fn record(&self) -> &DeviceRecord {
        &self.record
    }

    /// Send one `CMD_SUBMIT`. Returns as soon as the frame is queued; await
    /// [`Submitted::wait`] for the completion. Dropping the handle does *not* cancel the URB on
    /// the server; call [`Device::unlink`] for that.
    pub fn submit(&self, spec: UrbSpec) -> Result<Submitted, ClientError> {
        let seqnum = self.shared.seq();
        let is_in = spec.direction == Direction::In;
        let length = if is_in {
            spec.length
        } else {
            spec.data.len() as u32
        };
        let frame = urb::encode_command(&Command::Submit(CmdSubmit {
            seqnum,
            devid: self.shared.devid,
            direction: spec.direction,
            ep: spec.endpoint,
            transfer_flags: spec.transfer_flags,
            transfer_buffer_length: length,
            start_frame: spec.start_frame,
            interval: spec.interval,
            setup: spec.setup,
            data: if is_in { Vec::new() } else { spec.data },
            iso: spec.iso,
        }))?;
        let (tx, rx) = oneshot::channel();
        {
            let mut t = lock(&self.shared.table);
            if t.closed {
                return Err(ClientError::Closed);
            }
            t.urbs.insert(seqnum, PendingUrb { is_in, tx });
        }
        if self.shared.writer.send(frame).is_err() {
            lock(&self.shared.table).urbs.remove(&seqnum);
            return Err(ClientError::Closed);
        }
        Ok(Submitted { seqnum, rx })
    }

    /// Submit and wait.
    pub async fn transfer(&self, spec: UrbSpec) -> Result<Completion, ClientError> {
        self.submit(spec)?.wait().await
    }

    /// Send `CMD_UNLINK` for `seqnum` and return the server's `RET_UNLINK` status:
    /// [`STATUS_UNLINKED`] if the URB was still pending (its [`Submitted::wait`] then yields
    /// `Err(Unlinked)`), 0 if it had already completed.
    pub async fn unlink(&self, seqnum: u32) -> Result<i32, ClientError> {
        let unlink_seq = self.shared.seq();
        let frame = urb::encode_command(&Command::Unlink(CmdUnlink {
            seqnum: unlink_seq,
            devid: self.shared.devid,
            direction: Direction::Out,
            ep: 0,
            unlink_seqnum: seqnum,
        }))?;
        let (tx, rx) = oneshot::channel();
        {
            let mut t = lock(&self.shared.table);
            if t.closed {
                return Err(ClientError::Closed);
            }
            t.unlinks
                .insert(unlink_seq, UnlinkWait { target: seqnum, tx });
        }
        if self.shared.writer.send(frame).is_err() {
            lock(&self.shared.table).unlinks.remove(&unlink_seq);
            return Err(ClientError::Closed);
        }
        rx.await.map_err(|_| ClientError::Closed)
    }

    // ------------------------------------------------------------------ enumeration helpers

    /// Control IN transfer; returns the data stage.
    pub async fn control_in(&self, setup: [u8; 8]) -> Result<Vec<u8>, ClientError> {
        Ok(self
            .transfer(UrbSpec::control(setup, Vec::new()))
            .await?
            .ok()?
            .data)
    }

    /// Control OUT transfer with an optional data stage.
    pub async fn control_out(&self, setup: [u8; 8], data: Vec<u8>) -> Result<(), ClientError> {
        self.transfer(UrbSpec::control(setup, data)).await?.ok()?;
        Ok(())
    }

    /// GET_DESCRIPTOR (standard, device recipient).
    pub async fn get_descriptor(
        &self,
        kind: u8,
        index: u8,
        langid: u16,
        length: u16,
    ) -> Result<Vec<u8>, ClientError> {
        let w = [kind, index];
        let setup = [
            0x80,
            0x06,
            index,
            w[0],
            langid as u8,
            (langid >> 8) as u8,
            length as u8,
            (length >> 8) as u8,
        ];
        self.control_in(setup).await
    }

    pub async fn get_device_descriptor(&self) -> Result<DeviceDescriptor, ClientError> {
        let raw = self.get_descriptor(1, 0, 0, 18).await?;
        DeviceDescriptor::parse(&raw).ok_or(ClientError::BadDescriptor("device descriptor"))
    }

    /// Raw configuration descriptor `index` including interfaces and endpoints (two requests:
    /// first the 9-byte header for `wTotalLength`, then the whole thing).
    pub async fn get_config_descriptor_raw(&self, index: u8) -> Result<Vec<u8>, ClientError> {
        let head = self.get_descriptor(2, index, 0, 9).await?;
        if head.len() < 9 || head[1] != 2 {
            return Err(ClientError::BadDescriptor(
                "configuration descriptor header",
            ));
        }
        let total = u16::from_le_bytes([head[2], head[3]]).max(9);
        let full = self.get_descriptor(2, index, 0, total).await?;
        if full.len() < 9 {
            return Err(ClientError::BadDescriptor("configuration descriptor"));
        }
        Ok(full)
    }

    pub async fn get_config_descriptor(&self, index: u8) -> Result<ConfigDescriptor, ClientError> {
        let raw = self.get_config_descriptor_raw(index).await?;
        ConfigDescriptor::parse(&raw).ok_or(ClientError::BadDescriptor("configuration descriptor"))
    }

    /// Supported LANGIDs (string descriptor 0).
    pub async fn get_langids(&self) -> Result<Vec<u16>, ClientError> {
        let raw = self.get_descriptor(3, 0, 0, 255).await?;
        if raw.len() < 2 || raw[1] != 3 {
            return Err(ClientError::BadDescriptor("LANGID descriptor"));
        }
        let len = (raw[0] as usize).min(raw.len());
        Ok(raw[2.min(len)..len]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect())
    }

    /// String descriptor `index` in `langid`.
    pub async fn get_string(&self, index: u8, langid: u16) -> Result<String, ClientError> {
        let raw = self.get_descriptor(3, index, langid, 255).await?;
        decode_string_descriptor(&raw).ok_or(ClientError::BadDescriptor("string descriptor"))
    }

    /// SET_CONFIGURATION. The server intercepts this and applies it to the real device.
    pub async fn set_configuration(&self, value: u8) -> Result<(), ClientError> {
        self.control_out([0x00, 0x09, value, 0, 0, 0, 0, 0], Vec::new())
            .await
    }

    /// SET_INTERFACE.
    pub async fn set_interface(&self, interface: u8, alt: u8) -> Result<(), ClientError> {
        self.control_out([0x01, 0x0b, alt, 0, interface, 0, 0, 0], Vec::new())
            .await
    }

    /// CLEAR_FEATURE(ENDPOINT_HALT) on `endpoint_address` (direction bit included).
    pub async fn clear_halt(&self, endpoint_address: u8) -> Result<(), ClientError> {
        self.control_out([0x02, 0x01, 0, 0, endpoint_address, 0, 0, 0], Vec::new())
            .await
    }

    /// The virtual-hub port reset a Linux/Windows client sends: SET_FEATURE(PORT_RESET) with
    /// `bmRequestType = 0x23`.
    pub async fn port_reset(&self) -> Result<(), ClientError> {
        self.control_out([0x23, 0x03, 4, 0, 1, 0, 0, 0], Vec::new())
            .await
    }

    /// OUT transfer on endpoint `endpoint` (number); returns the bytes the device accepted.
    pub async fn transfer_out(&self, endpoint: u8, data: Vec<u8>) -> Result<u32, ClientError> {
        Ok(self
            .transfer(UrbSpec::output(endpoint, data))
            .await?
            .ok()?
            .actual_length)
    }

    /// IN transfer of up to `length` bytes on endpoint `endpoint` (number).
    pub async fn transfer_in(&self, endpoint: u8, length: u32) -> Result<Vec<u8>, ClientError> {
        Ok(self
            .transfer(UrbSpec::input(endpoint, length))
            .await?
            .ok()?
            .data)
    }
}
