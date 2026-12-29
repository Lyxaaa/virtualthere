//! VirtualThere server engine.
//!
//! PUBLIC API CONTRACT: the items in this file are used by `vt-android` (JNI) and by the server
//! binary. Keep their names and signatures; fill in the bodies and add modules freely.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

mod allow;
mod endpoints;
mod registry;
mod session;
pub mod sim;

pub use allow::{AllowList, Cidr};
pub use endpoints::EndpointMap;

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
        Self {
            listen: SocketAddr::from(([0, 0, 0, 0], 3240)),
            allow: Vec::new(),
        }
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
    inner: Arc<registry::Inner>,
}

impl Default for Registry {
    fn default() -> Self {
        Self::new()
    }
}

impl Registry {
    /// A registry with no devices. [`Server::new`] creates one; this is for embedding and tests.
    pub fn new() -> Self {
        Self {
            inner: Arc::new(registry::Inner::new()),
        }
    }

    /// Export a device. If a client is attached to a removed device, its session ends.
    pub fn add(&self, device: Arc<dyn UsbDevice>) -> Result<(), RegistryError> {
        let info = device.info();
        let busid = info.busid.clone();
        if busid.is_empty() || busid.len() > 31 || !busid.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(RegistryError::InvalidBusid(busid));
        }
        {
            let mut devices = registry::lock(&self.inner.devices);
            if devices.contains_key(&busid) {
                return Err(RegistryError::DuplicateBusid(busid));
            }
            devices.insert(
                busid,
                registry::Entry {
                    device,
                    session: None,
                },
            );
        }
        self.inner.emit(ServerEvent::DeviceAdded(info));
        Ok(())
    }

    /// Stop exporting a device (unplugged). Ends any session using it.
    pub fn remove(&self, busid: &str) -> bool {
        let entry = registry::lock(&self.inner.devices).remove(busid);
        match entry {
            Some(entry) => {
                if let Some(session) = entry.session {
                    session.cancel.cancel();
                }
                self.inner.emit(ServerEvent::DeviceRemoved {
                    busid: busid.to_owned(),
                });
                true
            }
            None => false,
        }
    }

    pub fn list(&self) -> Vec<ExportStatus> {
        let devices = registry::lock(&self.inner.devices);
        devices
            .values()
            .map(|e| ExportStatus {
                info: e.device.info(),
                attached_to: e.session.as_ref().map(|s| s.client),
            })
            .collect()
    }

    pub fn subscribe(&self) -> tokio::sync::broadcast::Receiver<ServerEvent> {
        self.inner.events.subscribe()
    }

    pub(crate) fn inner(&self) -> &Arc<registry::Inner> {
        &self.inner
    }
}

pub struct Server {
    config: ServerConfig,
    registry: Registry,
}

impl Server {
    pub fn new(config: ServerConfig) -> Self {
        Self {
            config,
            registry: Registry::new(),
        }
    }

    pub fn registry(&self) -> Registry {
        self.registry.clone()
    }

    /// Bind the listener without serving yet, so callers can learn the bound address (useful with
    /// port 0). Fails on an invalid `allow` entry or when the address cannot be bound.
    pub async fn bind(self) -> anyhow::Result<BoundServer> {
        let allow = AllowList::parse(&self.config.allow)
            .map_err(|e| anyhow::anyhow!("invalid allow list: {e}"))?;
        let listener = tokio::net::TcpListener::bind(self.config.listen)
            .await
            .map_err(|e| anyhow::anyhow!("cannot listen on {}: {e}", self.config.listen))?;
        let local = listener.local_addr()?;
        self.registry.inner().emit(ServerEvent::Listening(local));
        Ok(BoundServer {
            listener,
            allow,
            registry: self.registry,
        })
    }

    /// Bind and serve until the returned future is dropped or an unrecoverable error occurs.
    pub async fn run(self) -> anyhow::Result<()> {
        self.bind().await?.serve().await
    }
}

/// A [`Server`] whose listener is bound.
pub struct BoundServer {
    listener: tokio::net::TcpListener,
    allow: AllowList,
    registry: Registry,
}

