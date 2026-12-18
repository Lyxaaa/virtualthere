//! Raw Linux usbfs structures, ioctl numbers and the real file-descriptor implementation of
//! [`UsbIo`].
//!
//! Everything `unsafe` that touches the kernel lives in this file. The rest of the crate talks to
//! the kernel only through the [`UsbIo`] trait so the URB lifecycle can be tested with a fake.

use std::ffi::c_void;
use std::io;
use std::mem::size_of;
use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd, RawFd};

use futures::future::BoxFuture;
use tokio::io::Interest;
use tokio::io::unix::AsyncFd;

use crate::io::{Errno, UrbPtr, UsbIo};

pub const URB_TYPE_ISO: u8 = 0;
pub const URB_TYPE_INTERRUPT: u8 = 1;
pub const URB_TYPE_CONTROL: u8 = 2;
pub const URB_TYPE_BULK: u8 = 3;

pub const URB_SHORT_NOT_OK: u32 = 0x01;
pub const URB_ZERO_PACKET: u32 = 0x40;

/// `struct usbdevfs_urb` without the trailing `iso_frame_desc[]` (isochronous is not supported).
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct UsbdevfsUrb {
    pub type_: u8,
    pub endpoint: u8,
    pub status: i32,
    pub flags: u32,
    pub buffer: *mut c_void,
    pub buffer_length: i32,
    pub actual_length: i32,
    pub start_frame: i32,
    /// Union of `number_of_packets` and `stream_id`.
    pub number_of_packets: u32,
    pub error_count: i32,
    pub signr: u32,
    pub usercontext: *mut c_void,
}

