//! Backend-neutral USB device contract.
//!
//! Every way VirtualThere reaches a USB device (a simulated device, Linux usbfs through `nusb`,
//! an Android `UsbDeviceConnection` file descriptor) implements [`UsbDevice`]. The USB/IP session
//! engine in `vt-server` only talks to this trait.
//!
//! Contract rules (the engine relies on them):
//! - `submit` may be called many times concurrently on the same device and endpoint. A backend must
//!   never serialise unrelated endpoints behind each other: an IN URB on an interrupt endpoint may
//!   stay pending for minutes (game controllers, wireless dongles) while bulk OUT traffic flows.
//! - ORDERING: the engine calls `submit` in the order URBs arrive from the client and expects
//!   completions on one endpoint in that same order (USB guarantees this; the client's driver,
//!   e.g. a bulk byte stream, relies on it). So a backend must queue the transfer with the OS
//!   (or its internal per-endpoint queue) in the synchronous body of `submit`, before returning
//!   the future, never lazily when the future is first polled.
//! - Dropping the future returned by `submit` means the URB was unlinked by the client. The backend
//!   must cancel the transfer if it can and must not deliver its data to anyone else.
//! - Status values are negative Linux errno numbers, exactly as USB/IP puts them on the wire
//!   (see [`status`]). 0 is success.
//! - Standard requests that change device state (SET_CONFIGURATION, SET_INTERFACE,
//!   CLEAR_FEATURE(ENDPOINT_HALT), port reset) are intercepted by the engine, as the Linux
//!   `usbip-host` stub driver does in `stub_rx.c`, and arrive through the dedicated methods instead
//!   of `submit`. Every other control transfer, including GET_DESCRIPTOR, arrives through `submit`
//!   on endpoint 0.

use futures::future::BoxFuture;

/// Negative Linux errno values used as USB/IP URB status codes.
pub mod status {
    pub const OK: i32 = 0;
    /// Endpoint stalled (`-EPIPE`).
    pub const STALL: i32 = -32;
    /// Device gone (`-ENODEV`).
    pub const NO_DEVICE: i32 = -19;
    /// URB cancelled by unlink (`-ECONNRESET`).
    pub const UNLINKED: i32 = -104;
    /// Short packet with `URB_SHORT_NOT_OK` set (`-EREMOTEIO`).
    pub const SHORT: i32 = -121;
    /// Timeout (`-ETIMEDOUT`).
    pub const TIMEOUT: i32 = -110;
    /// Protocol error / babble (`-EPROTO`).
    pub const PROTOCOL: i32 = -71;
    /// Overflow (`-EOVERFLOW`).
    pub const OVERFLOW: i32 = -75;
    /// Invalid argument (`-EINVAL`).
    pub const INVALID: i32 = -22;
    /// Operation not supported, e.g. isochronous on a backend without it (`-EOPNOTSUPP`).
    pub const NOT_SUPPORTED: i32 = -95;
    /// Generic I/O error (`-EIO`).
    pub const IO: i32 = -5;
}

/// Linux `enum usb_device_speed`, as carried in the USB/IP device record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum Speed {
    Unknown = 0,
    Low = 1,
    Full = 2,
    High = 3,
    Wireless = 4,
    Super = 5,
    SuperPlus = 6,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Direction {
    Out,
    In,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TransferType {
    Control,
    Isochronous,
    Bulk,
    Interrupt,
}

/// Class triple of one interface (first alternate setting), as listed in OP_REP_DEVLIST.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct InterfaceInfo {
    pub class: u8,
    pub subclass: u8,
    pub protocol: u8,
}

/// Everything the USB/IP management phase needs to describe a device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInfo {
    /// Export identifier, at most 31 bytes of ASCII, e.g. `"1-2"`. Unique per server.
    pub busid: String,
    /// Informational path, at most 255 bytes, e.g. `"/dev/bus/usb/001/002"` or `"sim/cdc-echo"`.
    pub path: String,
    pub busnum: u32,
    pub devnum: u32,
    pub speed: Speed,
    pub vendor_id: u16,
    pub product_id: u16,
    pub bcd_device: u16,
    pub device_class: u8,
    pub device_subclass: u8,
    pub device_protocol: u8,
    /// Currently active configuration value (0 if unconfigured).
    pub configuration_value: u8,
    pub num_configurations: u8,
    /// Interfaces of the active configuration.
    pub interfaces: Vec<InterfaceInfo>,
    /// Human-friendly label for UIs and logs, e.g. `"Xbox Wireless Adapter for Windows"`.
    pub label: String,
}

