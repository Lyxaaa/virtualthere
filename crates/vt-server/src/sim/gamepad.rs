//! Xbox Wireless Adapter for Windows lookalike (VID 0x045E, PID 0x02FE, high speed, vendor class).
//!
//! The real adapter exposes bulk endpoints only (docs/research-xbox-android.md); this simulation
//! adds the interrupt pair so a gamepad-style report stream can be tested end to end:
//!
//! | Endpoint | Type | Purpose |
//! |---|---|---|
//! | `0x81` | interrupt IN, 64 B, bInterval 1 | input reports, one every `interval` (default 4 ms) |
//! | `0x01` | interrupt OUT, 64 B, bInterval 1 | "rumble" packets, echoed into the next IN report |
//! | `0x84` | bulk IN, 512 B | bulk loopback, like the dongle's data pipes |
//! | `0x04` | bulk OUT, 512 B | bulk loopback |
//!
//! ## Report layout (48 bytes, little-endian)
//! | Offset | Size | Field |
//! |---:|---:|---|
//! | 0 | 1 | report type, always `0x01` |
//! | 1 | 1 | flags, bit 0 = rumble echo present |
//! | 2 | 4 | counter, +1 per delivered report, starting at 0 |
//! | 6 | 8 | microseconds since the device was created |
//! | 14 | 1 | echoed rumble length (0..=32) |
//! | 15 | 1 | reserved, 0 |
//! | 16 | 32 | echoed rumble bytes, zero padded |

use std::sync::Arc;
use std::time::Duration;

use futures::future::BoxFuture;
use tokio::time::Instant;
use vt_usb::{DeviceInfo, Direction, TransferType, UrbRequest, UrbResult, UsbDevice, status};

use super::common::{ByteQueue, EpSpec, SimCommon, Spec, Ticket, Turnstile, lock};

pub const VENDOR_ID: u16 = 0x045e;
pub const PRODUCT_ID: u16 = 0x02fe;
/// Serial number string; the `virtualthere probe` command uses it to pick the gamepad test.
pub const SERIAL: &str = "VT-SIM-GAMEPAD-0001";
pub const EP_INT_IN: u8 = 0x81;
pub const EP_INT_OUT: u8 = 0x01;
pub const EP_BULK_IN: u8 = 0x84;
pub const EP_BULK_OUT: u8 = 0x04;
pub const REPORT_LEN: usize = 48;
pub const RUMBLE_CAPACITY: usize = 32;
const REPORT_TYPE: u8 = 0x01;
const FLAG_RUMBLE: u8 = 0x01;
/// Default time between two delivered reports.
pub const DEFAULT_INTERVAL: Duration = Duration::from_millis(4);

/// A decoded input report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub counter: u32,
    pub timestamp_us: u64,
    /// The rumble packet echoed in this report, if any.
    pub rumble: Option<Vec<u8>>,
}

/// Decode a report as produced by [`GamepadDevice`]; `None` if it is not one.
pub fn parse_report(b: &[u8]) -> Option<Report> {
    if b.len() < REPORT_LEN || b[0] != REPORT_TYPE {
        return None;
    }
    let len = b[14] as usize;
    if len > RUMBLE_CAPACITY {
        return None;
    }
    Some(Report {
        counter: u32::from_le_bytes([b[2], b[3], b[4], b[5]]),
        timestamp_us: u64::from_le_bytes(b[6..14].try_into().ok()?),
        rumble: (b[1] & FLAG_RUMBLE != 0).then(|| b[16..16 + len].to_vec()),
    })
}

fn build_report(counter: u32, timestamp_us: u64, rumble: Option<&[u8]>) -> Vec<u8> {
    let mut r = vec![0u8; REPORT_LEN];
    r[0] = REPORT_TYPE;
    r[2..6].copy_from_slice(&counter.to_le_bytes());
    r[6..14].copy_from_slice(&timestamp_us.to_le_bytes());
    if let Some(rumble) = rumble {
        r[1] |= FLAG_RUMBLE;
        r[14] = rumble.len() as u8;
        r[16..16 + rumble.len()].copy_from_slice(rumble);
    }
    r
}

struct State {
    counter: u32,
    last_report: Option<Instant>,
    rumble: Option<Vec<u8>>,
}

struct Inner {
    common: SimCommon,
    bulk: ByteQueue,
    report_turns: Turnstile,
    state: std::sync::Mutex<State>,
    start: Instant,
    interval: Duration,
}