impl UsbdevfsUrb {
    pub fn zeroed() -> Self {
        Self {
            type_: 0,
            endpoint: 0,
            status: 0,
            flags: 0,
            buffer: std::ptr::null_mut(),
            buffer_length: 0,
            actual_length: 0,
            start_frame: 0,
            number_of_packets: 0,
            error_count: 0,
            signr: 0,
            usercontext: std::ptr::null_mut(),
        }
    }
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(size_of::<UsbdevfsUrb>() == 56);
#[cfg(target_pointer_width = "32")]
const _: () = assert!(size_of::<UsbdevfsUrb>() == 48);

/// `struct usbdevfs_ctrltransfer`.
#[repr(C)]
struct CtrlTransfer {
    b_request_type: u8,
    b_request: u8,
    w_value: u16,
    w_index: u16,
    w_length: u16,
    timeout: u32,
    data: *mut c_void,
}

/// `struct usbdevfs_setinterface`.
#[repr(C)]
struct SetInterface {
    interface: u32,
    altsetting: u32,
}

const MAX_DRIVER_NAME: usize = 255;

/// `struct usbdevfs_disconnect_claim`.
#[repr(C)]
struct DisconnectClaim {
    interface: u32,
    flags: u32,
    driver: [u8; MAX_DRIVER_NAME + 1],
}

/// `struct usbdevfs_ioctl`.
#[repr(C)]
struct UsbfsIoctl {
    ifno: i32,
    ioctl_code: i32,
    data: *mut c_void,
}

const DIR_NONE: u32 = 0;
const DIR_WRITE: u32 = 1;
const DIR_READ: u32 = 2;

const fn ioc(dir: u32, nr: u32, size: usize) -> u32 {
    (dir << 30) | ((size as u32) << 16) | ((b'U' as u32) << 8) | nr
}

// Names and directions follow include/uapi/linux/usbdevice_fs.h (the header's _IOR/_IOW naming is
// from the kernel's point of view, which is why SUBMITURB is "read").
pub const USBDEVFS_CONTROL: u32 = ioc(DIR_READ | DIR_WRITE, 0, size_of::<CtrlTransfer>());
pub const USBDEVFS_SETINTERFACE: u32 = ioc(DIR_READ, 4, size_of::<SetInterface>());
pub const USBDEVFS_SETCONFIGURATION: u32 = ioc(DIR_READ, 5, size_of::<u32>());
pub const USBDEVFS_SUBMITURB: u32 = ioc(DIR_READ, 10, size_of::<UsbdevfsUrb>());
pub const USBDEVFS_DISCARDURB: u32 = ioc(DIR_NONE, 11, 0);
pub const USBDEVFS_REAPURBNDELAY: u32 = ioc(DIR_WRITE, 13, size_of::<*mut c_void>());
pub const USBDEVFS_CLAIMINTERFACE: u32 = ioc(DIR_READ, 15, size_of::<u32>());
pub const USBDEVFS_RELEASEINTERFACE: u32 = ioc(DIR_READ, 16, size_of::<u32>());
pub const USBDEVFS_IOCTL: u32 = ioc(DIR_READ | DIR_WRITE, 18, size_of::<UsbfsIoctl>());
pub const USBDEVFS_RESET: u32 = ioc(DIR_NONE, 20, 0);
pub const USBDEVFS_CLEAR_HALT: u32 = ioc(DIR_READ, 21, size_of::<u32>());
pub const USBDEVFS_DISCONNECT: u32 = ioc(DIR_NONE, 22, 0);
pub const USBDEVFS_CONNECT: u32 = ioc(DIR_NONE, 23, 0);
pub const USBDEVFS_GET_CAPABILITIES: u32 = ioc(DIR_READ, 26, size_of::<u32>());
pub const USBDEVFS_DISCONNECT_CLAIM: u32 = ioc(DIR_READ, 27, size_of::<DisconnectClaim>());
pub const USBDEVFS_GET_SPEED: u32 = ioc(DIR_NONE, 31, 0);

fn last_errno() -> Errno {
    io::Error::last_os_error()
        .raw_os_error()
        .unwrap_or(libc::EIO)
}

/// Run an ioctl, retrying on `EINTR`. Returns the (non-negative) result or the errno.
///
/// # Safety
/// `arg` must be valid for whatever `request` does with it.
unsafe fn ioctl(fd: RawFd, request: u32, arg: *mut c_void) -> Result<i32, Errno> {
    loop {
        // SAFETY: forwarded from the caller. The request type differs per libc (c_ulong, c_int);
        // usbfs numbers fit in 32 bits and are passed through `as _`.
        let r = unsafe { libc::ioctl(fd, request as _, arg) };
        if r >= 0 {
            return Ok(r);
        }
        let e = last_errno();
        if e != libc::EINTR {
            return Err(e);
        }
    }
}

fn ioctl_uint(fd: RawFd, request: u32, mut value: u32) -> Result<(), Errno> {
    // SAFETY: the kernel reads one `unsigned int` from the pointer.
    unsafe { ioctl(fd, request, (&raw mut value).cast()) }.map(|_| ())
}

fn usbfs_ioctl(fd: RawFd, ifno: u8, code: u32) -> Result<(), Errno> {
    let mut arg = UsbfsIoctl {
        ifno: i32::from(ifno),
        ioctl_code: code as i32,
        data: std::ptr::null_mut(),
    };
    // SAFETY: `arg` is a valid usbdevfs_ioctl with a null data pointer (CONNECT/DISCONNECT take none).
    unsafe { ioctl(fd, USBDEVFS_IOCTL, (&raw mut arg).cast()) }.map(|_| ())
}

/// [`UsbIo`] on a real usbfs file descriptor.
pub struct FdIo {
    afd: AsyncFd<OwnedFd>,
}

impl FdIo {
    /// Wrap an owned usbfs fd. Must be called inside a tokio runtime (registers the fd with it).
    pub fn new(fd: OwnedFd) -> io::Result<Self> {
        if tokio::runtime::Handle::try_current().is_err() {
            return Err(io::Error::other(
                "FdIo must be created inside a tokio runtime",
            ));
        }
        // SAFETY: `fd` is an owned, open descriptor and stays open (and the same) for the whole
        // life of the AsyncFd, which owns it.
        let afd = unsafe { AsyncFd::register_with_interest(fd, Interest::WRITABLE) }
            .map_err(io::Error::from)?;
        Ok(Self { afd })
    }

