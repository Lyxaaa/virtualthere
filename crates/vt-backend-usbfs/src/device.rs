//! [`UsbfsDevice`]: the `vt_usb::UsbDevice` implementation over usbfs.
//!
//! # URB lifecycle (the part that must never use-after-free or leak)
//!
//! * `submit` builds a [`UrbSlot`] (the `usbdevfs_urb` and its data buffer in one heap
//!   allocation), hands its address to `USBDEVFS_SUBMITURB` and stores the owning [`SlotBox`] in
//!   `Shared::inner.pending`, keyed by that address, all under one lock.
//! * The kernel writes status and IN data into the slot **only while the URB is being reaped**
//!   (`USBDEVFS_REAPURBNDELAY`), so the slot must stay allocated until the reaper has taken it
//!   back, or until the fd is closed. The slot is therefore freed in exactly two places: by the
//!   reaper after the kernel returned its pointer, and when [`Shared`] is dropped (fd closed
//!   first, see the field order there).
//! * Dropping the future returned by `submit` calls `USBDEVFS_DISCARDURB` for exactly that URB and
//!   detaches the result channel. The slot stays in `pending` until the kernel completes it
//!   (with `-ENOENT`), then the reaper frees it. A discard issued after the URB already completed
//!   gets `EINVAL`, which is fine: the reaper still frees it, nobody receives the data.
//! * Discard and reap both take the `pending` lock, and a slot is removed from `pending` before it
//!   is freed, so a stale future can never discard a recycled address: each entry also carries a
//!   unique id that the guard must match.

use std::collections::HashMap;
use std::future::ready;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use futures::future::BoxFuture;
use tokio::sync::{Notify, oneshot};
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};
use vt_usb::{
    DeviceInfo, Direction, Speed, TransferType, UrbRequest, UrbResult, UsbDevice, status,
};

use crate::desc::{self, Descriptors};
use crate::io::{Errno, UrbPtr, UsbIo};
use crate::mt76;
use crate::sys::{
    URB_SHORT_NOT_OK, URB_TYPE_BULK, URB_TYPE_CONTROL, URB_TYPE_INTERRUPT, URB_ZERO_PACKET,
    UsbdevfsUrb,
};

/// Upper bound for the data stage of one URB.
pub const MAX_URB_BYTES: usize = 16 * 1024 * 1024;
const CONTROL_TIMEOUT_MS: u32 = 1000;
const DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

/// Keeps count of allocated URB slots so tests can prove nothing leaks.
struct LiveToken(Arc<AtomicUsize>);

impl LiveToken {
    fn new(counter: &Arc<AtomicUsize>) -> Self {
        counter.fetch_add(1, Ordering::SeqCst);
        Self(counter.clone())
    }
}

impl Drop for LiveToken {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    /// Data stage starts 8 bytes into the buffer (after the setup packet).
    Control {
        is_in: bool,
    },
    Data {
        is_in: bool,
    },
}

/// One URB and its buffer. `urb` must stay the first field: the kernel hands back the address of
/// the `usbdevfs_urb`, which is also the address of the slot.
#[repr(C)]
pub(crate) struct UrbSlot {
    urb: UsbdevfsUrb,
    buf: Vec<u8>,
    kind: Kind,
    _live: LiveToken,
}

/// Owning raw pointer to a heap [`UrbSlot`]. A raw pointer (not a `Box`) because the kernel
/// writes through its own copy of the address while we hold this.
struct SlotBox(*mut UrbSlot);

// SAFETY: the slot is only touched through this owner (or by the kernel during reap/submit).
unsafe impl Send for SlotBox {}

impl SlotBox {
    fn new(slot: UrbSlot) -> Self {
        Self(Box::into_raw(Box::new(slot)))
    }
    fn urb_ptr(&self) -> UrbPtr {
        UrbPtr(self.0.cast())
    }
}

impl Drop for SlotBox {
    fn drop(&mut self) {
        // SAFETY: created by Box::into_raw in `new`, freed exactly once here. Callers guarantee
        // the kernel no longer references it (reaped, or fd closed).
        drop(unsafe { Box::from_raw(self.0) });
    }
}

struct Pending {
    id: u64,
    slot: SlotBox,
    tx: Option<oneshot::Sender<UrbResult>>,
    discard_sent: bool,
}

#[derive(Default)]
struct Inner {
    pending: HashMap<usize, Pending>,
}

