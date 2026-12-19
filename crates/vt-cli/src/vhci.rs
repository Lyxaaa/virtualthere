//! Linux `vhci_hcd` attach/detach, modelled on tools/usb/usbip/src/usbip_attach.c and
//! libsrc/vhci_driver.c.
//!
//! This path needs the `vhci-hcd` kernel module and root, so it is not exercised by the container
//! demo; the parsing and command formatting below are unit-tested against the kernel's sysfs text.

use std::fs;
use std::io;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use vt_client::DeviceRecord;
use vt_proto::mgmt;

pub const VHCI_SYSFS: &str = "/sys/devices/platform/vhci_hcd.0";
/// Where the stock `usbip` tool records `host port busid` per attached vhci port (so that
/// `usbip port` can show where a device came from).
pub const VHCI_STATE_DIR: &str = "/var/run/vhci_hcd";
/// `VDEV_ST_NULL`: the port is free.
pub const VDEV_ST_NULL: u32 = 4;
/// `VDEV_ST_NOTASSIGNED`: connected, the USB address is not assigned yet.
pub const VDEV_ST_NOTASSIGNED: u32 = 5;
/// `VDEV_ST_USED`: a device is attached and enumerated.
pub const VDEV_ST_USED: u32 = 6;
/// `VDEV_ST_ERROR`: the connection broke; the port needs a detach before it can be reused.
pub const VDEV_ST_ERROR: u32 = 7;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hub {
    /// USB 2 hub: low, full and high speed devices.
    HighSpeed,
    /// USB 3 hub.
    SuperSpeed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Port {
    pub hub: Hub,
    pub port: u32,
    /// `VDEV_ST_*` value; 4 means free.
    pub status: u32,
}

/// One row of the status file with every column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortInfo {
    pub port: Port,
    /// Linux `enum usb_device_speed` of the attached device.
    pub speed: u32,
    /// `(busnum << 16) | devnum` of the remote device (0 when the port is free).
    pub devid: u32,
    /// The vhci port's own USB address of the device (`local_busid`, e.g. `1-1`).
    pub local_busid: String,
}

/// Parse the text of `vhci_hcd.0/status` (and `status.N`):
///
/// ```text
/// hub port sta spd dev      sockfd local_busid
/// hs  0000 004 000 00000000 000000 0-0
/// ss  0008 004 000 00000000 000000 0-0
/// ```
/// Kernels before 4.13 have no `hub` column; those ports are treated as high speed.
pub fn parse_status(text: &str) -> Vec<Port> {
    parse_status_full(text)
        .into_iter()
        .map(|i| i.port)
        .collect()
}

/// Like [`parse_status`], keeping the speed, remote device id and local busid columns.
pub fn parse_status_full(text: &str) -> Vec<PortInfo> {
    let mut ports = Vec::new();
    for line in text.lines().skip(1) {
        let f: Vec<&str> = line.split_whitespace().collect();
        let (hub, rest) = match f.first() {
            Some(&"hs") => (Hub::HighSpeed, &f[1..]),
            Some(&"ss") => (Hub::SuperSpeed, &f[1..]),
            Some(_) => (Hub::HighSpeed, &f[..]),
            None => continue,
        };
        if rest.len() < 2 {
            continue;
        }
        // port is decimal, sta is the decimal rendering of the VDEV_ST_* value
        let (Ok(port), Ok(status)) = (rest[0].parse::<u32>(), rest[1].parse::<u32>()) else {
            continue;
        };
        let speed = rest.get(2).and_then(|v| v.parse().ok()).unwrap_or(0);
        let devid = rest
            .get(3)
            .and_then(|v| u32::from_str_radix(v, 16).ok())
            .unwrap_or(0);
        let local_busid = rest.get(5).map(|v| (*v).to_owned()).unwrap_or_default();
        ports.push(PortInfo {
            port: Port { hub, port, status },
            speed,
            devid,
            local_busid,
        });
    }
    ports
}

/// First free port on the hub that matches the device speed (Linux `enum usb_device_speed`).
pub fn pick_free_port(ports: &[Port], speed: u32) -> Option<u32> {
    let wanted = if speed >= 5 {
        Hub::SuperSpeed
    } else {
        Hub::HighSpeed
    };
    ports
        .iter()
        .find(|p| p.hub == wanted && p.status == VDEV_ST_NULL)
        .map(|p| p.port)
}

/// The string written to the `attach` file.
pub fn attach_command(port: u32, sockfd: i32, devid: u32, speed: u32) -> String {
    format!("{port} {sockfd} {devid} {speed}")
}

fn status_files(base: &Path) -> Vec<PathBuf> {
    let mut files = vec![base.join("status")];
    for n in 1..16 {
        let p = base.join(format!("status.{n}"));
        if p.exists() {
            files.push(p);
        } else {
            break;
        }
    }
    files
}

