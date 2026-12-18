//! Descriptor building and standard control request handling shared by the simulated devices.

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use tokio::sync::Notify;
use vt_usb::{DeviceInfo, InterfaceInfo, Speed, UrbRequest, UrbResult, status};

/// US English, the only language the simulated devices speak.
pub const LANGID_EN_US: u16 = 0x0409;
const EBUSY: i32 = -16;

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One endpoint of the single interface.
#[derive(Debug, Clone, Copy)]
pub(crate) struct EpSpec {
    pub address: u8,
    /// bmAttributes: 2 = bulk, 3 = interrupt.
    pub attributes: u8,
    pub max_packet: u16,
    pub interval: u8,
}

pub(crate) struct Spec {
    pub busid: String,
    pub path: String,
    pub label: String,
    pub busnum: u32,
    pub devnum: u32,
    pub vendor_id: u16,
    pub product_id: u16,
    pub bcd_device: u16,
    pub device_class: [u8; 3],
    pub interface_class: [u8; 3],
    /// Manufacturer, product, serial (string indexes 1..=3).
    pub strings: [String; 3],
    pub endpoints: Vec<EpSpec>,
}

fn string_descriptor(s: &str) -> Vec<u8> {
    let units: Vec<u16> = s.encode_utf16().take(126).collect();
    let mut d = vec![(2 + units.len() * 2) as u8, 3];
    for u in units {
        d.extend_from_slice(&u.to_le_bytes());
    }
    d
}

/// State and descriptors common to all simulated devices.
pub(crate) struct SimCommon {
    spec: Spec,
    device_descriptor: Vec<u8>,
    config_descriptor: Vec<u8>,
    configured: AtomicU8,
    alt: AtomicU8,
    halted: Mutex<HashSet<u8>>,
    opened: AtomicBool,
}

impl SimCommon {
    pub fn new(spec: Spec) -> Self {
        let mut dev = vec![18, 1, 0x00, 0x02]; // bcdUSB 2.00
        dev.extend_from_slice(&spec.device_class);
        dev.push(64); // bMaxPacketSize0
        dev.extend_from_slice(&spec.vendor_id.to_le_bytes());
        dev.extend_from_slice(&spec.product_id.to_le_bytes());
        dev.extend_from_slice(&spec.bcd_device.to_le_bytes());
        dev.extend_from_slice(&[1, 2, 3, 1]); // iManufacturer, iProduct, iSerialNumber, 1 config

        let total = 9 + 9 + 7 * spec.endpoints.len();
        let mut cfg = vec![9, 2, total as u8, (total >> 8) as u8, 1, 1, 0, 0x80, 50];
        cfg.extend_from_slice(&[9, 4, 0, 0, spec.endpoints.len() as u8]);
        cfg.extend_from_slice(&spec.interface_class);
        cfg.push(0);
        for e in &spec.endpoints {
            cfg.extend_from_slice(&[7, 5, e.address, e.attributes]);
            cfg.extend_from_slice(&e.max_packet.to_le_bytes());
            cfg.push(e.interval);
        }
        debug_assert_eq!(cfg.len(), total);

        Self {
            spec,
            device_descriptor: dev,
            config_descriptor: cfg,
            configured: AtomicU8::new(1),
            alt: AtomicU8::new(0),
            halted: Mutex::new(HashSet::new()),
            opened: AtomicBool::new(false),
        }
    }

    pub fn is_configured(&self) -> bool {
        self.configured.load(Ordering::Acquire) != 0
    }

    pub fn is_halted(&self, address: u8) -> bool {
        lock(&self.halted).contains(&address)
    }

    pub fn info(&self) -> DeviceInfo {
        let configured = self.configured.load(Ordering::Acquire);
        DeviceInfo {
            busid: self.spec.busid.clone(),
            path: self.spec.path.clone(),
            busnum: self.spec.busnum,
            devnum: self.spec.devnum,
            speed: Speed::High,
            vendor_id: self.spec.vendor_id,
            product_id: self.spec.product_id,
            bcd_device: self.spec.bcd_device,
            device_class: self.spec.device_class[0],
            device_subclass: self.spec.device_class[1],
            device_protocol: self.spec.device_class[2],
            configuration_value: configured,
            num_configurations: 1,
            interfaces: if configured != 0 {
                vec![InterfaceInfo {
                    class: self.spec.interface_class[0],
                    subclass: self.spec.interface_class[1],
                    protocol: self.spec.interface_class[2],
                }]
            } else {
                Vec::new()
            },
            label: self.spec.label.clone(),
        }
    }

    pub fn active_config_descriptor(&self) -> Vec<u8> {
        if self.is_configured() {
            self.config_descriptor.clone()
        } else {
            Vec::new()
        }
    }

