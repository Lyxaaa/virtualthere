//! Linux-specific helpers: opening `/dev/bus/usb/BBB/DDD`, scanning sysfs, locating an fd.

use std::fs::{self, OpenOptions};
use std::io;
use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::device::{Identity, Location, Params, UsbfsDevice, identify};
use crate::sys::FdIo;

/// One USB device found in `/sys/bus/usb/devices`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinuxUsbEntry {
    /// sysfs name, e.g. `1-2` or `3-1.4`. Used as the export busid on Linux.
    pub busid: String,
    pub busnum: u32,
    pub devnum: u32,
    pub vendor_id: u16,
    pub product_id: u16,
    pub device_class: u8,
    pub manufacturer: Option<String>,
    pub product: Option<String>,
    pub serial: Option<String>,
    /// `/dev/bus/usb/BBB/DDD`
    pub path: String,
}

impl LinuxUsbEntry {
    pub fn is_hub(&self) -> bool {
        self.device_class == 9
    }

    pub fn label(&self) -> String {
        match (&self.manufacturer, &self.product) {
            (Some(m), Some(p)) if !p.starts_with(m.as_str()) => format!("{m} {p}"),
            (_, Some(p)) => p.clone(),
            (Some(m), None) => m.clone(),
            _ => format!("USB device {:04x}:{:04x}", self.vendor_id, self.product_id),
        }
    }
}

fn read_attr(dir: &Path, name: &str) -> Option<String> {
    fs::read_to_string(dir.join(name))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn read_hex<T: TryFrom<u32>>(dir: &Path, name: &str) -> Option<T> {
    T::try_from(u32::from_str_radix(&read_attr(dir, name)?, 16).ok()?).ok()
}

/// Scan a sysfs `devices` directory (`/sys/bus/usb/devices` or a test fixture). Interfaces
/// (`1-2:1.0`) and root hubs (`usb1`) are skipped; hubs are listed, see [`LinuxUsbEntry::is_hub`].
pub fn list_devices_in(root: &Path) -> Vec<LinuxUsbEntry> {
    let Ok(rd) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.contains(':') || name.starts_with("usb") {
            continue;
        }
        let dir = e.path();
        let (Some(busnum), Some(devnum)) = (
            read_attr(&dir, "busnum").and_then(|s| s.parse::<u32>().ok()),
            read_attr(&dir, "devnum").and_then(|s| s.parse::<u32>().ok()),
        ) else {
            continue;
        };
        let (Some(vendor_id), Some(product_id)) =
            (read_hex(&dir, "idVendor"), read_hex(&dir, "idProduct"))
        else {
            continue;
        };
        out.push(LinuxUsbEntry {
            busid: name,
            busnum,
            devnum,
            vendor_id,
            product_id,
            device_class: read_hex(&dir, "bDeviceClass").unwrap_or(0),
            manufacturer: read_attr(&dir, "manufacturer"),
            product: read_attr(&dir, "product"),
            serial: read_attr(&dir, "serial"),
            path: format!("/dev/bus/usb/{busnum:03}/{devnum:03}"),
        });
    }
    out.sort_by_key(|a| (a.busnum, a.devnum));
    out
}

/// Devices the Linux server can export (busid = sysfs name such as `1-2`).
pub fn list_linux_devices() -> Vec<LinuxUsbEntry> {
    list_devices_in(Path::new("/sys/bus/usb/devices"))
}

/// Parse `.../usb/BBB/DDD`.
pub fn parse_usbfs_path(path: &Path) -> Option<(u32, u32)> {
    let dev = path.file_name()?.to_str()?.parse().ok()?;
    let bus = path.parent()?.file_name()?.to_str()?.parse().ok()?;
    Some((bus, dev))
}

/// Linux `dev_t` -> (major, minor), as in `<sys/sysmacros.h>`.
fn split_dev(rdev: u64) -> (u32, u32) {
    let major = ((rdev >> 8) & 0xfff) | ((rdev >> 32) & !0xfff);
    let minor = (rdev & 0xff) | ((rdev >> 12) & !0xff);
    (major as u32, minor as u32)
}