/// Every port of every `status*` file under `base`.
pub fn read_port_info(base: &Path) -> Result<Vec<PortInfo>> {
    let mut ports = Vec::new();
    for f in status_files(base) {
        let text =
            fs::read_to_string(&f).with_context(|| format!("cannot read {}", f.display()))?;
        ports.extend(parse_status_full(&text));
    }
    Ok(ports)
}

fn read_ports(base: &Path) -> Result<Vec<Port>> {
    Ok(read_port_info(base)?.into_iter().map(|i| i.port).collect())
}

fn require_vhci(base: &Path) -> Result<()> {
    if !base.exists() {
        bail!(
            "{} does not exist: the vhci_hcd kernel module is not loaded (try `sudo modprobe vhci-hcd`) \
             or this kernel has no USB/IP client support (`virtualthere doctor` checks). \
             `virtualthere probe` works without it.",
            base.display()
        );
    }
    Ok(())
}

/// Like [`require_vhci`], but first tries `modprobe vhci-hcd` once when the module is not loaded
/// (that works as root; for anyone else it fails and the usual hint is shown).
pub fn ensure_vhci(base: &Path, modprobe: bool) -> Result<()> {
    if !base.exists() && modprobe {
        match std::process::Command::new("modprobe")
            .arg("vhci-hcd")
            .output()
        {
            Ok(out) if out.status.success() => {
                // The platform device appears right after the module's init runs.
                for _ in 0..50 {
                    if base.exists() {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
            }
            Ok(out) => tracing::debug!(
                "modprobe vhci-hcd failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ),
            Err(e) => tracing::debug!("cannot run modprobe: {e}"),
        }
    }
    require_vhci(base)
}

fn map_write_error(e: io::Error, file: &Path) -> anyhow::Error {
    if e.kind() == io::ErrorKind::PermissionDenied {
        anyhow::anyhow!(
            "permission denied writing {}: attaching needs root (run with sudo)",
            file.display()
        )
    } else {
        anyhow::Error::new(e).context(format!("cannot write {}", file.display()))
    }
}

/// Error unless the `attach` file can be opened for writing (it needs root).
pub fn check_attach_access(base: &Path) -> Result<()> {
    let attach_file = base.join("attach");
    fs::OpenOptions::new()
        .write(true)
        .open(&attach_file)
        .map(drop)
        .map_err(|e| map_write_error(e, &attach_file))
}

/// A device handed to `vhci_hcd`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attached {
    pub port: u32,
    /// `(busnum << 16) | devnum` of the remote device, as shown in the status file.
    pub devid: u32,
}

/// Import `busid` from `remote` and hand the TCP socket to `vhci_hcd`. Returns the local port.
/// Tries `modprobe vhci-hcd` once if the module is not loaded.
pub async fn attach(remote: &str, busid: &str) -> Result<u32> {
    Ok(attach_with(
        Path::new(VHCI_SYSFS),
        Some(Path::new(VHCI_STATE_DIR)),
        remote,
        busid,
        true,
    )
    .await?
    .port)
}

/// [`attach`] with explicit sysfs and state directories (`None` skips the `usbip port` record).
pub async fn attach_with(
    base: &Path,
    state_dir: Option<&Path>,
    remote: &str,
    busid: &str,
    modprobe: bool,
) -> Result<Attached> {
    ensure_vhci(base, modprobe)?;
    // Fail early (before importing, which would block the device for other clients) if we cannot
    // write the attach file.
    check_attach_access(base)?;
    let attach_file = base.join("attach");

    let mut stream = crate::connect(remote).await?;
    mgmt::write_mgmt_request(
        &mut stream,
        &mgmt::MgmtRequest::Import {
            busid: busid.to_owned(),
        },
    )
    .await?;
    let record: DeviceRecord = match mgmt::read_import_reply(&mut stream).await? {
        Ok(r) => r,
        Err(status) => bail!(
            "server refused to export {busid} (status {status}; 2 = busy, 4 = no such device)"
        ),
    };

    let ports = read_ports(base)?;
    let Some(port) = pick_free_port(&ports, record.speed) else {
        bail!("no free vhci_hcd port for a speed-{} device", record.speed);
    };

    let std_stream = stream.into_std()?;
    std_stream.set_nonblocking(false)?;
    let fd = std_stream.as_raw_fd();
    // A silently dead peer (cable pulled, box powered off) must eventually break the connection
    // so vhci_hcd tears the device down; the stock `usbip attach` does the same.
    set_keepalive(fd);
    let cmd = attach_command(port, fd, record.devid(), record.speed);
    fs::write(&attach_file, &cmd).map_err(|e| map_write_error(e, &attach_file))?;
    // The kernel now holds its own reference to the socket.
    drop(std_stream);
    if let Some(dir) = state_dir {
        let (host, tcp_port) = split_remote(&crate::normalize_remote(remote));
        if let Err(e) = write_record(dir, port, &host, &tcp_port, busid) {
            tracing::debug!("cannot write {} record for port {port}: {e}", dir.display());
        }
    }
    Ok(Attached {
        port,
        devid: record.devid(),
    })
}

/// `host:port` or `[v6]:port` into the two strings the stock tool records.
fn split_remote(normalized: &str) -> (String, String) {
    match normalized.rsplit_once(':') {
        Some((h, p)) => (h.trim_matches(['[', ']']).to_owned(), p.to_owned()),
        None => (normalized.to_owned(), crate::DEFAULT_PORT.to_string()),
    }
}

fn set_keepalive(fd: i32) {
    for (level, name, value) in [
        (libc::SOL_SOCKET, libc::SO_KEEPALIVE, 1),
        (libc::IPPROTO_TCP, libc::TCP_KEEPIDLE, 10),
        (libc::IPPROTO_TCP, libc::TCP_KEEPINTVL, 5),
        (libc::IPPROTO_TCP, libc::TCP_KEEPCNT, 3),
    ] {
        // SAFETY: `fd` is a valid socket owned by the caller and `value` outlives the call.
        unsafe {
            libc::setsockopt(
                fd,
                level,
                name,
                (&raw const value).cast(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            );
        }
    }
}

fn record_path(dir: &Path, port: u32) -> PathBuf {
    dir.join(format!("port{port}"))
}

/// The record `usbip port` reads (`host port busid` on one line, as in libsrc/vhci_driver.c).
pub fn write_record(
    dir: &Path,
    port: u32,
    host: &str,
    tcp_port: &str,
    busid: &str,
) -> io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o700)
        .open(record_path(dir, port))?;
    io::Write::write_all(&mut f, format!("{host} {tcp_port} {busid}\n").as_bytes())
}

/// Forget the `usbip port` record of a port (missing is fine).
pub fn remove_record(dir: &Path, port: u32) {
    let _ = fs::remove_file(record_path(dir, port));
}

/// Release a vhci port (`usbip detach -p PORT`).
pub fn detach(port: u32) -> Result<()> {
    detach_at(Path::new(VHCI_SYSFS), port)?;
    remove_record(Path::new(VHCI_STATE_DIR), port);
    Ok(())
}

fn detach_at(base: &Path, port: u32) -> Result<()> {
    require_vhci(base)?;
    let file = base.join("detach");
    fs::write(&file, port.to_string()).map_err(|e| map_write_error(e, &file))
}

pub(crate) fn detach_port(base: &Path, port: u32) -> Result<()> {
    detach_at(base, port)
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATUS: &str = "hub port sta spd dev      sockfd local_busid\n\
hs  0000 006 003 00010002 000003 1-1\n\
hs  0001 004 000 00000000 000000 0-0\n\
ss  0008 004 000 00000000 000000 0-0\n\
ss  0009 006 005 00010003 000004 1-2\n";

    #[test]
    fn parses_hub_port_status() {
        let p = parse_status(STATUS);
        assert_eq!(p.len(), 4);
        assert_eq!(
            p[0],
            Port {
                hub: Hub::HighSpeed,
                port: 0,
                status: 6
            }
        );
        assert_eq!(
            p[3],
            Port {
                hub: Hub::SuperSpeed,
                port: 9,
                status: 6
            }
        );
    }

    #[test]
    fn picks_port_matching_speed() {
        let p = parse_status(STATUS);
        assert_eq!(pick_free_port(&p, 3), Some(1), "high speed -> hs hub");
        assert_eq!(pick_free_port(&p, 2), Some(1));
        assert_eq!(pick_free_port(&p, 5), Some(8), "super speed -> ss hub");
        let all_busy =
            parse_status("hub port sta spd dev sockfd local_busid\nhs 0000 006 003 1 3 1-1\n");
        assert_eq!(pick_free_port(&all_busy, 3), None);
    }

    #[test]
    fn old_kernels_without_hub_column() {
        let p = parse_status(
            "prt sta spd dev      sockfd local_busid\n0000 004 000 00000000 000000 0-0\n",
        );
        assert_eq!(
            p,
            vec![Port {
                hub: Hub::HighSpeed,
                port: 0,
                status: 4
            }]
        );
    }

    #[test]
    fn garbage_is_skipped() {
        assert!(parse_status("").is_empty());
        assert!(parse_status("header\nhs zzzz\n\nfoo\n").is_empty());
    }

    #[test]
    fn attach_string_matches_usbip() {
        assert_eq!(attach_command(1, 7, 0x0001_0002, 3), "1 7 65538 3");
    }

    #[test]
    fn missing_vhci_gives_clear_error() {
        let e = require_vhci(Path::new("/nonexistent/vhci_hcd.0"))
            .unwrap_err()
            .to_string();
        assert!(e.contains("vhci_hcd kernel module is not loaded"), "{e}");
        let e = detach_at(Path::new("/nonexistent/vhci_hcd.0"), 0)
            .unwrap_err()
            .to_string();
        assert!(e.contains("not loaded"), "{e}");
    }
}