pub(crate) struct Shared {
    // FIELD ORDER MATTERS: `io` owns the fd and is dropped first, so by the time the pending
    // slots in `inner` are freed the kernel can no longer write into them.
    io: Arc<dyn UsbIo>,
    inner: Mutex<Inner>,
    gone: AtomicBool,
    reaper_alive: AtomicBool,
    next_id: AtomicU64,
    idle: Notify,
    live: Arc<AtomicUsize>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn is_gone(&self) -> bool {
        self.gone.load(Ordering::SeqCst)
    }

    /// The device disappeared: every waiter completes with `-ENODEV`. Slots stay allocated until
    /// reaped or the fd is closed.
    fn mark_gone_locked(&self, inner: &mut Inner) {
        if !self.gone.swap(true, Ordering::SeqCst) {
            debug!("usb device is gone, failing pending URBs");
        }
        for p in inner.pending.values_mut() {
            if let Some(tx) = p.tx.take() {
                let _ = tx.send(UrbResult::status(status::NO_DEVICE));
            }
        }
    }

    fn mark_gone(&self) {
        let mut inner = self.lock();
        self.mark_gone_locked(&mut inner);
    }

    /// Record an errno from an ioctl; `ENODEV` means the device is gone.
    fn note<T>(&self, r: Result<T, Errno>) -> Result<T, Errno> {
        if matches!(r, Err(libc::ENODEV)) {
            self.mark_gone();
        }
        r
    }

    /// Called by the guard of a dropped `submit` future.
    fn discard(&self, key: usize, id: u64) {
        let mut inner = self.lock();
        let Some(p) = inner.pending.get_mut(&key) else {
            return;
        };
        if p.id != id {
            return;
        }
        p.tx = None;
        if p.discard_sent {
            return;
        }
        p.discard_sent = true;
        let ptr = p.slot.urb_ptr();
        // SAFETY: the slot is still in `pending` (we hold the lock), so the address is live and
        // belongs to this very URB.
        match unsafe { self.io.discard_urb(ptr) } {
            Ok(()) => {}
            Err(libc::EINVAL) => debug!("discard: URB already completed, waiting for reap"),
            Err(libc::ENODEV) => self.mark_gone_locked(&mut inner),
            Err(e) => warn!("USBDEVFS_DISCARDURB failed: errno {e}"),
        }
    }

    /// Discard every pending URB and tell remaining waiters they were unlinked.
    fn cancel_all(&self) {
        let mut inner = self.lock();
        let keys: Vec<usize> = inner.pending.keys().copied().collect();
        for k in keys {
            let Some(p) = inner.pending.get_mut(&k) else {
                continue;
            };
            if let Some(tx) = p.tx.take() {
                let _ = tx.send(UrbResult::status(status::UNLINKED));
            }
            if p.discard_sent {
                continue;
            }
            p.discard_sent = true;
            let ptr = p.slot.urb_ptr();
            // SAFETY: as in `discard`.
            match unsafe { self.io.discard_urb(ptr) } {
                Ok(()) | Err(libc::EINVAL) => {}
                Err(libc::ENODEV) => {
                    self.mark_gone_locked(&mut inner);
                    break;
                }
                Err(e) => warn!("USBDEVFS_DISCARDURB failed: errno {e}"),
            }
        }
    }

    /// Wait until the reaper took every pending URB back. `false` on timeout / dead reaper.
    async fn wait_idle(&self, timeout: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let notified = self.idle.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.lock().pending.is_empty() {
                return true;
            }
            if !self.reaper_alive.load(Ordering::SeqCst) {
                return false;
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                return false;
            }
        }
    }

    /// The kernel returned `ptr`: free the slot and deliver the result if somebody still waits.
    fn complete(&self, ptr: UrbPtr) {
        let (pending, now_idle) = {
            let mut inner = self.lock();
            let p = inner.pending.remove(&(ptr.0 as usize));
            (p, inner.pending.is_empty())
        };
        let Some(mut p) = pending else {
            warn!("kernel returned an unknown URB {:p}; ignoring", ptr.0);
            return;
        };
        let result = build_result(&p.slot);
        let tx = p.tx.take();
        drop(p); // frees the slot: the kernel is done with it
        if let Some(tx) = tx {
            let _ = tx.send(result);
        }
        if now_idle {
            self.idle.notify_waiters();
        }
    }
}