/// Work out bus/device number and path of an fd: from `fstat` (usbfs char device 189:minor,
/// `minor = (bus-1)*128 + (dev-1)`), else from `/proc/self/fd`.
#[allow(clippy::useless_conversion)] // field widths differ per target
pub fn locate(fd: BorrowedFd<'_>) -> Location {
    let raw = fd.as_raw_fd();
    // SAFETY: `st` is written by fstat on a valid fd.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // Field widths differ between 32/64-bit Linux and Android libcs: widen explicitly.
    if unsafe { libc::fstat(raw, &mut st) } == 0
        && (u32::from(st.st_mode) & u32::from(libc::S_IFMT)) == u32::from(libc::S_IFCHR)
    {
        let (major, minor) = split_dev(u64::from(st.st_rdev));
        if major == 189 {
            let (bus, dev) = (minor / 128 + 1, minor % 128 + 1);
            return Location {
                path: Some(format!("/dev/bus/usb/{bus:03}/{dev:03}")),
                busnum: Some(bus),
                devnum: Some(dev),
            };
        }
    }
    if let Ok(target) = fs::read_link(format!("/proc/self/fd/{raw}"))
        && let Some((bus, dev)) = parse_usbfs_path(&target)
    {
        return Location {
            path: Some(target.to_string_lossy().into_owned()),
            busnum: Some(bus),
            devnum: Some(dev),
        };
    }
    Location::default()
}