    pub fn as_fd(&self) -> BorrowedFd<'_> {
        std::os::fd::AsFd::as_fd(self.afd.get_ref())
    }

    fn fd(&self) -> RawFd {
        self.afd.get_ref().as_raw_fd()
    }
}

impl UsbIo for FdIo {
    fn read_descriptors(&self) -> Result<Vec<u8>, Errno> {
        // usbfs read() serves device descriptor + all configuration descriptors from offset 0.
        const CAP: usize = 64 * 1024;
        let mut out = vec![0u8; 4096];
        let mut len = 0usize;
        loop {
            if len == out.len() {
                if out.len() >= CAP {
                    break;
                }
                out.resize(out.len() * 2, 0);
            }
            // SAFETY: the buffer slice is valid for `out.len() - len` bytes.
            let n = unsafe {
                libc::pread(
                    self.fd(),
                    out[len..].as_mut_ptr().cast(),
                    out.len() - len,
                    len as libc::off_t,
                )
            };
            if n < 0 {
                let e = last_errno();
                if e == libc::EINTR {
                    continue;
                }
                if e == libc::ESPIPE && len == 0 {
                    return self.read_descriptors_seq();
                }
                return Err(e);
            }
            if n == 0 {
                break;
            }
            len += n as usize;
        }
        out.truncate(len);
        Ok(out)
    }

    fn get_speed(&self) -> Result<u32, Errno> {
        // SAFETY: GET_SPEED takes no argument and returns the speed.
        unsafe { ioctl(self.fd(), USBDEVFS_GET_SPEED, std::ptr::null_mut()) }.map(|v| v as u32)
    }

    fn capabilities(&self) -> Result<u32, Errno> {
        let mut caps = 0u32;
        // SAFETY: the kernel writes one u32.
        unsafe { ioctl(self.fd(), USBDEVFS_GET_CAPABILITIES, (&raw mut caps).cast()) }?;
        Ok(caps)
    }

    fn control(&self, setup: [u8; 8], data: &mut [u8], timeout_ms: u32) -> Result<usize, Errno> {
        let w_length = u16::from_le_bytes([setup[6], setup[7]]);
        if usize::from(w_length) > data.len() {
            return Err(libc::EINVAL);
        }
        let mut ctrl = CtrlTransfer {
            b_request_type: setup[0],
            b_request: setup[1],
            w_value: u16::from_le_bytes([setup[2], setup[3]]),
            w_index: u16::from_le_bytes([setup[4], setup[5]]),
            w_length,
            timeout: timeout_ms,
            data: data.as_mut_ptr().cast(),
        };
        // SAFETY: `ctrl.data` points to at least `w_length` valid bytes.
        unsafe { ioctl(self.fd(), USBDEVFS_CONTROL, (&raw mut ctrl).cast()) }.map(|n| n as usize)
    }

    fn claim_interface(&self, iface: u8) -> Result<(), Errno> {
        ioctl_uint(self.fd(), USBDEVFS_CLAIMINTERFACE, u32::from(iface))
    }

    fn disconnect_claim(&self, iface: u8) -> Result<(), Errno> {
        let mut dc = DisconnectClaim {
            interface: u32::from(iface),
            flags: 0,
            driver: [0; MAX_DRIVER_NAME + 1],
        };
        // SAFETY: `dc` is a fully initialised usbdevfs_disconnect_claim.
        unsafe { ioctl(self.fd(), USBDEVFS_DISCONNECT_CLAIM, (&raw mut dc).cast()) }.map(|_| ())
    }

    fn kernel_disconnect(&self, iface: u8) -> Result<(), Errno> {
        usbfs_ioctl(self.fd(), iface, USBDEVFS_DISCONNECT)
    }

    fn kernel_connect(&self, iface: u8) -> Result<(), Errno> {
        usbfs_ioctl(self.fd(), iface, USBDEVFS_CONNECT)
    }

    fn release_interface(&self, iface: u8) -> Result<(), Errno> {
        ioctl_uint(self.fd(), USBDEVFS_RELEASEINTERFACE, u32::from(iface))
    }

