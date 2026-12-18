//! The small internal seam between the URB lifecycle logic and the kernel.
//!
//! [`UsbIo`] is implemented by [`crate::sys::FdIo`] (real usbfs ioctls) and by a fake in the unit
//! tests. Every method returns a *positive* errno on failure; mapping to the negative USB/IP
//! status values happens in the device layer.

use futures::future::BoxFuture;

use crate::sys::UsbdevfsUrb;

/// Positive Linux errno.
pub type Errno = i32;

/// Pointer to a heap-pinned `usbdevfs_urb` that the kernel knows about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct UrbPtr(pub *mut UsbdevfsUrb);

// SAFETY: the pointer is only an identity token plus an address handed to the kernel; the memory
// behind it is owned and freed by the device layer, never concurrently accessed from Rust.
unsafe impl Send for UrbPtr {}
unsafe impl Sync for UrbPtr {}

pub trait UsbIo: Send + Sync + 'static {
    /// Device descriptor followed by all configuration descriptors (`read()` on the fd).
    fn read_descriptors(&self) -> Result<Vec<u8>, Errno>;
    /// `USBDEVFS_GET_SPEED`: 0 unknown, 1 low, 2 full, 3 high, 4 wireless, 5 super, 6 super+.
    fn get_speed(&self) -> Result<u32, Errno>;
    /// `USBDEVFS_GET_CAPABILITIES` bit mask.
    fn capabilities(&self) -> Result<u32, Errno>;
    /// Synchronous `USBDEVFS_CONTROL`. `data` holds the OUT payload or receives the IN payload.
    /// Returns the number of bytes transferred. Blocks up to `timeout_ms`.
    fn control(&self, setup: [u8; 8], data: &mut [u8], timeout_ms: u32) -> Result<usize, Errno>;
    /// `USBDEVFS_CLAIMINTERFACE`.
    fn claim_interface(&self, iface: u8) -> Result<(), Errno>;
    /// `USBDEVFS_DISCONNECT_CLAIM` with no driver filter: detach whatever is bound, then claim.
    fn disconnect_claim(&self, iface: u8) -> Result<(), Errno>;
    /// `USBDEVFS_IOCTL` + `USBDEVFS_DISCONNECT`.
    fn kernel_disconnect(&self, iface: u8) -> Result<(), Errno>;
    /// `USBDEVFS_IOCTL` + `USBDEVFS_CONNECT`: let the kernel rebind its driver.
    fn kernel_connect(&self, iface: u8) -> Result<(), Errno>;
    fn release_interface(&self, iface: u8) -> Result<(), Errno>;
    fn set_configuration(&self, value: u8) -> Result<(), Errno>;
    fn set_interface(&self, iface: u8, alt: u8) -> Result<(), Errno>;
    /// `USBDEVFS_CLEAR_HALT` with the full endpoint address.
    fn clear_halt(&self, endpoint: u8) -> Result<(), Errno>;
    fn reset(&self) -> Result<(), Errno>;

    /// `USBDEVFS_SUBMITURB`.
    ///
    /// # Safety
    /// `urb` and the buffer it points to must stay valid and unmoved until the URB has been
    /// returned by [`UsbIo::reap_urb`] or the underlying fd has been closed.
    unsafe fn submit_urb(&self, urb: UrbPtr) -> Result<(), Errno>;

    /// `USBDEVFS_DISCARDURB`. `EINVAL` means the kernel no longer has it pending (already
    /// completed, waiting to be reaped).
    ///
    /// # Safety
    /// `urb` must be a pointer previously passed to `submit_urb` whose memory is still allocated,
    /// so a recycled address can never discard somebody else's URB.
    unsafe fn discard_urb(&self, urb: UrbPtr) -> Result<(), Errno>;

    /// Wait until a completed URB can be reaped (`POLLOUT` on usbfs), reap it with
    /// `USBDEVFS_REAPURBNDELAY` and return its pointer. `ENODEV` once the device is gone and
    /// nothing is left to reap.
    fn reap_urb(&self) -> BoxFuture<'_, Result<UrbPtr, Errno>>;
}