impl UsbfsDevice {
    /// Open `/dev/bus/usb/BBB/DDD` read/write (no root needed when udev grants access) and wrap
    /// it. The busid and label come from sysfs when the device is found there.
    ///
    /// Must be called inside a tokio runtime.
    pub fn open_path(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = path.as_ref();
        let (bus, dev) = parse_usbfs_path(path).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} is not a /dev/bus/usb/BBB/DDD path", path.display()),
            )
        })?;
        let known = list_linux_devices()
            .into_iter()
            .find(|e| e.busnum == bus && e.devnum == dev);
        let (busid, label) = match known {
            Some(e) => (e.busid.clone(), e.label()),
            None => (format!("{bus}-{dev}"), String::new()),
        };
        Self::open_path_as(path, busid, label)
    }

    /// Like [`UsbfsDevice::open_path`] with an explicit busid and label (an empty label becomes
    /// `VID:PID`).
    pub fn open_path_as(
        path: impl AsRef<Path>,
        busid: impl Into<String>,
        label: impl Into<String>,
    ) -> io::Result<Self> {
        let path: PathBuf = path.as_ref().to_path_buf();
        let file = OpenOptions::new().read(true).write(true).open(&path)?;
        let fd = OwnedFd::from(file);
        let mut location = locate(std::os::fd::AsFd::as_fd(&fd));
        let (bus, dev) = parse_usbfs_path(&path).unzip();
        location.path = Some(path.to_string_lossy().into_owned());
        location.busnum = bus.or(location.busnum);
        location.devnum = dev.or(location.devnum);
        Self::build(fd, busid.into(), label.into(), location, true)
    }

    /// Wrap a usbfs fd, for example `UsbDeviceConnection.getFileDescriptor()` after the caller
    /// `dup()`ed it. Takes ownership of `fd` and closes it on drop.
    ///
    /// Must be called inside a tokio runtime.
    pub fn from_fd(
        fd: OwnedFd,
        busid: impl Into<String>,
        label: impl Into<String>,
    ) -> io::Result<Self> {
        let location = locate(std::os::fd::AsFd::as_fd(&fd));
        Self::build(fd, busid.into(), label.into(), location, false)
    }

    fn build(
        fd: OwnedFd,
        busid: String,
        label: String,
        location: Location,
        rebind_on_close: bool,
    ) -> io::Result<Self> {
        Self::build_on(
            Arc::new(FdIo::new(fd)?),
            busid,
            label,
            location,
            rebind_on_close,
        )
    }

    /// Like [`UsbfsDevice::from_fd`], but the busid is chosen after the device was identified
    /// (VID/PID/serial), so a server can keep it stable across re-enumeration.
    pub fn from_fd_with(
        fd: OwnedFd,
        label: impl Into<String>,
        choose_busid: impl FnOnce(&Identity) -> String,
    ) -> io::Result<Self> {
        let location = locate(std::os::fd::AsFd::as_fd(&fd));
        let io = Arc::new(FdIo::new(fd)?);
        let identity = identify(&*io)?;
        let busid = choose_busid(&identity);
        Self::build_on(io, busid, label.into(), location, false)
    }

    fn build_on(
        io: Arc<FdIo>,
        busid: String,
        label: String,
        location: Location,
        rebind_on_close: bool,
    ) -> io::Result<Self> {
        let mut dev = Self::with_io(
            io,
            Params {
                busid,
                label: label.clone(),
                location,
                rebind_on_close,
            },
        )?;
        if label.is_empty() {
            let d = dev.device_descriptor();
            dev.set_label(format!(
                "USB device {:04x}:{:04x}",
                d.vendor_id, d.product_id
            ));
        }
        Ok(dev)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, name: &str, v: &str) {
        fs::write(dir.join(name), format!("{v}\n")).unwrap();
    }

    #[test]
    fn scans_a_sysfs_tree() {
        let root = std::env::temp_dir().join(format!("vt-sysfs-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for (name, bus, dev, vid, pid, class, product) in [
            (
                "1-2",
                "1",
                "5",
                "045e",
                "02fe",
                "00",
                Some("Xbox Wireless Adapter"),
            ),
            ("1-3", "1", "6", "05e3", "0610", "09", None),
            ("usb1", "1", "1", "1d6b", "0002", "09", None),
            ("1-2:1.0", "1", "5", "045e", "02fe", "00", None),
        ] {
            let d = root.join(name);
            fs::create_dir_all(&d).unwrap();
            write(&d, "busnum", bus);
            write(&d, "devnum", dev);
            write(&d, "idVendor", vid);
            write(&d, "idProduct", pid);
            write(&d, "bDeviceClass", class);
            if let Some(p) = product {
                write(&d, "product", p);
                write(&d, "manufacturer", "Microsoft");
            }
        }
        let list = list_devices_in(&root);
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(
            list.len(),
            2,
            "interfaces and root hubs are skipped: {list:?}"
        );
        assert_eq!(list[0].busid, "1-2");
        assert_eq!((list[0].vendor_id, list[0].product_id), (0x045e, 0x02fe));
        assert_eq!(list[0].path, "/dev/bus/usb/001/005");
        assert_eq!(list[0].label(), "Microsoft Xbox Wireless Adapter");
        assert!(!list[0].is_hub());
        assert!(list[1].is_hub());
        assert_eq!(list[1].label(), "USB device 05e3:0610");
    }

    #[test]
    fn missing_sysfs_is_empty_not_an_error() {
        assert!(list_devices_in(Path::new("/nonexistent/sysfs")).is_empty());
    }

    #[test]
    fn splits_device_numbers_like_sysmacros() {
        // /dev/bus/usb/001/002 is 189:1, /dev/bus/usb/003/007 is 189:262 (= (3-1)*128 + 6).
        assert_eq!(split_dev((189 << 8) | 1), (189, 1));
        let minor = 262u64;
        let rdev = (189 << 8) | (minor & 0xff) | ((minor & !0xff) << 12);
        assert_eq!(split_dev(rdev), (189, 262));
    }

    #[test]
    fn parses_usbfs_paths() {
        assert_eq!(
            parse_usbfs_path(Path::new("/dev/bus/usb/001/002")),
            Some((1, 2))
        );
        assert_eq!(parse_usbfs_path(Path::new("/dev/null")), None);
    }

    #[tokio::test]
    async fn open_path_rejects_non_usb_paths_and_missing_devices() {
        assert!(UsbfsDevice::open_path("/dev/null").is_err());
        let e = UsbfsDevice::open_path("/dev/bus/usb/250/250")
            .err()
            .unwrap();
        assert_eq!(e.kind(), io::ErrorKind::NotFound);
    }
}
