//! CDC-ACM serial device (USB Communications Device Class, Abstract Control Model) that loops back
//! every byte written to it. The stock Linux `cdc_acm` driver binds to it and creates
//! `/dev/ttyACM0`.
//!
//! | Interface | Class | Endpoints |
//! |---|---|---|
//! | 0 | communications 0x02 / ACM 0x02 / AT-commands 0x01 | `0x83` interrupt IN (serial state notifications) |
//! | 1 | CDC data 0x0A | `0x81` bulk IN, `0x02` bulk OUT (512 B) |
//!
//! The communications interface carries the header, call-management, ACM and union functional
//! descriptors. Class requests handled on interface 0: SET_LINE_CODING (0x20), GET_LINE_CODING
//! (0x21), SET_CONTROL_LINE_STATE (0x22) and SEND_BREAK (0x23). A SET_CONTROL_LINE_STATE queues a
//! SERIAL_STATE notification (DCD and DSR follow DTR), like a modem would.

use std::sync::Arc;

use futures::future::BoxFuture;
use vt_usb::{DeviceInfo, Direction, TransferType, UrbRequest, UrbResult, UsbDevice, status};

use super::common::{ByteQueue, CustomConfig, EpSpec, PacketQueue, SimCommon, Spec, Ticket, lock};

pub const VENDOR_ID: u16 = 0x1209;
pub const PRODUCT_ID: u16 = 0x0002;
pub const SERIAL: &str = "VT-SIM-ACM-0001";
pub const EP_NOTIFY_IN: u8 = 0x83;
pub const EP_BULK_IN: u8 = 0x81;
pub const EP_BULK_OUT: u8 = 0x02;
/// Loopback buffer limit; a bulk OUT beyond it fails with `-EIO` instead of growing without bound.
pub const MAX_BUFFERED: usize = 4 << 20;

const REQ_SET_LINE_CODING: u8 = 0x20;
const REQ_GET_LINE_CODING: u8 = 0x21;
const REQ_SET_CONTROL_LINE_STATE: u8 = 0x22;
const REQ_SEND_BREAK: u8 = 0x23;
const NOTIFY_SERIAL_STATE: u8 = 0x20;
const LINE_CODING_LEN: usize = 7;
/// 115200 baud, 1 stop bit, no parity, 8 data bits.
const DEFAULT_LINE_CODING: [u8; LINE_CODING_LEN] = [0x00, 0xc2, 0x01, 0x00, 0, 0, 8];

/// `dwDTERate` plus format, parity and data bits as sent by SET_LINE_CODING.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineCoding {
    pub baud: u32,
    /// 0 = 1 stop bit, 1 = 1.5, 2 = 2.
    pub stop_bits: u8,
    /// 0 none, 1 odd, 2 even, 3 mark, 4 space.
    pub parity: u8,
    pub data_bits: u8,
}

impl LineCoding {
    fn from_bytes(b: &[u8; LINE_CODING_LEN]) -> Self {
        Self {
            baud: u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            stop_bits: b[4],
            parity: b[5],
            data_bits: b[6],
        }
    }
}

fn config_descriptor() -> Vec<u8> {
    let mut c = vec![9, 2, 0, 0, 2, 1, 0, 0x80, 50];
    // interface 0: communications, ACM, AT commands
    c.extend([9, 4, 0, 0, 1, 0x02, 0x02, 0x01, 0]);
    c.extend([5, 0x24, 0x00, 0x10, 0x01]); // header, bcdCDC 1.10
    c.extend([5, 0x24, 0x01, 0x00, 1]); // call management: none, data interface 1
    c.extend([4, 0x24, 0x02, 0x02]); // ACM: line coding + serial state
    c.extend([5, 0x24, 0x06, 0, 1]); // union: master 0, slave 1
    c.extend([7, 5, EP_NOTIFY_IN, 3, 16, 0, 9]);
    // interface 1: CDC data
    c.extend([9, 4, 1, 0, 2, 0x0a, 0x00, 0x00, 0]);
    c.extend([7, 5, EP_BULK_IN, 2, 0, 2, 0]);
    c.extend([7, 5, EP_BULK_OUT, 2, 0, 2, 0]);
    let total = c.len() as u16;
    c[2..4].copy_from_slice(&total.to_le_bytes());
    c
}