/// One USB/IP CMD_SUBMIT, decoded and validated by the engine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UrbRequest {
    /// USB/IP sequence number, for logging only. The engine owns matching.
    pub seqnum: u32,
    /// Endpoint number 0..=15, without the direction bit.
    pub endpoint: u8,
    pub direction: Direction,
    /// Transfer type of the endpoint as found in the active configuration's descriptors
    /// (`Control` for endpoint 0). Filled in by the engine.
    pub transfer_type: TransferType,
    /// Raw USB/IP `transfer_flags` (Linux URB_* bits). `URB_SHORT_NOT_OK = 0x1`,
    /// `URB_ZERO_PACKET = 0x40`.
    pub transfer_flags: u32,
    /// For IN: bytes requested. For OUT: equals `data.len()`.
    pub length: u32,
    /// Setup packet, meaningful only when `endpoint == 0`.
    pub setup: [u8; 8],
    /// OUT payload (empty for IN).
    pub data: Vec<u8>,
    pub interval: i32,
    pub start_frame: i32,
    /// Isochronous packet descriptors (empty for non-ISO).
    pub iso_packets: Vec<IsoPacket>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IsoPacket {
    pub offset: u32,
    pub length: u32,
    pub actual_length: u32,
    pub status: i32,
}

/// Completion of one URB.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UrbResult {
    /// 0 or a negative errno from [`status`].
    pub status: i32,
    /// IN payload (`data.len()` is the actual length). Empty for OUT.
    pub data: Vec<u8>,
    /// Bytes transferred for OUT URBs. Ignored for IN (taken from `data.len()`).
    pub actual_length: u32,
    pub start_frame: i32,
    pub iso_packets: Vec<IsoPacket>,
    pub error_count: i32,
}

impl UrbResult {
    pub fn status(status: i32) -> Self {
        Self {
            status,
            ..Default::default()
        }
    }
    pub fn input(data: Vec<u8>) -> Self {
        Self {
            data,
            ..Default::default()
        }
    }
    pub fn output(actual_length: u32) -> Self {
        Self {
            actual_length,
            ..Default::default()
        }
    }
}

/// A USB device that can be exported over USB/IP.
pub trait UsbDevice: Send + Sync + 'static {
    /// Current description. Called on every DEVLIST/IMPORT, so it must reflect configuration changes.
    fn info(&self) -> DeviceInfo;

    /// Raw configuration descriptor (with all interface/endpoint descriptors) of the active
    /// configuration. The engine parses it to learn endpoint transfer types.
    fn active_config_descriptor(&self) -> Vec<u8>;

    /// Called once when a client imports the device. Backends claim interfaces / detach kernel
    /// drivers here. Return a negative errno to refuse.
    fn open(&self) -> BoxFuture<'_, Result<(), i32>>;

    /// Called when the importing client disconnects. Backends cancel every pending transfer and
    /// release interfaces so the device can be imported again.
    fn close(&self) -> BoxFuture<'_, ()>;

    /// Execute one URB. See the module docs for concurrency and cancellation rules.
    fn submit(&self, urb: UrbRequest) -> BoxFuture<'static, UrbResult>;

    /// SET_CONFIGURATION intercepted by the engine. Returns a status.
    fn set_configuration(&self, value: u8) -> BoxFuture<'_, i32>;

    /// SET_INTERFACE intercepted by the engine. Returns a status.
    fn set_interface(&self, interface: u8, alt_setting: u8) -> BoxFuture<'_, i32>;

    /// CLEAR_FEATURE(ENDPOINT_HALT) intercepted by the engine. `endpoint_address` includes the
    /// direction bit (0x81 = EP1 IN). Returns a status.
    fn clear_halt(&self, endpoint_address: u8) -> BoxFuture<'_, i32>;

    /// Port reset (SET_FEATURE(PORT_RESET) sent to the virtual hub). Returns a status.
    fn reset(&self) -> BoxFuture<'_, i32>;
}
