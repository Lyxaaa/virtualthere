//! Wired Xbox 360 controller (VID 0x045E, PID 0x028E) that the mainline `xpad` driver binds as
//! "Microsoft X-Box 360 pad".
//!
//! One vendor-specific interface (class `0xFF`, subclass `0x5D`, protocol `0x01`) with
//! `0x81` interrupt IN and `0x01` interrupt OUT, 32-byte packets, like interface 0 of the real
//! device.
//!
//! ## Input (interrupt IN)
//! A 20-byte report is delivered every `interval` (default 10 ms) but only while an IN URB is
//! pending, so a controller nobody reads does not advance. The report stream is a pure function of
//! the report counter (which restarts at 0 whenever a client imports the device):
//! - A (`BTN_SOUTH`) is down for 10 reports, up for 10 reports, ... (toggles every 100 ms),
//! - the left stick X sweeps -32000..=31360..-32000 in a triangle with a period of 200 reports
//!   (2 s, 640 per step), left stick Y stays centred.
//!
//! Report layout: `00 14 <buttons lo> <buttons hi> LT RT LX(le16) LY(le16) RX RY 6 zero bytes`;
//! buttons lo = dpad (`0x01` up .. `0x08` right), start `0x10`, back `0x20`, L3 `0x40`, R3 `0x80`;
//! buttons hi = LB `0x01`, RB `0x02`, guide `0x04`, A `0x10`, B `0x20`, X `0x40`, Y `0x80`.
//!
//! ## Output (interrupt OUT), as sent by `xpad`
//! - LED: `01 03 <pattern>` (3 bytes),
//! - rumble: `00 08 00 <strong> <weak> 00 00 00` (8 bytes).
//!
//! Both are logged at `info` and remembered ([`Xbox360Device::last_rumble`], [`Xbox360Device::last_led`]).
//! `xpad` also issues the vendor control request `0xC1 / 0x01 / wValue 0x0100` (20 bytes) when it
//! starts input; it is answered with zeros.

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use tokio::time::Instant;
use vt_usb::{DeviceInfo, Direction, TransferType, UrbRequest, UrbResult, UsbDevice, status};

use super::common::{CustomConfig, EpSpec, SimCommon, Spec, Ticket, Turnstile, lock};

pub const VENDOR_ID: u16 = 0x045e;
pub const PRODUCT_ID: u16 = 0x028e;
pub const SERIAL: &str = "VT-SIM-XBOX360-0001";
pub const EP_INT_IN: u8 = 0x81;
pub const EP_INT_OUT: u8 = 0x01;
pub const REPORT_LEN: usize = 20;
/// Default time between two delivered reports.
pub const DEFAULT_INTERVAL: Duration = Duration::from_millis(10);
/// Reports per A-button phase (down or up): 10 reports at 10 ms = 100 ms.
pub const A_TOGGLE_REPORTS: u32 = 10;
/// Reports per full left-stick sweep (-32000 up to 31360 and back).
pub const STICK_PERIOD_REPORTS: u32 = 200;
const STICK_STEP: i32 = 640;
const BTN_A: u8 = 0x10;

/// A decoded input report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Report {
    pub a: bool,
    pub left_x: i16,
    pub left_y: i16,
}

/// The pattern's state for report number `counter`.
pub fn pattern(counter: u32) -> Report {
    let phase = (counter % STICK_PERIOD_REPORTS) as i32;
    let half = (STICK_PERIOD_REPORTS / 2) as i32;
    let step = if phase < half {
        phase
    } else {
        STICK_PERIOD_REPORTS as i32 - phase
    };
    Report {
        a: (counter / A_TOGGLE_REPORTS) % 2 == 1,
        left_x: (-32000 + step * STICK_STEP) as i16,
        left_y: 0,
    }
}

/// The 20-byte wire form of report number `counter`.
pub fn build_report(counter: u32) -> [u8; REPORT_LEN] {
    let p = pattern(counter);
    let mut r = [0u8; REPORT_LEN];
    r[1] = REPORT_LEN as u8;
    if p.a {
        r[3] |= BTN_A;
    }
    r[6..8].copy_from_slice(&p.left_x.to_le_bytes());
    r[8..10].copy_from_slice(&p.left_y.to_le_bytes());
    r
}