struct Line {
    coding: [u8; LINE_CODING_LEN],
    control_state: u16,
    breaks: u32,
}

struct Inner {
    busid: String,
    common: SimCommon,
    data: ByteQueue,
    notifications: PacketQueue,
    line: std::sync::Mutex<Line>,
}

/// See the module docs.
#[derive(Clone)]
pub struct CdcAcmDevice {
    inner: Arc<Inner>,
}

impl CdcAcmDevice {
    /// `busid` like `"1-1"`; the device number is taken from its last component when numeric.
    pub fn new(busid: &str) -> Self {
        let devnum = busid
            .rsplit('-')
            .next()
            .and_then(|n| n.parse().ok())
            .unwrap_or(1);
        let common = SimCommon::new(Spec {
            busid: busid.to_owned(),
            path: "sim/cdc-acm".into(),
            label: "VirtualThere simulated CDC-ACM serial device".into(),
            busnum: 1,
            devnum,
            vendor_id: VENDOR_ID,
            product_id: PRODUCT_ID,
            bcd_device: 0x0100,
            device_class: [0x02, 0x00, 0x00],
            interface_class: [0x02, 0x02, 0x01],
            strings: [
                "VirtualThere".into(),
                "Simulated CDC-ACM loopback".into(),
                SERIAL.into(),
            ],
            endpoints: vec![
                EpSpec {
                    address: EP_NOTIFY_IN,
                    attributes: 3,
                    max_packet: 16,
                    interval: 9,
                },
                EpSpec {
                    address: EP_BULK_IN,
                    attributes: 2,
                    max_packet: 512,
                    interval: 0,
                },
                EpSpec {
                    address: EP_BULK_OUT,
                    attributes: 2,
                    max_packet: 512,
                    interval: 0,
                },
            ],
            custom: Some(CustomConfig {
                descriptor: config_descriptor(),
                interfaces: vec![[0x02, 0x02, 0x01], [0x0a, 0x00, 0x00]],
            }),
        });
        Self {
            inner: Arc::new(Inner {
                busid: busid.to_owned(),
                common,
                data: ByteQueue::new(),
                notifications: PacketQueue::new(16),
                line: std::sync::Mutex::new(Line {
                    coding: DEFAULT_LINE_CODING,
                    control_state: 0,
                    breaks: 0,
                }),
            }),
        }
    }

    /// The line coding last set by the host (115200 8N1 until the host sets one).
    pub fn line_coding(&self) -> LineCoding {
        LineCoding::from_bytes(&lock(&self.inner.line).coding)
    }

    /// `wValue` of the last SET_CONTROL_LINE_STATE: bit 0 = DTR, bit 1 = RTS.
    pub fn control_line_state(&self) -> u16 {
        lock(&self.inner.line).control_state
    }

    /// Number of SEND_BREAK requests received.
    pub fn breaks(&self) -> u32 {
        lock(&self.inner.line).breaks
    }
}

