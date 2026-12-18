//! Vendor-specific bulk loopback device.
//!
//! Endpoints: bulk OUT 0x01 and bulk IN 0x81 (512-byte packets). Bytes written to OUT are queued;
//! IN URBs stay pending until data is available and then return up to the requested length.

use std::sync::Arc;

use futures::future::BoxFuture;
use vt_usb::{DeviceInfo, Direction, TransferType, UrbRequest, UrbResult, UsbDevice, status};

use super::common::{ByteQueue, EpSpec, SimCommon, Spec, Ticket};

/// Bulk OUT endpoint address.
pub const EP_OUT: u8 = 0x01;
/// Bulk IN endpoint address.
pub const EP_IN: u8 = 0x81;
/// Serial number string; the `virtualthere probe` command uses it to pick the echo test.
pub const SERIAL: &str = "VT-SIM-ECHO-0001";
pub const VENDOR_ID: u16 = 0x1209;
pub const PRODUCT_ID: u16 = 0x0001;

struct Inner {
    common: SimCommon,
    queue: ByteQueue,
}

/// See the module docs.
#[derive(Clone)]
pub struct EchoDevice {
    inner: Arc<Inner>,
}

impl EchoDevice {
    /// `busid` like `"1-1"`; the device number is taken from its last component when numeric.
    pub fn new(busid: &str) -> Self {
        let devnum = busid
            .rsplit('-')
            .next()
            .and_then(|n| n.parse().ok())
            .unwrap_or(1);
        let common = SimCommon::new(Spec {
            busid: busid.to_owned(),
            path: "sim/echo".into(),
            label: "VirtualThere simulated echo device".into(),
            busnum: 1,
            devnum,
            vendor_id: VENDOR_ID,
            product_id: PRODUCT_ID,
            bcd_device: 0x0100,
            device_class: [0xff, 0x00, 0x00],
            interface_class: [0xff, 0x00, 0x00],
            strings: [
                "VirtualThere".into(),
                "Simulated bulk echo device".into(),
                SERIAL.into(),
            ],
            endpoints: vec![
                EpSpec {
                    address: EP_OUT,
                    attributes: 2,
                    max_packet: 512,
                    interval: 0,
                },
                EpSpec {
                    address: EP_IN,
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
                queue: ByteQueue::new(),
            }),
        }
    }
}

impl Inner {
    /// Everything that does not wait. `submit` runs this before returning its future, so effects
    /// (queued OUT data, control requests) happen in the order URBs were submitted.
    fn immediate(&self, urb: &UrbRequest) -> Option<UrbResult> {
        if urb.endpoint == 0 {
            return Some(self.common.control(urb));
        }
        match (urb.endpoint, urb.direction, urb.transfer_type) {
            (1, Direction::Out, TransferType::Bulk) => {
                if self.common.is_halted(EP_OUT) {
                    return Some(UrbResult::status(status::STALL));
                }
                self.queue.push(&urb.data);
                Some(UrbResult::output(urb.data.len() as u32))
            }
            (1, Direction::In, TransferType::Bulk) => {
                if self.common.is_halted(EP_IN) {
                    return Some(UrbResult::status(status::STALL));
                }
                (urb.length == 0).then(|| UrbResult::input(Vec::new()))
            }
            _ => Some(UrbResult::status(status::STALL)),
        }
    }

    /// The bulk IN that waits for data (only reached when `immediate` returned `None`).
    async fn wait_in(&self, urb: UrbRequest, ticket: Ticket) -> UrbResult {
        UrbResult::input(self.queue.pop(ticket, urb.length as usize).await)
    }
}

impl UsbDevice for EchoDevice {
    fn info(&self) -> DeviceInfo {
        self.inner.common.info()
    }

    fn active_config_descriptor(&self) -> Vec<u8> {
        self.inner.common.active_config_descriptor()
    }

    fn open(&self) -> BoxFuture<'_, Result<(), i32>> {
        Box::pin(async move { self.inner.common.open() })
    }

    fn close(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            self.inner.queue.clear();
            self.inner.common.close();
        })
    }

    fn submit(&self, urb: UrbRequest) -> BoxFuture<'static, UrbResult> {
        if let Some(r) = self.inner.immediate(&urb) {
            return Box::pin(std::future::ready(r));
        }
        // take the place in the reader line now, in submission order
        let ticket = self.inner.queue.reserve();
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
            self.inner.queue.clear();
            self.inner.common.reset()
        })
    }
}