    fn set_configuration(&self, value: u8) -> Result<(), Errno> {
        ioctl_uint(self.fd(), USBDEVFS_SETCONFIGURATION, u32::from(value))
    }

    fn set_interface(&self, iface: u8, alt: u8) -> Result<(), Errno> {
        let mut si = SetInterface {
            interface: u32::from(iface),
            altsetting: u32::from(alt),
        };
        // SAFETY: `si` is a valid usbdevfs_setinterface.
        unsafe { ioctl(self.fd(), USBDEVFS_SETINTERFACE, (&raw mut si).cast()) }.map(|_| ())
    }

    fn clear_halt(&self, endpoint: u8) -> Result<(), Errno> {
        ioctl_uint(self.fd(), USBDEVFS_CLEAR_HALT, u32::from(endpoint))
    }

    fn reset(&self) -> Result<(), Errno> {
        // SAFETY: RESET takes no argument.
        unsafe { ioctl(self.fd(), USBDEVFS_RESET, std::ptr::null_mut()) }.map(|_| ())
    }

    unsafe fn submit_urb(&self, urb: UrbPtr) -> Result<(), Errno> {
        // SAFETY: caller guarantees `urb` and its buffer stay valid until reaped or the fd closes.
        unsafe { ioctl(self.fd(), USBDEVFS_SUBMITURB, urb.0.cast()) }.map(|_| ())
    }

    unsafe fn discard_urb(&self, urb: UrbPtr) -> Result<(), Errno> {
        // SAFETY: the kernel only compares the pointer value, it never dereferences it.
        unsafe { ioctl(self.fd(), USBDEVFS_DISCARDURB, urb.0.cast()) }.map(|_| ())
    }

    fn reap_urb(&self) -> BoxFuture<'_, Result<UrbPtr, Errno>> {
        Box::pin(async move {
            self.afd
                .async_io(Interest::WRITABLE, |fd| {
                    let mut out: *mut c_void = std::ptr::null_mut();
                    // SAFETY: the kernel writes back the pointer of the reaped URB.
                    match unsafe {
                        ioctl(
                            fd.as_raw_fd(),
                            USBDEVFS_REAPURBNDELAY,
                            (&raw mut out).cast(),
                        )
                    } {
                        Ok(_) => Ok(UrbPtr(out.cast())),
                        Err(libc::EAGAIN) => Err(io::ErrorKind::WouldBlock.into()),
                        Err(e) => Err(io::Error::from_raw_os_error(e)),
                    }
                })
                .await
                .map_err(|e| e.raw_os_error().unwrap_or(libc::EIO))
        })
    }
}

impl FdIo {
    /// Fallback for fds that reject `pread` (`ESPIPE`): sequential read from the start.
    fn read_descriptors_seq(&self) -> Result<Vec<u8>, Errno> {
        // SAFETY: plain lseek on a valid fd.
        if unsafe { libc::lseek(self.fd(), 0, libc::SEEK_SET) } < 0 && last_errno() != libc::ESPIPE
        {
            return Err(last_errno());
        }
        let mut out = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            // SAFETY: `chunk` is valid for its length.
            let n = unsafe { libc::read(self.fd(), chunk.as_mut_ptr().cast(), chunk.len()) };
            if n < 0 {
                let e = last_errno();
                if e == libc::EINTR {
                    continue;
                }
                return Err(e);
            }
            if n == 0 || out.len() > 64 * 1024 {
                break;
            }
            out.extend_from_slice(&chunk[..n as usize]);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(all(target_arch = "x86_64", target_os = "linux"))]
    fn ioctl_numbers_match_the_kernel_headers_on_x86_64() {
        // Values from <linux/usbdevice_fs.h> as compiled on x86_64 (also what libusb uses).
        assert_eq!(USBDEVFS_CONTROL, 0xc018_5500);
        assert_eq!(USBDEVFS_SETINTERFACE, 0x8008_5504);
        assert_eq!(USBDEVFS_SETCONFIGURATION, 0x8004_5505);
        assert_eq!(USBDEVFS_SUBMITURB, 0x8038_550a);
        assert_eq!(USBDEVFS_DISCARDURB, 0x0000_550b);
        assert_eq!(USBDEVFS_REAPURBNDELAY, 0x4008_550d);
        assert_eq!(USBDEVFS_CLAIMINTERFACE, 0x8004_550f);
        assert_eq!(USBDEVFS_RELEASEINTERFACE, 0x8004_5510);
        assert_eq!(USBDEVFS_IOCTL, 0xc010_5512);
        assert_eq!(USBDEVFS_RESET, 0x0000_5514);
        assert_eq!(USBDEVFS_CLEAR_HALT, 0x8004_5515);
        assert_eq!(USBDEVFS_DISCONNECT, 0x0000_5516);
        assert_eq!(USBDEVFS_CONNECT, 0x0000_5517);
        assert_eq!(USBDEVFS_GET_CAPABILITIES, 0x8004_551a);
        assert_eq!(USBDEVFS_DISCONNECT_CLAIM, 0x8108_551b);
        assert_eq!(USBDEVFS_GET_SPEED, 0x0000_551f);
    }