impl Inner {
    fn class_request(&self, urb: &UrbRequest) -> UrbResult {
        let s = urb.setup;
        let (bm, req) = (s[0], s[1]);
        let value = u16::from_le_bytes([s[2], s[3]]);
        let index = u16::from_le_bytes([s[4], s[5]]);
        let wlength = u16::from_le_bytes([s[6], s[7]]) as usize;
        // class requests addressed to the communications interface (number 0)
        if bm & 0x1f != 1 || index != 0 || !self.common.is_configured() {
            return UrbResult::status(status::STALL);
        }
        match (bm & 0x80 != 0, req) {
            (false, REQ_SET_LINE_CODING) => {
                let Ok(coding) = <[u8; LINE_CODING_LEN]>::try_from(urb.data.as_slice()) else {
                    return UrbResult::status(status::STALL);
                };
                lock(&self.line).coding = coding;
                let c = LineCoding::from_bytes(&coding);
                tracing::info!(
                    "cdc-acm {}: SET_LINE_CODING {} baud, {} data bits, parity {}, stop {}",
                    self.busid,
                    c.baud,
                    c.data_bits,
                    c.parity,
                    c.stop_bits
                );
                UrbResult::output(urb.data.len() as u32)
            }
            (true, REQ_GET_LINE_CODING) => {
                let mut data = lock(&self.line).coding.to_vec();
                data.truncate(wlength.min(urb.length as usize));
                UrbResult::input(data)
            }
            (false, REQ_SET_CONTROL_LINE_STATE) => {
                lock(&self.line).control_state = value;
                tracing::info!(
                    "cdc-acm {}: SET_CONTROL_LINE_STATE DTR={} RTS={}",
                    self.busid,
                    value & 1,
                    (value >> 1) & 1
                );
                // SERIAL_STATE: DCD (bit 0) and DSR (bit 1) follow DTR (bit 0 of wValue)
                let state: u16 = if value & 1 != 0 { 0x0003 } else { 0 };
                let mut n = vec![0xa1, NOTIFY_SERIAL_STATE, 0, 0, 0, 0, 2, 0];
                n.extend(state.to_le_bytes());
                self.notifications.push(n);
                UrbResult::output(0)
            }
            (false, REQ_SEND_BREAK) => {
                lock(&self.line).breaks += 1;
                UrbResult::output(0)
            }
            _ => UrbResult::status(status::STALL),
        }
    }

    /// Everything that does not wait. `submit` runs this before returning its future, so effects
    /// (queued OUT data, class requests) happen in the order URBs were submitted: the kernel
    /// queues many bulk OUT URBs back to back and the loopback must not reorder them.
    fn immediate(&self, urb: &UrbRequest) -> Option<UrbResult> {
        if urb.endpoint == 0 {
            if urb.setup[0] & 0x60 == 0x20 {
                return Some(self.class_request(urb));
            }
            return Some(self.common.control(urb));
        }
        match (urb.endpoint, urb.direction, urb.transfer_type) {
            (3, Direction::In, TransferType::Interrupt) => self
                .common
                .is_halted(EP_NOTIFY_IN)
                .then(|| UrbResult::status(status::STALL)),
            (2, Direction::Out, TransferType::Bulk) => {
                if self.common.is_halted(EP_BULK_OUT) {
                    return Some(UrbResult::status(status::STALL));
                }
                if self.data.len() + urb.data.len() > MAX_BUFFERED {
                    return Some(UrbResult::status(status::IO));
                }
                self.data.push(&urb.data);
                Some(UrbResult::output(urb.data.len() as u32))
            }
            (1, Direction::In, TransferType::Bulk) => {
                if self.common.is_halted(EP_BULK_IN) {
                    return Some(UrbResult::status(status::STALL));
                }
                (urb.length == 0).then(|| UrbResult::input(Vec::new()))
            }
            _ => Some(UrbResult::status(status::STALL)),
        }
    }

    /// The IN transfers that wait (only reached when `immediate` returned `None`).
    async fn wait_in(&self, urb: UrbRequest, ticket: Ticket) -> UrbResult {
        if urb.endpoint == 3 {
            let mut n = self.notifications.pop(ticket).await;
            if (urb.length as usize) < n.len() {
                n.truncate(urb.length as usize);
                return UrbResult {
                    status: status::OVERFLOW,
                    data: n,
                    ..Default::default()
                };
            }
            return UrbResult::input(n);
        }
        UrbResult::input(self.data.pop(ticket, urb.length as usize).await)
    }