async fn reaper(shared: Arc<Shared>) {
    loop {
        match shared.io.reap_urb().await {
            Ok(ptr) => shared.complete(ptr),
            Err(libc::ENODEV) => {
                shared.mark_gone();
                break;
            }
            Err(e) => {
                warn!("USBDEVFS_REAPURBNDELAY failed with errno {e}; treating the device as lost");
                shared.mark_gone();
                break;
            }
        }
    }
    shared.reaper_alive.store(false, Ordering::SeqCst);
    shared.idle.notify_waiters();
}

/// Map a usbfs URB status (negative errno) to the USB/IP status carried back to the client.
pub fn map_urb_status(s: i32) -> i32 {
    match s {
        0 => status::OK,
        -2 | -104 => status::UNLINKED, // ENOENT after DISCARDURB, ECONNRESET
        -108 | -19 => status::NO_DEVICE, // ESHUTDOWN, ENODEV
        s if s > 0 => status::IO,
        s => s, // EPIPE -32, EOVERFLOW -75, EPROTO -71, EREMOTEIO -121, ETIMEDOUT -110, ...
    }
}

fn errno_status(e: Errno) -> i32 {
    -e.abs()
}

fn build_result(slot: &SlotBox) -> UrbResult {
    // SAFETY: the kernel has returned this URB; nobody else references the slot.
    let slot = unsafe { &*slot.0 };
    let st = map_urb_status(slot.urb.status);
    let actual = usize::try_from(slot.urb.actual_length).unwrap_or(0);
    match slot.kind {
        Kind::Control { is_in: true } => {
            let data = slot.buf.get(8..).unwrap_or(&[]);
            UrbResult {
                status: st,
                data: data[..actual.min(data.len())].to_vec(),
                ..Default::default()
            }
        }
        Kind::Data { is_in: true } => UrbResult {
            status: st,
            data: slot.buf[..actual.min(slot.buf.len())].to_vec(),
            ..Default::default()
        },
        Kind::Control { is_in: false } | Kind::Data { is_in: false } => UrbResult {
            status: st,
            actual_length: actual as u32,
            ..Default::default()
        },
    }
}

/// Translate a USB/IP request into a usbfs URB. Pure, so it is unit tested directly.
fn build_slot(req: &UrbRequest, live: &Arc<AtomicUsize>) -> Result<UrbSlot, i32> {
    if req.transfer_type == TransferType::Isochronous || !req.iso_packets.is_empty() {
        return Err(status::NOT_SUPPORTED);
    }
    let mut flags = 0;
    if req.transfer_flags & 0x1 != 0 {
        flags |= URB_SHORT_NOT_OK;
    }
    if req.transfer_flags & 0x40 != 0 {
        flags |= URB_ZERO_PACKET;
    }

    let (urb_type, endpoint, kind, buf) =
        if req.transfer_type == TransferType::Control || req.endpoint == 0 {
            let wlen = usize::from(u16::from_le_bytes([req.setup[6], req.setup[7]]));
            let is_in = req.setup[0] & 0x80 != 0 && wlen > 0;
            let mut buf = Vec::with_capacity(8 + wlen);
            buf.extend_from_slice(&req.setup);
            if is_in {
                buf.resize(8 + wlen, 0);
            } else {
                if req.data.len() != wlen {
                    return Err(status::INVALID);
                }
                buf.extend_from_slice(&req.data);
            }
            (
                URB_TYPE_CONTROL,
                if is_in { 0x80 } else { 0 },
                Kind::Control { is_in },
                buf,
            )
        } else {
            let is_in = req.direction == Direction::In;
            let len = if is_in {
                req.length as usize
            } else {
                req.data.len()
            };
            if len > MAX_URB_BYTES {
                return Err(status::INVALID);
            }
            let ep = (req.endpoint & 0x0f) | if is_in { 0x80 } else { 0 };
            let t = match req.transfer_type {
                TransferType::Interrupt => URB_TYPE_INTERRUPT,
                _ => URB_TYPE_BULK,
            };
            let buf = if is_in {
                vec![0u8; len]
            } else {
                req.data.clone()
            };
            (t, ep, Kind::Data { is_in }, buf)
        };

    let mut slot = UrbSlot {
        urb: UsbdevfsUrb::zeroed(),
        buf,
        kind,
        _live: LiveToken::new(live),
    };
    slot.urb.type_ = urb_type;
    slot.urb.endpoint = endpoint;
    slot.urb.flags = flags;
    slot.urb.buffer = slot.buf.as_mut_ptr().cast();
    slot.urb.buffer_length = i32::try_from(slot.buf.len()).map_err(|_| status::INVALID)?;
    Ok(slot)
}