/// Decode a report as produced by [`build_report`]; `None` for anything else.
pub fn parse_report(b: &[u8]) -> Option<Report> {
    if b.len() != REPORT_LEN || b[0] != 0 || b[1] != REPORT_LEN as u8 {
        return None;
    }
    Some(Report {
        a: b[3] & BTN_A != 0,
        left_x: i16::from_le_bytes([b[6], b[7]]),
        left_y: i16::from_le_bytes([b[8], b[9]]),
    })
}

/// A rumble packet decoded from interrupt OUT.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rumble {
    /// Left (low frequency) motor, 0..=255.
    pub strong: u8,
    /// Right (high frequency) motor, 0..=255.
    pub weak: u8,
}

/// An interrupt OUT packet, decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Output {
    Led(u8),
    Rumble(Rumble),
}

/// Decode what `xpad` sends on interrupt OUT; `None` for anything else.
pub fn parse_output(b: &[u8]) -> Option<Output> {
    match b {
        [0x01, 0x03, pattern] => Some(Output::Led(*pattern)),
        [0x00, 0x08, 0x00, strong, weak, 0, 0, 0] => Some(Output::Rumble(Rumble {
            strong: *strong,
            weak: *weak,
        })),
        _ => None,
    }
}

fn config_descriptor() -> Vec<u8> {
    let mut c = vec![9, 2, 0, 0, 1, 1, 0, 0xa0, 0xfa];
    c.extend([9, 4, 0, 0, 2, 0xff, 0x5d, 0x01, 0]);
    // the vendor descriptor real controllers carry between interface and endpoints (xpad ignores it)
    c.extend([
        17, 0x21, 0x00, 0x01, 0x01, 0x25, 0x81, 0x14, 0, 0, 0, 0, 0x13, 0x01, 0x08, 0, 0,
    ]);
    c.extend([7, 5, EP_INT_IN, 3, 32, 0, 4]);
    c.extend([7, 5, EP_INT_OUT, 3, 32, 0, 8]);
    let total = c.len() as u16;
    c[2..4].copy_from_slice(&total.to_le_bytes());
    c
}

struct State {
    counter: u32,
    last_report: Option<Instant>,
    last_rumble: Option<Rumble>,
    last_led: Option<u8>,
    rumble_packets: u32,
    led_packets: u32,
}

struct Inner {
    busid: String,
    common: SimCommon,
    turns: Turnstile,
    state: std::sync::Mutex<State>,
    interval: Duration,
}

/// See the module docs.
#[derive(Clone)]
pub struct Xbox360Device {
    inner: Arc<Inner>,
}

impl Xbox360Device {
    pub fn new(busid: &str) -> Self {
        Self::with_interval(busid, DEFAULT_INTERVAL)
    }

    /// Like [`new`](Self::new) with a custom time between reports.
    pub fn with_interval(busid: &str, interval: Duration) -> Self {
        let devnum = busid
            .rsplit('-')
            .next()
            .and_then(|n| n.parse().ok())
            .unwrap_or(1);
        let common = SimCommon::new(Spec {
            busid: busid.to_owned(),
            path: "sim/xbox360".into(),
            label: "Xbox 360 controller (simulated)".into(),
            busnum: 1,
            devnum,
            vendor_id: VENDOR_ID,
            product_id: PRODUCT_ID,
            bcd_device: 0x0114,
            device_class: [0xff, 0xff, 0xff],
            interface_class: [0xff, 0x5d, 0x01],
            strings: ["Microsoft".into(), "Controller".into(), SERIAL.into()],
            endpoints: vec![
                EpSpec {
                    address: EP_INT_IN,
                    attributes: 3,
                    max_packet: 32,
                    interval: 4,
                },
                EpSpec {
                    address: EP_INT_OUT,
                    attributes: 3,
                    max_packet: 32,
                    interval: 8,
                },
            ],
            custom: Some(CustomConfig {
                descriptor: config_descriptor(),
                interfaces: vec![[0xff, 0x5d, 0x01]],
            }),
        });
        Self {
            inner: Arc::new(Inner {
                busid: busid.to_owned(),
                common,
                turns: Turnstile::new(),
                state: std::sync::Mutex::new(State {
                    counter: 0,
                    last_report: None,
                    last_rumble: None,
                    last_led: None,
                    rumble_packets: 0,
                    led_packets: 0,
                }),
                interval,
            }),
        }
    }