    fn reset_state(&self) {
        self.data.clear();
        self.notifications.clear();
        let mut line = lock(&self.line);
        line.coding = DEFAULT_LINE_CODING;
        line.control_state = 0;
    }
}

impl UsbDevice for CdcAcmDevice {
    fn info(&self) -> DeviceInfo {
        self.inner.common.info()
    }

    fn active_config_descriptor(&self) -> Vec<u8> {
        self.inner.common.active_config_descriptor()
    }

    fn open(&self) -> BoxFuture<'_, Result<(), i32>> {
        Box::pin(async move {
            self.inner.common.open()?;
            self.inner.reset_state();
            Ok(())
        })
    }

    fn close(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            self.inner.reset_state();
            self.inner.common.close();
        })
    }

    fn submit(&self, urb: UrbRequest) -> BoxFuture<'static, UrbResult> {
        if let Some(r) = self.inner.immediate(&urb) {
            return Box::pin(std::future::ready(r));
        }
        // take the place in the reader line now, in submission order
        let ticket = if urb.endpoint == 3 {
            self.inner.notifications.reserve()
        } else {
            self.inner.data.reserve()
        };
        let inner = self.inner.clone();
        Box::pin(async move { inner.wait_in(urb, ticket).await })
    }

    fn set_configuration(&self, value: u8) -> BoxFuture<'_, i32> {
        Box::pin(async move { self.inner.common.set_configuration(value) })
    }

    fn set_interface(&self, interface: u8, alt_setting: u8) -> BoxFuture<'_, i32> {
        Box::pin(async move { self.inner.common.set_interface(interface, alt_setting) })
    }

    fn clear_halt(&self, endpoint_address: u8) -> BoxFuture<'_, i32> {
        Box::pin(async move { self.inner.common.clear_halt(endpoint_address) })
    }

    fn reset(&self) -> BoxFuture<'_, i32> {
        Box::pin(async move {
            self.inner.reset_state();
            self.inner.common.reset()
        })
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::super::common::testutil::{setup, urb, walk_descriptors};
    use super::*;

    fn ctl_in(bm: u8, req: u8, value: u16, index: u16, len: u16) -> UrbRequest {
        urb(
            0,
            Direction::In,
            TransferType::Control,
            setup(bm, req, value, index, len),
            Vec::new(),
            len as u32,
        )
    }

    fn ctl_out(bm: u8, req: u8, value: u16, index: u16, data: Vec<u8>) -> UrbRequest {
        urb(
            0,
            Direction::Out,
            TransferType::Control,
            setup(bm, req, value, index, data.len() as u16),
            data,
            0,
        )
    }

    #[test]
    fn descriptors_are_valid_cdc_acm() {
        let dev = CdcAcmDevice::new("1-3");
        let info = dev.info();
        assert_eq!(info.busid, "1-3");
        assert_eq!(info.devnum, 3);
        assert_eq!(info.device_class, 0x02);
        assert_eq!(
            info.interfaces
                .iter()
                .map(|i| (i.class, i.subclass, i.protocol))
                .collect::<Vec<_>>(),
            [(2, 2, 1), (0x0a, 0, 0)]
        );
        let d = walk_descriptors(&dev.active_config_descriptor());
        let kinds: Vec<u8> = d.iter().map(|(k, _)| *k).collect();
        // config, comm iface, 4 functional descriptors, notify ep, data iface, 2 bulk eps
        assert_eq!(kinds, [2, 4, 0x24, 0x24, 0x24, 0x24, 5, 4, 5, 5]);
        assert_eq!(d[0].1[4], 2, "bNumInterfaces");
        let func = |n: usize| &d[n].1;
        assert_eq!(&func(2)[2..], &[0x00, 0x10, 0x01], "header, bcdCDC 1.10");
        assert_eq!(func(3)[2], 0x01, "call management");
        assert_eq!(func(3)[4], 1, "call management data interface");
        assert_eq!(
            &func(4)[2..],
            &[0x02, 0x02],
            "ACM, line coding + serial state"
        );
        assert_eq!(&func(5)[2..], &[0x06, 0, 1], "union master 0 slave 1");
        // the union members are real interfaces with the right classes
        assert_eq!(&d[1].1[5..8], &[0x02, 0x02, 0x01]);
        assert_eq!(&d[7].1[2..8], &[1, 0, 2, 0x0a, 0x00, 0x00]);
        // endpoints: one interrupt IN on the control interface, bulk IN and OUT on the data one
        assert_eq!(d[6].1[2..4], [0x83, 3]);
        assert_eq!(d[8].1[2..4], [0x81, 2]);
        assert_eq!(d[9].1[2..4], [0x02, 2]);
        assert_eq!(d[1].1[4], 1, "comm interface bNumEndpoints");
        assert_eq!(d[7].1[4], 2, "data interface bNumEndpoints");
    }

    #[tokio::test]
    async fn line_coding_and_control_line_state() {
        let dev = CdcAcmDevice::new("1-1");
        // default 115200 8N1
        let r = dev.submit(ctl_in(0xa1, REQ_GET_LINE_CODING, 0, 0, 7)).await;
        assert_eq!(
            (r.status, r.data.as_slice()),
            (0, &[0x00, 0xc2, 0x01, 0, 0, 0, 8][..])
        );
        // 9600 baud, 2 stop bits, even parity, 7 data bits
        let coding = vec![0x80, 0x25, 0, 0, 2, 2, 7];
        let r = dev
            .submit(ctl_out(0x21, REQ_SET_LINE_CODING, 0, 0, coding.clone()))
            .await;
        assert_eq!((r.status, r.actual_length), (0, 7));
        assert_eq!(
            dev.line_coding(),
            LineCoding {
                baud: 9600,
                stop_bits: 2,
                parity: 2,
                data_bits: 7
            }
        );
        let r = dev.submit(ctl_in(0xa1, REQ_GET_LINE_CODING, 0, 0, 7)).await;
        assert_eq!(r.data, coding);
        // GET_LINE_CODING with a short wLength truncates
        let r = dev.submit(ctl_in(0xa1, REQ_GET_LINE_CODING, 0, 0, 4)).await;
        assert_eq!(r.data, &coding[..4]);
        // wrong payload length stalls and leaves the coding alone
        let r = dev
            .submit(ctl_out(0x21, REQ_SET_LINE_CODING, 0, 0, vec![1, 2, 3]))
            .await;
        assert_eq!(r.status, status::STALL);
        assert_eq!(dev.line_coding().baud, 9600);

        let r = dev
            .submit(ctl_out(
                0x21,
                REQ_SET_CONTROL_LINE_STATE,
                0x3,
                0,
                Vec::new(),
            ))
            .await;
        assert_eq!(r.status, 0);
        assert_eq!(dev.control_line_state(), 3);
        let r = dev
            .submit(ctl_out(0x21, REQ_SEND_BREAK, 0xffff, 0, Vec::new()))
            .await;
        assert_eq!((r.status, dev.breaks()), (0, 1));
        // unknown class request, wrong interface, wrong direction
        for bad in [
            ctl_out(0x21, 0x40, 0, 0, Vec::new()),
            ctl_out(0x21, REQ_SET_CONTROL_LINE_STATE, 0, 1, Vec::new()),
            ctl_in(0xa1, REQ_SET_LINE_CODING, 0, 0, 7),
        ] {
            assert_eq!(dev.submit(bad).await.status, status::STALL);
        }
        // standard requests still work
        let r = dev.submit(ctl_in(0x80, 0x06, 0x0200, 0, 255)).await;
        assert_eq!(r.data, dev.active_config_descriptor());
    }

    #[tokio::test]
    async fn dtr_queues_serial_state_notification() {
        let dev = CdcAcmDevice::new("1-1");
        let notify_in = || {
            urb(
                3,
                Direction::In,
                TransferType::Interrupt,
                [0; 8],
                Vec::new(),
                16,
            )
        };
        // nothing to report: the notification URB stays pending
        let pending =
            tokio::time::timeout(Duration::from_millis(50), dev.submit(notify_in())).await;
        assert!(pending.is_err());
        dev.submit(ctl_out(0x21, REQ_SET_CONTROL_LINE_STATE, 3, 0, Vec::new()))
            .await;
        let r = dev.submit(notify_in()).await;
        assert_eq!(r.data, [0xa1, 0x20, 0, 0, 0, 0, 2, 0, 3, 0]);
        dev.submit(ctl_out(0x21, REQ_SET_CONTROL_LINE_STATE, 0, 0, Vec::new()))
            .await;
        let r = dev.submit(notify_in()).await;
        assert_eq!(r.data, [0xa1, 0x20, 0, 0, 0, 0, 2, 0, 0, 0]);
    }

    #[tokio::test]
    async fn bulk_loopback_preserves_every_byte() {
        let dev = CdcAcmDevice::new("1-1");
        let payload: Vec<u8> = (0..70_000u32)
            .map(|i| (i.wrapping_mul(2654435761) >> 13) as u8)
            .collect();
        for chunk in payload.chunks(4096) {
            let r = dev
                .submit(urb(
                    2,
                    Direction::Out,
                    TransferType::Bulk,
                    [0; 8],
                    chunk.to_vec(),
                    chunk.len() as u32,
                ))
                .await;
            assert_eq!((r.status, r.actual_length as usize), (0, chunk.len()));
        }
        let mut back = Vec::new();
        while back.len() < payload.len() {
            let r = dev
                .submit(urb(
                    1,
                    Direction::In,
                    TransferType::Bulk,
                    [0; 8],
                    Vec::new(),
                    1024,
                ))
                .await;
            assert_eq!(r.status, 0);
            assert!(!r.data.is_empty() && r.data.len() <= 1024);
            back.extend(r.data);
        }
        assert_eq!(back, payload);
        // empty again: an IN URB now waits for data instead of returning
        let waiting = tokio::time::timeout(
            Duration::from_millis(50),
            dev.submit(urb(
                1,
                Direction::In,
                TransferType::Bulk,
                [0; 8],
                Vec::new(),
                64,
            )),
        )
        .await;
        assert!(waiting.is_err());
    }

    #[tokio::test]
    async fn loopback_buffer_is_bounded_and_wrong_endpoints_stall() {
        let dev = CdcAcmDevice::new("1-1");
        let big = vec![0u8; MAX_BUFFERED];
        let out = |d: Vec<u8>| {
            let n = d.len() as u32;
            urb(2, Direction::Out, TransferType::Bulk, [0; 8], d, n)
        };
        assert_eq!(dev.submit(out(big)).await.status, 0);
        assert_eq!(dev.submit(out(vec![1])).await.status, status::IO);
        // bulk IN on the OUT endpoint number / interrupt OUT on the notification endpoint stall
        let r = dev
            .submit(urb(
                2,
                Direction::In,
                TransferType::Bulk,
                [0; 8],
                Vec::new(),
                8,
            ))
            .await;
        assert_eq!(r.status, status::STALL);
        let r = dev
            .submit(urb(
                3,
                Direction::Out,
                TransferType::Interrupt,
                [0; 8],
                vec![1],
                1,
            ))
            .await;
        assert_eq!(r.status, status::STALL);
    }

    #[tokio::test]
    async fn interfaces_accept_set_interface_zero_only() {
        let dev = CdcAcmDevice::new("1-1");
        assert_eq!(dev.set_interface(0, 0).await, 0);
        assert_eq!(dev.set_interface(1, 0).await, 0);
        assert_eq!(dev.set_interface(2, 0).await, status::INVALID);
        assert_eq!(dev.set_interface(1, 1).await, status::INVALID);
        let r = dev.submit(ctl_in(0x81, 0x0a, 0, 1, 1)).await;
        assert_eq!(r.data, [0]);
    }
}