struct DiscardGuard {
    shared: Arc<Shared>,
    key: usize,
    id: u64,
    armed: bool,
}

impl DiscardGuard {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for DiscardGuard {
    fn drop(&mut self) {
        if self.armed {
            self.shared.discard(self.key, self.id);
        }
    }
}

/// Interfaces claimed by this export, guarded by the lifecycle lock.
struct Claims {
    claimed: Vec<u8>,
    /// The device may still carry state from an earlier user (a previous session, or whoever had
    /// it before this process) and must be reset before the next client sees it.
    needs_reset: bool,
    /// A client session is using the device (`open` succeeded, `close` not called yet).
    in_session: bool,
}

impl Default for Claims {
    fn default() -> Self {
        Self {
            claimed: Vec::new(),
            // Nothing is known about a device we were just handed.
            needs_reset: true,
            in_session: false,
        }
    }
}

struct Meta {
    busid: String,
    path: String,
    busnum: u32,
    devnum: u32,
    label: String,
    speed: Speed,
    descriptors: Descriptors,
    serial: Option<String>,
    rebind_on_close: bool,
}

/// A USB device reached through a usbfs file descriptor.
pub struct UsbfsDevice {
    shared: Arc<Shared>,
    meta: Meta,
    config_value: Mutex<u8>,
    ops: tokio::sync::Mutex<Claims>,
    reaper: JoinHandle<()>,
}

/// What identifies a physical device across re-enumeration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub vendor_id: u16,
    pub product_id: u16,
    pub bcd_device: u16,
    pub serial: Option<String>,
}

/// Read VID/PID and the serial string of the device behind `io`.
pub(crate) fn identify(io: &dyn UsbIo) -> io::Result<Identity> {
    let raw = io
        .read_descriptors()
        .map_err(io::Error::from_raw_os_error)?;
    let d = desc::parse(&raw)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?
        .device;
    Ok(Identity {
        vendor_id: d.vendor_id,
        product_id: d.product_id,
        bcd_device: d.bcd_device,
        serial: read_string(io, d.serial_index),
    })
}

/// Where the fd came from, for `DeviceInfo.path` / bus numbers.
#[derive(Debug, Clone, Default)]
pub struct Location {
    pub path: Option<String>,
    pub busnum: Option<u32>,
    pub devnum: Option<u32>,
}

pub(crate) struct Params {
    pub busid: String,
    pub label: String,
    pub location: Location,
    pub rebind_on_close: bool,
}

