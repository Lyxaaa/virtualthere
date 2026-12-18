//! Shared state behind [`crate::Registry`]: exported devices, who has them imported, events.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;
use vt_usb::UsbDevice;

use crate::ServerEvent;

pub(crate) struct ActiveSession {
    pub id: u64,
    pub client: SocketAddr,
    pub cancel: CancellationToken,
}

pub(crate) struct Entry {
    pub device: Arc<dyn UsbDevice>,
    pub session: Option<ActiveSession>,
}

pub(crate) struct Inner {
    pub devices: Mutex<BTreeMap<String, Entry>>,
    pub events: broadcast::Sender<ServerEvent>,
    /// Parent of every session token; cancelled when the server is dropped.
    pub shutdown: CancellationToken,
    next_session: AtomicU64,
}

/// Why an import could not claim a device.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ClaimError {
    NoDevice,
    Busy,
}

/// Exclusive hold on one exported device for the lifetime of a session.
pub(crate) struct Claim {
    pub id: u64,
    pub device: Arc<dyn UsbDevice>,
    pub cancel: CancellationToken,
}

pub(crate) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Inner {
    pub fn new() -> Self {
        let (events, _) = broadcast::channel(256);
        Self {
            devices: Mutex::new(BTreeMap::new()),
            events,
            shutdown: CancellationToken::new(),
            next_session: AtomicU64::new(1),
        }
    }

    pub fn emit(&self, event: ServerEvent) {
        // No subscribers is fine.
        let _ = self.events.send(event);
    }

    /// Atomically mark `busid` as imported by `client`.
    pub fn claim(&self, busid: &str, client: SocketAddr) -> Result<Claim, ClaimError> {
        let mut devices = lock(&self.devices);
        let entry = devices.get_mut(busid).ok_or(ClaimError::NoDevice)?;
        if entry.session.is_some() {
            return Err(ClaimError::Busy);
        }
        let id = self.next_session.fetch_add(1, Ordering::Relaxed);
        let cancel = self.shutdown.child_token();
        entry.session = Some(ActiveSession {
            id,
            client,
            cancel: cancel.clone(),
        });
        Ok(Claim {
            id,
            device: entry.device.clone(),
            cancel,
        })
    }

    /// Give the device back, but only if session `id` still holds it.
    pub fn release(&self, busid: &str, id: u64) {
        let mut devices = lock(&self.devices);
        if let Some(entry) = devices.get_mut(busid)
            && entry.session.as_ref().is_some_and(|s| s.id == id)
        {
            entry.session = None;
        }
    }
}