impl BoundServer {
    pub fn local_addr(&self) -> SocketAddr {
        // The socket is bound, so this cannot fail in practice.
        self.listener
            .local_addr()
            .unwrap_or(SocketAddr::from(([0, 0, 0, 0], 0)))
    }

    pub fn registry(&self) -> Registry {
        self.registry.clone()
    }

    /// Accept connections until the future is dropped. Dropping it ends every session (each
    /// device gets `close()`), and unlinks nothing else.
    pub async fn serve(self) -> anyhow::Result<()> {
        let _guard = self.registry.inner().shutdown.clone().drop_guard();
        loop {
            let (stream, peer) = match self.listener.accept().await {
                Ok(x) => x,
                Err(e) => {
                    // EMFILE, ECONNABORTED, ...: not fatal for the listener.
                    tracing::warn!("accept failed: {e}");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            };
            if !self.allow.permits(peer.ip()) {
                tracing::warn!(%peer, "connection refused by allow list");
                continue;
            }
            configure_client_socket(&stream, peer);
            let registry = self.registry.clone();
            tokio::spawn(async move { session::serve_connection(registry, stream, peer).await });
        }
    }
}

/// How long a client may stay silent on the TCP level before it is probed, how often it is probed,
/// and how many unanswered probes end the session: a vanished client is noticed within about 25 s.
const KEEPALIVE_IDLE: Duration = Duration::from_secs(10);
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(5);
#[cfg(unix)]
const KEEPALIVE_PROBES: u32 = 3;
/// Same limit while replies are waiting for an ACK; the kernel sends no keepalive probes then.
#[cfg(any(target_os = "linux", target_os = "android"))]
const SEND_TIMEOUT: Duration = Duration::from_secs(25);

/// Low latency, and detection of clients that vanish without closing the connection (crash, power
/// loss, cable pulled). Such a session would otherwise hold the device as "busy" for many minutes,
/// or for good when no reply is outstanding.
fn configure_client_socket(stream: &tokio::net::TcpStream, peer: SocketAddr) {
    if let Err(e) = stream.set_nodelay(true) {
        tracing::debug!(%peer, "set_nodelay failed: {e}");
    }
    let socket = socket2::SockRef::from(stream);
    let keepalive = socket2::TcpKeepalive::new()
        .with_time(KEEPALIVE_IDLE)
        .with_interval(KEEPALIVE_INTERVAL);
    #[cfg(unix)]
    let keepalive = keepalive.with_retries(KEEPALIVE_PROBES);
    if let Err(e) = socket.set_tcp_keepalive(&keepalive) {
        tracing::warn!(%peer, "cannot enable TCP keepalive: {e}");
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    if let Err(e) = socket.set_tcp_user_timeout(Some(SEND_TIMEOUT)) {
        tracing::warn!(%peer, "cannot set TCP_USER_TIMEOUT: {e}");
    }
}

/// Serve one already-accepted connection (management phase, then URB phase after an IMPORT).
/// [`Server`] calls this for every accepted TCP socket; embedders and tests can feed any stream.
pub async fn serve_connection<S>(registry: Registry, stream: S, peer: SocketAddr)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + Unpin + 'static,
{
    session::serve_connection(registry, stream, peer).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn accepted_sockets_detect_vanished_clients() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (_client, accepted) = tokio::join!(tokio::net::TcpStream::connect(addr), async {
            listener.accept().await.unwrap()
        });
        let (stream, peer) = accepted;
        let before = socket2::SockRef::from(&stream).keepalive().unwrap();
        assert!(!before, "keepalive is off unless we ask for it");

        configure_client_socket(&stream, peer);

        assert!(stream.nodelay().unwrap());
        let socket = socket2::SockRef::from(&stream);
        assert!(socket.keepalive().unwrap());
        #[cfg(target_os = "linux")]
        {
            assert_eq!(socket.tcp_keepalive_time().unwrap(), KEEPALIVE_IDLE);
            assert_eq!(socket.tcp_keepalive_interval().unwrap(), KEEPALIVE_INTERVAL);
            assert_eq!(socket.tcp_keepalive_retries().unwrap(), KEEPALIVE_PROBES);
            assert_eq!(socket.tcp_user_timeout().unwrap(), Some(SEND_TIMEOUT));
        }
    }
}
