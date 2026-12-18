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
/// `VDEV_ST_NULL`: the port is free.
const VDEV_ST_NULL: u32 = 4;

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

/// Parse the text of `vhci_hcd.0/status` (and `status.N`):
///
/// ```text
/// hub port sta spd dev      sockfd local_busid
/// hs  0000 004 000 00000000 000000 0-0
/// ss  0008 004 000 00000000 000000 0-0
/// ```
/// Kernels before 4.13 have no `hub` column; those ports are treated as high speed.
pub fn parse_status(text: &str) -> Vec<Port> {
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
        ports.push(Port { hub, port, status });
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

fn read_ports(base: &Path) -> Result<Vec<Port>> {
    let mut ports = Vec::new();
    for f in status_files(base) {
        let text =
            fs::read_to_string(&f).with_context(|| format!("cannot read {}", f.display()))?;
        ports.extend(parse_status(&text));
    }
    Ok(ports)
}

fn require_vhci(base: &Path) -> Result<()> {
    if !base.exists() {
        bail!(
            "{} does not exist: the vhci_hcd kernel module is not loaded (try `sudo modprobe vhci-hcd`) \
             or this kernel has no USB/IP client support. `virtualthere probe` works without it.",
            base.display()
        );
    }
    Ok(())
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

/// Import `busid` from `remote` and hand the TCP socket to `vhci_hcd`. Returns the local port.
pub async fn attach(remote: &str, busid: &str) -> Result<u32> {
    attach_at(Path::new(VHCI_SYSFS), remote, busid).await
}

async fn attach_at(base: &Path, remote: &str, busid: &str) -> Result<u32> {
    require_vhci(base)?;
    let attach_file = base.join("attach");
    // Fail early (before importing, which would block the device for other clients) if we cannot
    // write the attach file.
    fs::OpenOptions::new()
        .write(true)
        .open(&attach_file)
        .map_err(|e| map_write_error(e, &attach_file))?;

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
    let cmd = attach_command(port, fd, record.devid(), record.speed);
    fs::write(&attach_file, &cmd).map_err(|e| map_write_error(e, &attach_file))?;
    // The kernel now holds its own reference to the socket.
    drop(std_stream);
    Ok(port)
}

/// Release a vhci port (`usbip detach -p PORT`).
pub fn detach(port: u32) -> Result<()> {
    detach_at(Path::new(VHCI_SYSFS), port)
}

fn detach_at(base: &Path, port: u32) -> Result<()> {
    require_vhci(base)?;
    let file = base.join("detach");
    fs::write(&file, port.to_string()).map_err(|e| map_write_error(e, &file))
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