    pub fn open(&self) -> Result<(), i32> {
        self.opened
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| ())
            .map_err(|_| EBUSY)
    }

    pub fn close(&self) {
        lock(&self.halted).clear();
        self.opened.store(false, Ordering::Release);
    }

    pub fn set_configuration(&self, value: u8) -> i32 {
        match value {
            0 | 1 => {
                self.configured.store(value, Ordering::Release);
                self.alt.store(0, Ordering::Release);
                lock(&self.halted).clear();
                status::OK
            }
            _ => status::INVALID,
        }
    }

    pub fn set_interface(&self, interface: u8, alt: u8) -> i32 {
        if !self.is_configured() || interface != 0 || alt != 0 {
            return status::INVALID;
        }
        self.alt.store(alt, Ordering::Release);
        lock(&self.halted).clear();
        status::OK
    }

    pub fn clear_halt(&self, address: u8) -> i32 {
        if !self.has_endpoint(address) {
            return status::INVALID;
        }
        lock(&self.halted).remove(&address);
        status::OK
    }

    pub fn reset(&self) -> i32 {
        lock(&self.halted).clear();
        self.alt.store(0, Ordering::Release);
        status::OK
    }

    fn has_endpoint(&self, address: u8) -> bool {
        self.spec.endpoints.iter().any(|e| e.address == address)
    }

    fn other_speed_config(&self) -> Vec<u8> {
        let mut cfg = self.config_descriptor.clone();
        cfg[1] = 7;
        // Full speed: bulk and interrupt packets are at most 64 bytes.
        let mut i = 0;
        while i + 2 <= cfg.len() {
            let len = cfg[i] as usize;
            if len < 2 || i + len > cfg.len() {
                break;
            }
            if cfg[i + 1] == 5 && len >= 7 {
                let mps = u16::from_le_bytes([cfg[i + 4], cfg[i + 5]]).min(64);
                cfg[i + 4..i + 6].copy_from_slice(&mps.to_le_bytes());
            }
            i += len;
        }
        cfg
    }

    /// Standard control requests (bmRequestType type bits = 0). Everything else stalls.
    pub fn control(&self, urb: &UrbRequest) -> UrbResult {
        let s = urb.setup;
        let (bm, req) = (s[0], s[1]);
        let value = u16::from_le_bytes([s[2], s[3]]);
        let index = u16::from_le_bytes([s[4], s[5]]);
        let wlength = u16::from_le_bytes([s[6], s[7]]) as usize;
        if bm & 0x60 != 0 {
            return UrbResult::status(status::STALL); // class/vendor requests: none supported
        }
        let recipient = bm & 0x1f;
        let limit = wlength.min(urb.length as usize);
        let reply = |mut data: Vec<u8>| {
            data.truncate(limit);
            UrbResult::input(data)
        };
        if bm & 0x80 != 0 {
            match (req, recipient) {
                (0x06, 0) => {
                    let (kind, idx) = ((value >> 8) as u8, (value & 0xff) as u8);
                    match (kind, idx) {
                        (1, 0) => reply(self.device_descriptor.clone()),
                        (2, 0) => reply(self.config_descriptor.clone()),
                        (3, 0) => reply(vec![4, 3, 0x09, 0x04]),
                        (3, i @ 1..=3) if index == LANGID_EN_US || index == 0 => {
                            reply(string_descriptor(&self.spec.strings[i as usize - 1]))
                        }
                        (6, 0) => {
                            let d = &self.device_descriptor;
                            reply(vec![10, 6, d[2], d[3], d[4], d[5], d[6], 64, 1, 0])
                        }
                        (7, 0) => reply(self.other_speed_config()),
                        _ => UrbResult::status(status::STALL),
                    }
                }
                (0x00, 0 | 1) => reply(vec![0, 0]), // bus powered, no remote wakeup / interface
                (0x00, 2) => {
                    if self.has_endpoint(index as u8) {
                        reply(vec![self.is_halted(index as u8) as u8, 0])
                    } else {
                        UrbResult::status(status::STALL)
                    }
                }
                (0x08, 0) => reply(vec![self.configured.load(Ordering::Acquire)]),
                (0x0a, 1) if index == 0 && self.is_configured() => {
                    reply(vec![self.alt.load(Ordering::Acquire)])
                }
                _ => UrbResult::status(status::STALL),
            }
        } else {
            let ok = || UrbResult::output(urb.data.len() as u32);
            match (req, recipient) {
                (0x05, 0) => ok(), // SET_ADDRESS
                (0x09, 0) if self.set_configuration(value as u8) == 0 => ok(),
                (0x0b, 1) if self.set_interface(index as u8, value as u8) == 0 => ok(),
                (0x03, 2) if value == 0 && self.has_endpoint(index as u8) => {
                    lock(&self.halted).insert(index as u8); // SET_FEATURE(ENDPOINT_HALT)
                    ok()
                }
                (0x01, 2) if value == 0 && self.clear_halt(index as u8) == 0 => ok(),
                _ => UrbResult::status(status::STALL),
            }
        }
    }
}

/// A byte FIFO whose readers wait until data arrives. Cancel-safe: bytes are taken in the same
/// poll that completes the wait, so a dropped read never loses data.
pub(crate) struct ByteQueue {
    queue: Mutex<VecDeque<u8>>,
    notify: Notify,
}

impl ByteQueue {
    pub fn new() -> Self {
        Self {
            queue: Mutex::new(VecDeque::new()),
            notify: Notify::new(),
        }
    }

    pub fn push(&self, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        lock(&self.queue).extend(data.iter().copied());
        self.notify.notify_waiters();
    }

    pub fn clear(&self) {
        lock(&self.queue).clear();
    }

    /// Wait until at least one byte is queued, then take up to `max` bytes.
    pub async fn pop(&self, max: usize) -> Vec<u8> {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let mut q = lock(&self.queue);
                if !q.is_empty() {
                    let n = max.min(q.len());
                    return q.drain(..n).collect();
                }
            }
            notified.await;
        }
    }
}