    /// The last rumble packet received on interrupt OUT.
    pub fn last_rumble(&self) -> Option<Rumble> {
        lock(&self.inner.state).last_rumble
    }

    /// The last LED pattern received on interrupt OUT.
    pub fn last_led(&self) -> Option<u8> {
        lock(&self.inner.state).last_led
    }

    /// Number of rumble packets received since the device was imported.
    pub fn rumble_packets(&self) -> u32 {
        lock(&self.inner.state).rumble_packets
    }

    /// Number of LED packets received since the device was imported.
    pub fn led_packets(&self) -> u32 {
        lock(&self.inner.state).led_packets
    }
}

impl Inner {
    /// Wait until the next report is due, then produce it. The counter advances in the poll that
    /// returns, so dropping the future before that (URB unlinked) skips nothing.
    async fn next_report(&self) -> [u8; REPORT_LEN] {
        loop {
            let deadline = {
                let mut st = lock(&self.state);
                let now = Instant::now();
                match st.last_report {
                    Some(t) if now < t + self.interval => t + self.interval,
                    _ => {
                        st.last_report = Some(now);
                        let counter = st.counter;
                        st.counter = st.counter.wrapping_add(1);
                        return build_report(counter);
                    }
                }
            };
            tokio::time::sleep_until(deadline).await;
        }
    }

    fn output(&self, data: &[u8]) {
        let mut st = lock(&self.state);
        match parse_output(data) {
            Some(Output::Led(pattern)) => {
                st.last_led = Some(pattern);
                st.led_packets += 1;
                tracing::info!("xbox360 {}: OUT led pattern {pattern}", self.busid);
            }
            Some(Output::Rumble(r)) => {
                st.last_rumble = Some(r);
                st.rumble_packets += 1;
                tracing::info!(
                    "xbox360 {}: OUT rumble strong={} weak={}",
                    self.busid,
                    r.strong,
                    r.weak
                );
            }
            None => {
                let n = data.len().min(32);
                tracing::info!(
                    "xbox360 {}: OUT unrecognised packet {:02x?}",
                    self.busid,
                    &data[..n]
                );
            }
        }
    }

    fn vendor_request(&self, urb: &UrbRequest) -> UrbResult {
        let s = urb.setup;
        let value = u16::from_le_bytes([s[2], s[3]]);
        let wlength = u16::from_le_bytes([s[6], s[7]]) as usize;
        // what `xpad` sends when input starts: IN, vendor, interface; bRequest 1, wValue 0x0100
        if s[0] == 0xc1 && s[1] == 0x01 && value == 0x0100 && self.common.is_configured() {
            let mut data = vec![0u8; 20];
            data.truncate(wlength.min(urb.length as usize));
            return UrbResult::input(data);
        }
        UrbResult::status(status::STALL)
    }

    /// Everything that does not wait. `submit` runs this before returning its future, so LED and
    /// rumble packets and control requests take effect in submission order.
    fn immediate(&self, urb: &UrbRequest) -> Option<UrbResult> {
        if urb.endpoint == 0 {
            if urb.setup[0] & 0x60 == 0x40 {
                return Some(self.vendor_request(urb));
            }
            return Some(self.common.control(urb));
        }
        match (urb.endpoint, urb.direction, urb.transfer_type) {
            (1, Direction::In, TransferType::Interrupt) => self
                .common
                .is_halted(EP_INT_IN)
                .then(|| UrbResult::status(status::STALL)),
            (1, Direction::Out, TransferType::Interrupt) => {
                if self.common.is_halted(EP_INT_OUT) {
                    return Some(UrbResult::status(status::STALL));
                }
                self.output(&urb.data);
                Some(UrbResult::output(urb.data.len() as u32))
            }
            _ => Some(UrbResult::status(status::STALL)),
        }
    }

    /// The interrupt IN that waits for the next report (only reached when `immediate` returned
    /// `None`).
    async fn wait_in(&self, urb: UrbRequest, ticket: Ticket) -> UrbResult {
        ticket.turn().await;
        let mut report = self.next_report().await.to_vec();
        ticket.finish();
        if (urb.length as usize) < report.len() {
            report.truncate(urb.length as usize);
            return UrbResult {
                status: status::OVERFLOW,
                data: report,
                ..Default::default()
            };
        }
        UrbResult::input(report)
    }