impl UsbfsDevice {
    /// Build a device on top of an [`UsbIo`]. Must run inside a tokio runtime.
    pub(crate) fn with_io(io: Arc<dyn UsbIo>, p: Params) -> io::Result<Self> {
        if p.busid.is_empty() || p.busid.len() > 31 || !p.busid.is_ascii() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "busid must be 1..=31 ASCII bytes",
            ));
        }
        if tokio::runtime::Handle::try_current().is_err() {
            return Err(io::Error::other(
                "UsbfsDevice must be created inside a tokio runtime",
            ));
        }
        let raw = io
            .read_descriptors()
            .map_err(io::Error::from_raw_os_error)?;
        let descriptors =
            desc::parse(&raw).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        if descriptors.configs.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "device reports no configuration",
            ));
        }

        // Which configuration is active? Ask the device.
        let mut cv = [0u8; 1];
        let config_value =
            match io.control([0x80, 8, 0, 0, 0, 0, 1, 0], &mut cv, CONTROL_TIMEOUT_MS) {
                Ok(1) => cv[0],
                Err(libc::ENODEV) => return Err(io::Error::from_raw_os_error(libc::ENODEV)),
                other => {
                    let fallback = desc::config_value(&descriptors.configs[0]);
                    warn!(
                        "GET_CONFIGURATION failed ({other:?}); assuming configuration {fallback}"
                    );
                    fallback
                }
            };

        let active = descriptors
            .configs
            .iter()
            .find(|c| desc::config_value(c) == config_value);
        let speed = match io.get_speed() {
            Ok(v) if v != 0 => desc::speed_from_ioctl(v),
            r => {
                let g = desc::guess_speed(&descriptors.device, active.map(Vec::as_slice));
                debug!("USBDEVFS_GET_SPEED unavailable ({r:?}); guessing {g:?} from descriptors");
                g
            }
        };
        let serial = read_string(&*io, descriptors.device.serial_index);

        let live = Arc::new(AtomicUsize::new(0));
        let shared = Arc::new(Shared {
            io,
            inner: Mutex::new(Inner::default()),
            gone: AtomicBool::new(false),
            reaper_alive: AtomicBool::new(true),
            next_id: AtomicU64::new(1),
            idle: Notify::new(),
            live,
        });
        let reaper = tokio::spawn(reaper(shared.clone()));
        let busnum = p.location.busnum.unwrap_or(1);
        let devnum = p.location.devnum.unwrap_or(1);
        let path = p
            .location
            .path
            .unwrap_or_else(|| format!("/dev/bus/usb/{busnum:03}/{devnum:03}"));
        Ok(Self {
            shared,
            meta: Meta {
                busid: p.busid,
                path,
                busnum,
                devnum,
                label: p.label,
                speed,
                descriptors,
                serial,
                rebind_on_close: p.rebind_on_close,
            },
            config_value: Mutex::new(config_value),
            ops: tokio::sync::Mutex::new(Claims::default()),
            reaper,
        })
    }

    pub(crate) fn set_label(&mut self, label: String) {
        self.meta.label = label;
    }

    pub fn busid(&self) -> &str {
        &self.meta.busid
    }

    /// Serial number string, if the device has one and it could be read.
    pub fn serial(&self) -> Option<&str> {
        self.meta.serial.as_deref()
    }

    pub fn device_descriptor(&self) -> &desc::DeviceDescriptor {
        &self.meta.descriptors.device
    }

    /// True once an ioctl reported `ENODEV` or the reaper saw the device disappear.
    pub fn is_gone(&self) -> bool {
        self.shared.is_gone()
    }

    /// Number of URB slots currently allocated (pending in the kernel or awaiting reap).
    pub fn live_urbs(&self) -> usize {
        self.shared.live.load(Ordering::SeqCst)
    }

    fn active_config_value(&self) -> u8 {
        *self.config_value.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn config_bytes(&self, value: u8) -> Option<&Vec<u8>> {
        self.meta
            .descriptors
            .configs
            .iter()
            .find(|c| desc::config_value(c) == value)
    }

    fn active_interfaces(&self) -> Vec<u8> {
        self.config_bytes(self.active_config_value())
            .map(|c| desc::interface_numbers(c))
            .unwrap_or_default()
    }

    async fn blocking<R: Send + 'static>(
        &self,
        f: impl FnOnce(&dyn UsbIo) -> R + Send + 'static,
    ) -> Result<R, Errno> {
        let io = self.shared.io.clone();
        tokio::task::spawn_blocking(move || f(&*io))
            .await
            .map_err(|_| libc::EIO)
    }

    async fn claim_all(&self, claims: &mut Claims, ifaces: Vec<u8>) -> Result<(), Errno> {
        for n in ifaces {
            if claims.claimed.contains(&n) {
                continue;
            }
            let r = self.blocking(move |io| claim_one(io, n)).await?;
            match self.shared.note(r) {
                Ok(()) => claims.claimed.push(n),
                Err(e) => {
                    warn!(
                        "cannot claim interface {n} of {}: errno {e}",
                        self.meta.busid
                    );
                    self.release_all(claims, false).await;
                    return Err(e);
                }
            }
        }
        Ok(())
    }

    async fn release_all(&self, claims: &mut Claims, rebind: bool) {
        for n in std::mem::take(&mut claims.claimed) {
            if self.shared.is_gone() {
                continue;
            }
            let r = self
                .blocking(move |io| io.release_interface(n))
                .await
                .and_then(|r| r);
            if let Err(e) = self.shared.note(r) {
                debug!("release interface {n}: errno {e}");
            }
            if rebind {
                // Best effort: give the interface back to the kernel driver (xpad, hid, ...).
                let _ = self.blocking(move |io| io.kernel_connect(n)).await;
            }
        }
    }

    /// Reset the device if an earlier user may have left state behind.
    ///
    /// Linux `usbip-host` does this after every session (`stub_device_reset` in `stub_dev.c`), and
    /// usbip-win2 relies on it: it never asks for a reset when it enumerates the device. It resets
    /// the USB side only; see [`Self::stop_firmware`] for a chip that keeps running through it.
    ///
    /// Only `ENODEV` is an error: some kernels refuse the reset to apps, and sharing the device
    /// without it is still better than not sharing it at all. The reset stays due in that case.
    async fn reset_if_needed(&self, claims: &mut Claims) -> Result<(), Errno> {
        if !claims.needs_reset {
            return Ok(());
        }
        let r = self.blocking(|io| io.reset()).await.and_then(|r| r);
        match self.shared.note(r) {
            Ok(()) => {
                claims.needs_reset = false;
                Ok(())
            }
            Err(libc::ENODEV) => Err(libc::ENODEV),
            Err(e) => {
                warn!(
                    "{}: reset between sessions failed (errno {e}); the next client may find the \
                     device in a stale state",
                    self.meta.busid
                );
                Ok(())
            }
        }
    }

    /// Stop firmware an earlier user left running in an Xbox Wireless Adapter (see [`mt76`]).
    /// Does nothing for any other device. The interfaces must be claimed.
    async fn stop_firmware(&self) -> Result<(), Errno> {
        let d = &self.meta.descriptors.device;
        if !mt76::is_xbox_adapter(d.vendor_id, d.product_id) {
            return Ok(());
        }
        if !self.chip(mt76::firmware_running).await? {
            return Ok(());
        }
        self.chip(mt76::stop_mac).await?;
        tokio::time::sleep(mt76::MAC_STOP_DELAY).await;
        for endpoint in mt76::IN_ENDPOINTS {
            self.drain(endpoint).await;
        }
        self.chip(mt76::reset_mcu).await?;
        for _ in 0..mt76::POLL_RETRIES {
            tokio::time::sleep(mt76::POLL_DELAY).await;
            if !self.chip(mt76::firmware_running).await? {
                info!("{}: stopped the adapter's old firmware", self.meta.busid);
                return Ok(());
            }
        }
        Err(libc::ETIMEDOUT)
    }

    async fn chip<R: Send + 'static>(
        &self,
        f: fn(&dyn UsbIo) -> Result<R, Errno>,
    ) -> Result<R, Errno> {
        let r = self.blocking(f).await.and_then(|r| r);
        self.shared.note(r)
    }

    /// Read and drop what a bulk IN endpoint still holds.
    async fn drain(&self, endpoint: u8) {
        let end = tokio::time::Instant::now() + mt76::DRAIN_LIMIT;
        while tokio::time::Instant::now() < end {
            let read = self.submit(UrbRequest {
                seqnum: 0,
                endpoint,
                direction: Direction::In,
                transfer_type: TransferType::Bulk,
                transfer_flags: 0,
                length: mt76::DRAIN_LEN,
                setup: [0; 8],
                data: Vec::new(),
                interval: 0,
                start_frame: 0,
                iso_packets: Vec::new(),
            });
            // Dropping the unfinished read discards its URB.
            match tokio::time::timeout(mt76::DRAIN_QUIET, read).await {
                Ok(r) if r.status == status::OK => {}
                _ => break,
            }
        }
        self.shared.wait_idle(DRAIN_TIMEOUT).await;
    }

    /// Run one state-changing ioctl and turn its errno into a status.
    async fn simple(
        &self,
        f: impl FnOnce(&dyn UsbIo) -> Result<(), Errno> + Send + 'static,
    ) -> i32 {
        let _lock = self.ops.lock().await;
        if self.shared.is_gone() {
            return status::NO_DEVICE;
        }
        let r = self.blocking(f).await.and_then(|r| r);
        match self.shared.note(r) {
            Ok(()) => status::OK,
            Err(e) => errno_status(e),
        }
    }
}