/// See the module docs.
#[derive(Clone)]
pub struct GamepadDevice {
    inner: Arc<Inner>,
}

impl GamepadDevice {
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
            path: "sim/gamepad".into(),
            label: "Xbox Wireless Adapter for Windows (simulated)".into(),
            busnum: 1,
            devnum,
            vendor_id: VENDOR_ID,
            product_id: PRODUCT_ID,
            bcd_device: 0x0100,
            device_class: [0xff, 0xff, 0xff],
            interface_class: [0xff, 0xff, 0xff],
            strings: [
                "Microsoft".into(),
                "Xbox Wireless Adapter for Windows".into(),
                SERIAL.into(),
            ],
            endpoints: vec![
                EpSpec {
                    address: EP_INT_IN,
                    attributes: 3,
                    max_packet: 64,
                    interval: 1,
                },
                EpSpec {
                    address: EP_INT_OUT,
                    attributes: 3,
                    max_packet: 64,
                    interval: 1,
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
            custom: None,
        });
        Self {
            inner: Arc::new(Inner {
                common,
                bulk: ByteQueue::new(),
                report_turns: Turnstile::new(),
                state: std::sync::Mutex::new(State {
                    counter: 0,
                    last_report: None,
                    rumble: None,
                }),
                start: Instant::now(),
                interval,
            }),
        }
    }
}

impl Inner {
    /// Wait until the next report is due, then produce it. The report (counter, rumble echo) is
    /// consumed in the poll that returns, so dropping the future before that loses nothing.
    async fn next_report(&self) -> Vec<u8> {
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
                        let rumble = st.rumble.take();
                        let ts = now.duration_since(self.start).as_micros() as u64;
                        return build_report(counter, ts, rumble.as_deref());
                    }
                }
            };
            tokio::time::sleep_until(deadline).await;
        }
    }

    /// Everything that does not wait. `submit` runs this before returning its future, so effects
    /// (queued OUT data, rumble packets, control requests) happen in submission order.
    fn immediate(&self, urb: &UrbRequest) -> Option<UrbResult> {
        if urb.endpoint == 0 {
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
                let n = urb.data.len().min(RUMBLE_CAPACITY);
                lock(&self.state).rumble = Some(urb.data[..n].to_vec());
                Some(UrbResult::output(urb.data.len() as u32))
            }
            (4, Direction::Out, TransferType::Bulk) => {
                self.bulk.push(&urb.data);
                Some(UrbResult::output(urb.data.len() as u32))
            }
            (4, Direction::In, TransferType::Bulk) => {
                (urb.length == 0).then(|| UrbResult::input(Vec::new()))
            }
            _ => Some(UrbResult::status(status::STALL)),
        }
    }

    /// The IN transfers that wait (only reached when `immediate` returned `None`).
    async fn wait_in(&self, urb: UrbRequest, ticket: Ticket) -> UrbResult {
        if urb.endpoint == 1 {
            ticket.turn().await;
            let mut report = self.next_report().await;
            ticket.finish();
            if (urb.length as usize) < report.len() {
                report.truncate(urb.length as usize);
                return UrbResult {
                    status: status::OVERFLOW,
                    data: report,
                    ..Default::default()
                };
            }
            return UrbResult::input(report);
        }
        UrbResult::input(self.bulk.pop(ticket, urb.length as usize).await)
    }

    fn reset_state(&self) {
        self.bulk.clear();
        let mut st = lock(&self.state);
        st.rumble = None;
    }
}

impl UsbDevice for GamepadDevice {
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
        let ticket = if urb.endpoint == 1 {
            self.inner.report_turns.ticket()
        } else {
            self.inner.bulk.reserve()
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
    use super::*;

    #[test]
    fn report_round_trip() {
        let r = build_report(7, 1234, Some(&[1, 2, 3]));
        assert_eq!(r.len(), REPORT_LEN);
        assert_eq!(
            parse_report(&r),
            Some(Report {
                counter: 7,
                timestamp_us: 1234,
                rumble: Some(vec![1, 2, 3])
            })
        );
        let r = build_report(8, 99, None);
        assert_eq!(parse_report(&r).unwrap().rumble, None);
        assert_eq!(parse_report(&r[..10]), None);
        let mut bad = build_report(0, 0, None);
        bad[14] = 33;
        assert_eq!(parse_report(&bad), None);
    }
}