    fn socket_pair() -> (OwnedFd, OwnedFd) {
        use std::os::fd::FromRawFd;
        let mut fds = [0; 2];
        // SAFETY: fds has room for two descriptors; both are wrapped immediately.
        assert_eq!(
            unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, fds.as_mut_ptr()) },
            0
        );
        unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) }
    }

    /// A socket is not usbfs: every usbfs ioctl must come back as a plain errno (ENOTTY) through the
    /// real `FdIo` plumbing, `reap_urb` must surface it instead of spinning, and `read()` based
    /// descriptor loading must work on a descriptor that rejects `pread`.
    #[tokio::test]
    async fn fdio_maps_ioctl_errors_and_reads_descriptors_from_a_non_usbfs_fd() {
        let (a, b) = socket_pair();
        let io = FdIo::new(a).unwrap();
        assert_eq!(io.get_speed(), Err(libc::ENOTTY));
        assert_eq!(io.claim_interface(0), Err(libc::ENOTTY));
        assert_eq!(io.disconnect_claim(0), Err(libc::ENOTTY));
        assert_eq!(io.kernel_disconnect(0), Err(libc::ENOTTY));
        assert_eq!(io.set_configuration(1), Err(libc::ENOTTY));
        assert_eq!(io.set_interface(0, 1), Err(libc::ENOTTY));
        assert_eq!(io.clear_halt(0x81), Err(libc::ENOTTY));
        assert_eq!(io.reset(), Err(libc::ENOTTY));
        assert_eq!(
            io.control([0x80, 0, 0, 0, 0, 0, 2, 0], &mut [0; 2], 10),
            Err(libc::ENOTTY)
        );
        assert_eq!(
            io.control([0x80, 0, 0, 0, 0, 0, 9, 0], &mut [0; 2], 10),
            Err(libc::EINVAL),
            "buffer too small"
        );
        assert_eq!(io.reap_urb().await, Err(libc::ENOTTY));

        let payload = crate::desc::testdata::xbox_02fe();
        let n = unsafe { libc::write(b.as_raw_fd(), payload.as_ptr().cast(), payload.len()) };
        assert_eq!(n as usize, payload.len());
        unsafe { libc::shutdown(b.as_raw_fd(), libc::SHUT_WR) };
        assert_eq!(io.read_descriptors().unwrap(), payload);
    }

    #[test]
    fn fdio_refuses_to_exist_outside_a_runtime() {
        let (a, _b) = socket_pair();
        assert!(FdIo::new(a).is_err());
    }

    #[test]
    fn urb_struct_has_the_kernel_layout() {
        assert_eq!(std::mem::offset_of!(UsbdevfsUrb, flags), 8);
        assert_eq!(
            std::mem::offset_of!(UsbdevfsUrb, buffer),
            if cfg!(target_pointer_width = "64") {
                16
            } else {
                12
            }
        );
    }
}
