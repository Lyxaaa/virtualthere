//! VirtualThere USB backend over Linux usbfs.
//!
//! [`UsbfsDevice`] implements [`vt_usb::UsbDevice`] with direct `usbdevfs` ioctls on a file
//! descriptor, so it works from two places:
//!
//! * Linux: [`UsbfsDevice::open_path`] on `/dev/bus/usb/BBB/DDD` (read/write, no root when udev
//!   grants access to the node), and [`list_linux_devices`] to find candidates in sysfs.
//! * Android: [`UsbfsDevice::from_fd`] on the descriptor of an `UsbDeviceConnection` that the
//!   caller `dup()`ed (the unrooted Android USB host API hands out exactly this fd).
//!
//! `nusb`/`libusb` are deliberately not used: the USB/IP engine needs to cancel *one* URB when
//! the client unlinks it, which `USBDEVFS_DISCARDURB` does and the libraries' transfer APIs do
//! not expose per URB. See `device.rs` for the URB ownership rules.
//!
//! # Scope
//! Control, bulk and interrupt transfers are supported (large bulk transfers go out as one URB).
//! **Isochronous transfers are not implemented yet** and complete with `-EOPNOTSUPP`
//! ([`vt_usb::status::NOT_SUPPORTED`]).
//!
//! Everything that needs a real kernel is behind the small [`UsbIo`] trait; the real
//! implementation is [`FdIo`], the unit tests use an in-memory fake.

pub mod desc;
mod device;
mod diagnose;
pub mod io;
mod linux;
mod mt76;
pub mod sys;

#[cfg(test)]
mod fake;

pub use device::{Identity, Location, MAX_URB_BYTES, UsbfsDevice, map_urb_status};
pub use diagnose::{Report, Step, diagnose_fd, diagnose_io, errno_name};
pub use io::{Errno, UrbPtr, UsbIo};
pub use linux::{LinuxUsbEntry, list_devices_in, list_linux_devices, locate, parse_usbfs_path};
pub use sys::FdIo;
