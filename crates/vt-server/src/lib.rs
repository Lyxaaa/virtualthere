//! VirtualThere server engine.
//!
//! PUBLIC API CONTRACT: the items in this file are used by `vt-android` (JNI) and by the server
//! binary. Keep their names and signatures; fill in the bodies and add modules freely.

use std::net::SocketAddr;
use std::sync::Arc;

use vt_usb::{DeviceInfo, UsbDevice};

/// Server settings.
#[derive(Debug, Clone)]
pub struct ServerConfig {
    /// Plain USB/IP listener, compatible with stock clients (Linux `usbip`, usbip-win2).
    /// Default `0.0.0.0:3240`.
    pub listen: SocketAddr,
    /// Only accept connections from these source networks when non-empty, e.g. `192.168.1.0/24`.
    /// Parsed CIDR strings; an empty list allows everyone (LAN use).
    pub allow: Vec<String>,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self { listen: SocketAddr::from(([0, 0, 0, 0], 3240)), allow: Vec::new() }
    }
}

/// What a UI needs to show about one exported device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportStatus {
    pub info: DeviceInfo,
    /// Remote address of the client that imported the device, if any.
    pub attached_to: Option<SocketAddr>,
}

/// Events for UIs (Android notification, CLI logs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerEvent {
    Listening(SocketAddr),
    DeviceAdded(DeviceInfo),
    DeviceRemoved { busid: String },
    Attached { busid: String, client: SocketAddr },
    Detached { busid: String, client: SocketAddr },
}

#[derive(Debug, thiserror::Error)]
pub enum RegistryError {
    #[error("busid {0} is already exported")]
    DuplicateBusid(String),
    #[error("busid {0} is invalid (must be 1..=31 ASCII bytes)")]
    InvalidBusid(String),
}

/// Shared, cloneable handle to the set of exported devices.
#[derive(Clone)]
pub struct Registry {
    _private: (),
}

impl Registry {
    /// Export a device. If a client is attached to a removed device, its session ends.
    pub fn add(&self, device: Arc<dyn UsbDevice>) -> Result<(), RegistryError> {
        let _ = device;
        todo!()
    }

    /// Stop exporting a device (unplugged). Ends any session using it.
    pub fn remove(&self, busid: &str) -> bool {
        let _ = busid;
        todo!()
    }

    pub fn list(&self) -> Vec<ExportStatus> {
        todo!()
    }

    pub fn subscribe(&self) -> tokio::sync::broadcast::Receiver<ServerEvent> {
        todo!()
    }
}

pub struct Server {
    _private: (),
}

impl Server {
    pub fn new(config: ServerConfig) -> Self {
        let _ = config;
        todo!()
    }

    pub fn registry(&self) -> Registry {
        todo!()
    }

    /// Bind and serve until the returned future is dropped or an unrecoverable error occurs.
    pub async fn run(self) -> anyhow::Result<()> {
        todo!()
    }
}