/// Claim one interface: `DISCONNECT_CLAIM`, else `IOCTL(DISCONNECT)` + `CLAIMINTERFACE`, else a
/// plain `CLAIMINTERFACE`.
pub(crate) fn claim_one(io: &dyn UsbIo, n: u8) -> Result<(), Errno> {
    match io.disconnect_claim(n) {
        Ok(()) => return Ok(()),
        Err(libc::ENODEV) => return Err(libc::ENODEV),
        Err(e) => debug!("DISCONNECT_CLAIM({n}) failed with errno {e}; falling back"),
    }
    if let Err(libc::ENODEV) = io.kernel_disconnect(n) {
        return Err(libc::ENODEV); // any other error: no driver bound / not permitted, try the plain claim
    }
    io.claim_interface(n)
}

/// Read a string descriptor by index (best effort, English if available).
pub(crate) fn read_string(io: &dyn UsbIo, index: u8) -> Option<String> {
    if index == 0 {
        return None;
    }
    let mut langs = [0u8; 255];
    let langid = match io.control(
        [0x80, 6, 0, 3, 0, 0, 255, 0],
        &mut langs,
        CONTROL_TIMEOUT_MS,
    ) {
        Ok(n) if n >= 4 => u16::from_le_bytes([langs[2], langs[3]]),
        _ => 0x0409,
    };
    let mut buf = [0u8; 255];
    let [lo, hi] = langid.to_le_bytes();
    let n = io
        .control(
            [0x80, 6, index, 3, lo, hi, 255, 0],
            &mut buf,
            CONTROL_TIMEOUT_MS,
        )
        .ok()?;
    desc::decode_string(&buf[..n])
}