    fn reset_state(&self) {
        let mut st = lock(&self.state);
        st.counter = 0;
        st.last_report = None;
        st.last_rumble = None;
        st.last_led = None;
        st.rumble_packets = 0;
        st.led_packets = 0;
    }
}

impl UsbDevice for Xbox360Device {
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
        let ticket = self.inner.turns.ticket();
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
    use super::super::common::testutil::{setup, urb, walk_descriptors};
    use super::*;

    fn int_in(len: u32) -> UrbRequest {
        urb(
            1,
            Direction::In,
            TransferType::Interrupt,
            [0; 8],
            Vec::new(),
            len,
        )
    }

    fn int_out(data: &[u8]) -> UrbRequest {
        urb(
            1,
            Direction::Out,
            TransferType::Interrupt,
            [0; 8],
            data.to_vec(),
            data.len() as u32,
        )
    }

    #[test]
    fn descriptors_match_what_xpad_binds_to() {
        let dev = Xbox360Device::new("1-2");
        let info = dev.info();
        assert_eq!((info.vendor_id, info.product_id), (0x045e, 0x028e));
        assert_eq!(info.interfaces.len(), 1);
        let i = info.interfaces[0];
        assert_eq!((i.class, i.subclass, i.protocol), (0xff, 0x5d, 0x01));
        let d = walk_descriptors(&dev.active_config_descriptor());
        let kinds: Vec<u8> = d.iter().map(|(k, _)| *k).collect();
        assert_eq!(kinds, [2, 4, 0x21, 5, 5]);
        assert_eq!(d[1].1[4], 2, "bNumEndpoints");
        assert_eq!(&d[1].1[5..8], &[0xff, 0x5d, 0x01]);
        // interrupt IN 0x81 and interrupt OUT 0x01, 32-byte packets
        assert_eq!(
            (d[3].1[2], d[3].1[3], d[3].1[4], d[3].1[5]),
            (0x81, 3, 32, 0)
        );
        assert_eq!(
            (d[4].1[2], d[4].1[3], d[4].1[4], d[4].1[5]),
            (0x01, 3, 32, 0)
        );
    }

    #[test]
    fn pattern_toggles_a_every_100ms_and_sweeps_the_stick() {
        let a: Vec<bool> = (0..45).map(|c| pattern(c).a).collect();
        assert!(a[..10].iter().all(|&x| !x));
        assert!(a[10..20].iter().all(|&x| x));
        assert!(a[20..30].iter().all(|&x| !x));
        assert!(a[30..40].iter().all(|&x| x));
        assert!(a[40..45].iter().all(|&x| !x));
        assert_eq!(pattern(0).left_x, -32000);
        assert_eq!(pattern(100).left_x, 32000);
        assert_eq!(pattern(199).left_x, -32000 + 640);
        assert_eq!(pattern(200).left_x, -32000, "period 200");
        assert!((0..400).all(|c| pattern(c).left_y == 0));
        // the stick moves on every report (xpad's fuzz of 16 would drop smaller steps)
        assert!((0..399).all(|c| pattern(c).left_x != pattern(c + 1).left_x));
    }

    #[test]
    fn report_wire_format_round_trips() {
        let r = build_report(15);
        assert_eq!(r.len(), 20);
        assert_eq!(&r[..2], &[0x00, 0x14]);
        assert_eq!(r[3] & 0x10, 0x10, "A down at report 15");
        assert_eq!(r[2], 0);
        assert!(r[10..].iter().all(|&b| b == 0));
        assert_eq!(parse_report(&r), Some(pattern(15)));
        assert_eq!(parse_report(&r[..19]), None);
        let mut bad = r;
        bad[0] = 1;
        assert_eq!(parse_report(&bad), None);
    }

    #[test]
    fn parses_xpad_output_packets() {
        assert_eq!(parse_output(&[1, 3, 6]), Some(Output::Led(6)));
        assert_eq!(
            parse_output(&[0, 8, 0, 0xc0, 0x40, 0, 0, 0]),
            Some(Output::Rumble(Rumble {
                strong: 0xc0,
                weak: 0x40
            }))
        );
        assert_eq!(parse_output(&[0, 8, 0, 1]), None);
        assert_eq!(parse_output(&[]), None);
    }