impl UsbDevice for UsbfsDevice {
    fn info(&self) -> DeviceInfo {
        let cv = self.active_config_value();
        let d = &self.meta.descriptors.device;
        DeviceInfo {
            busid: self.meta.busid.clone(),
            path: self.meta.path.clone(),
            busnum: self.meta.busnum,
            devnum: self.meta.devnum,
            speed: self.meta.speed,
            vendor_id: d.vendor_id,
            product_id: d.product_id,
            bcd_device: d.bcd_device,
            device_class: d.class,
            device_subclass: d.subclass,
            device_protocol: d.protocol,
            configuration_value: cv,
            num_configurations: d.num_configurations,
            interfaces: self
                .config_bytes(cv)
                .map(|c| desc::interface_infos(c))
                .unwrap_or_default(),
            label: self.meta.label.clone(),
        }
    }

    fn active_config_descriptor(&self) -> Vec<u8> {
        self.config_bytes(self.active_config_value())
            .cloned()
            .unwrap_or_default()
    }

    fn open(&self) -> BoxFuture<'_, Result<(), i32>> {
        Box::pin(async move {
            let mut claims = self.ops.lock().await;
            if self.shared.is_gone() {
                return Err(status::NO_DEVICE);
            }
            self.reset_if_needed(&mut claims)
                .await
                .map_err(errno_status)?;
            let ifaces = self.active_interfaces();
            self.claim_all(&mut claims, ifaces)
                .await
                .map_err(errno_status)?;
            // Never hand out an adapter that still runs: a refused import is harmless, the driver
            // that meets such an adapter takes the whole PC down.
            if let Err(e) = self.stop_firmware().await {
                warn!(
                    "{}: import refused, the adapter's old firmware does not stop (errno {e}); \
                     unplug the adapter and plug it in again",
                    self.meta.busid
                );
                self.release_all(&mut claims, false).await;
                return Err(errno_status(e));
            }
            // From here on the client can change the device.
            claims.needs_reset = true;
            claims.in_session = true;
            Ok(())
        })
    }

    fn close(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            let mut claims = self.ops.lock().await;
            self.shared.cancel_all();
            if !self.shared.wait_idle(DRAIN_TIMEOUT).await && !self.shared.is_gone() {
                warn!(
                    "{}: URBs still pending after close, they are freed when the device is dropped",
                    self.meta.busid
                );
            }
            // While the interfaces are still ours, so no kernel driver grabs them in between.
            if std::mem::take(&mut claims.in_session) && !self.shared.is_gone() {
                // Now rather than at the next import: the radio would keep serving controllers.
                if let Err(e) = self.stop_firmware().await {
                    warn!(
                        "{}: cannot stop the adapter's firmware (errno {e})",
                        self.meta.busid
                    );
                }
                if !self.shared.is_gone() && self.reset_if_needed(&mut claims).await.is_err() {
                    debug!("{}: device re-enumerated on reset", self.meta.busid);
                }
            }
            let rebind = self.meta.rebind_on_close;
            self.release_all(&mut claims, rebind).await;
        })
    }

    fn submit(&self, urb: UrbRequest) -> BoxFuture<'static, UrbResult> {
        let shared = self.shared.clone();
        if shared.is_gone() {
            return Box::pin(ready(UrbResult::status(status::NO_DEVICE)));
        }
        let slot = match build_slot(&urb, &shared.live) {
            Ok(s) => SlotBox::new(s),
            Err(st) => return Box::pin(ready(UrbResult::status(st))),
        };
        let ptr = slot.urb_ptr();
        let key = ptr.0 as usize;
        let id = shared.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        {
            let mut inner = shared.lock();
            // SAFETY: the slot is heap allocated, never moved, and stays in `pending` until the
            // reaper frees it after the kernel returned it (or the fd is closed first).
            match unsafe { shared.io.submit_urb(ptr) } {
                Ok(()) => {
                    inner.pending.insert(
                        key,
                        Pending {
                            id,
                            slot,
                            tx: Some(tx),
                            discard_sent: false,
                        },
                    );
                }
                Err(e) => {
                    if e == libc::ENODEV {
                        shared.mark_gone_locked(&mut inner);
                    }
                    drop(inner);
                    return Box::pin(ready(UrbResult::status(errno_status(e))));
                }
            }
        }
        let mut guard = DiscardGuard {
            shared,
            key,
            id,
            armed: true,
        };
        Box::pin(async move {
            let r = rx.await;
            guard.disarm();
            r.unwrap_or_else(|_| UrbResult::status(status::NO_DEVICE))
        })
    }

    fn set_configuration(&self, value: u8) -> BoxFuture<'_, i32> {
        Box::pin(async move {
            let mut claims = self.ops.lock().await;
            if self.shared.is_gone() {
                return status::NO_DEVICE;
            }
            if value != 0 && self.config_bytes(value).is_none() {
                return status::INVALID;
            }
            // Clients (usbip-win2 in particular) send SET_CONFIGURATION for the configuration that
            // is already active while enumerating. Re-running it would release our claims and ask
            // the kernel to reconfigure, which on Android can hit SELinux/EBUSY and lets kernel
            // drivers rebind. Nothing changes, so report success without touching the device.
            if value != 0 && value == self.active_config_value() {
                return status::OK;
            }
            self.release_all(&mut claims, false).await;
            let r = self
                .blocking(move |io| io.set_configuration(value))
                .await
                .and_then(|r| r);
            if let Err(e) = self.shared.note(r) {
                // Put the old state back as far as possible, but never report success.
                let old = self.active_interfaces();
                let _ = self.claim_all(&mut claims, old).await;
                return errno_status(e);
            }
            *self.config_value.lock().unwrap_or_else(|e| e.into_inner()) = value;
            let ifaces = self.active_interfaces();
            match self.claim_all(&mut claims, ifaces).await {
                Ok(()) => status::OK,
                Err(e) => errno_status(e),
            }
        })
    }

    fn set_interface(&self, interface: u8, alt_setting: u8) -> BoxFuture<'_, i32> {
        Box::pin(self.simple(move |io| io.set_interface(interface, alt_setting)))
    }

    fn clear_halt(&self, endpoint_address: u8) -> BoxFuture<'_, i32> {
        Box::pin(self.simple(move |io| io.clear_halt(endpoint_address)))
    }

    fn reset(&self) -> BoxFuture<'_, i32> {
        Box::pin(async move {
            let mut claims = self.ops.lock().await;
            if self.shared.is_gone() {
                return status::NO_DEVICE;
            }
            let r = self.blocking(|io| io.reset()).await.and_then(|r| r);
            if let Err(e) = self.shared.note(r) {
                // ENODEV here means the reset re-enumerated the device: it is a new device now.
                return errno_status(e);
            }
            // A reset may unbind usbfs from the interfaces; claim them again.
            let again = std::mem::take(&mut claims.claimed);
            match self.claim_all(&mut claims, again).await {
                Ok(()) => status::OK,
                Err(e) => errno_status(e),
            }
        })
    }
}

impl Drop for UsbfsDevice {
    fn drop(&mut self) {
        self.reaper.abort();
        // Nobody will reap any more: waiters must not hang. Slots are freed when `Shared` goes,
        // after the fd was closed.
        let mut inner = self.shared.lock();
        for p in inner.pending.values_mut() {
            if let Some(tx) = p.tx.take() {
                let _ = tx.send(UrbResult::status(status::NO_DEVICE));
            }
        }
    }
}

#[cfg(test)]
mod tests;