    #[tokio::test(start_paused = true)]
    async fn reports_flow_only_while_urbs_are_pending_and_follow_the_pattern() {
        let dev = Xbox360Device::new("1-2");
        let started = Instant::now();
        for counter in 0..30u32 {
            let r = dev.submit(int_in(32)).await;
            assert_eq!(r.status, 0);
            assert_eq!(r.data, build_report(counter), "report {counter}");
        }
        // 30 reports at 10 ms: the first is immediate, then one per interval
        assert_eq!(started.elapsed(), Duration::from_millis(290));
        // idle time does not queue reports: the next URB gets the next counter immediately
        tokio::time::sleep(Duration::from_secs(5)).await;
        let before = Instant::now();
        let r = dev.submit(int_in(32)).await;
        assert_eq!(r.data, build_report(30));
        assert_eq!(before.elapsed(), Duration::ZERO);
        // an unlinked (dropped) URB skips nothing
        let dropped = tokio::time::timeout(Duration::from_millis(1), dev.submit(int_in(32))).await;
        assert!(dropped.is_err());
        let r = dev.submit(int_in(32)).await;
        assert_eq!(r.data, build_report(31));
        // too-small buffer overflows
        assert_eq!(dev.submit(int_in(8)).await.status, status::OVERFLOW);
    }

    #[tokio::test]
    async fn output_packets_are_decoded_and_counted() {
        let dev = Xbox360Device::new("1-2");
        assert_eq!(dev.last_rumble(), None);
        let r = dev.submit(int_out(&[1, 3, 10])).await;
        assert_eq!((r.status, r.actual_length), (0, 3));
        assert_eq!(dev.last_led(), Some(10));
        let r = dev.submit(int_out(&[0, 8, 0, 200, 100, 0, 0, 0])).await;
        assert_eq!((r.status, r.actual_length), (0, 8));
        assert_eq!(
            dev.last_rumble(),
            Some(Rumble {
                strong: 200,
                weak: 100
            })
        );
        assert_eq!((dev.led_packets(), dev.rumble_packets()), (1, 1));
        // junk is accepted (and logged) without changing state or panicking
        assert_eq!(dev.submit(int_out(&[9; 40])).await.status, 0);
        assert_eq!(
            dev.last_rumble(),
            Some(Rumble {
                strong: 200,
                weak: 100
            })
        );
        assert_eq!(dev.submit(int_out(&[])).await.status, 0);
        // halted OUT endpoint stalls
        dev.submit(urb(
            0,
            Direction::Out,
            TransferType::Control,
            setup(0x02, 0x03, 0, 0x01, 0),
            Vec::new(),
            0,
        ))
        .await;
        assert_eq!(dev.submit(int_out(&[1, 3, 1])).await.status, status::STALL);
        dev.clear_halt(0x01).await;
        assert_eq!(dev.submit(int_out(&[1, 3, 1])).await.status, 0);
    }

    #[tokio::test]
    async fn xpad_init_control_request_and_standard_requests() {
        let dev = Xbox360Device::new("1-2");
        let vendor = urb(
            0,
            Direction::In,
            TransferType::Control,
            setup(0xc1, 0x01, 0x0100, 0, 20),
            Vec::new(),
            20,
        );
        let r = dev.submit(vendor).await;
        assert_eq!((r.status, r.data), (0, vec![0u8; 20]));
        // another vendor request stalls
        let other = urb(
            0,
            Direction::In,
            TransferType::Control,
            setup(0xc1, 0x02, 0, 0, 20),
            Vec::new(),
            20,
        );
        assert_eq!(dev.submit(other).await.status, status::STALL);
        // string descriptors: the product string xpad logs
        let get_str = urb(
            0,
            Direction::In,
            TransferType::Control,
            setup(0x80, 0x06, 0x0302, 0x0409, 255),
            Vec::new(),
            255,
        );
        let r = dev.submit(get_str).await;
        let units: Vec<u16> = r.data[2..]
            .chunks(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        assert_eq!(String::from_utf16_lossy(&units), "Controller");
    }
}
