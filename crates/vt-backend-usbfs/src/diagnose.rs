//! On-device self test: runs every ioctl the server needs against one usbfs fd and records the
//! errno of each step. Meant for the Android "Diagnose" button, where SELinux or the vendor
//! kernel may refuse individual operations (see docs/research-xbox-android.md, section 5).

use std::os::fd::OwnedFd;
use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use vt_usb::{Direction, TransferType, UrbRequest, UsbDevice};

use crate::desc;
use crate::device::{Location, Params, UsbfsDevice, claim_one, read_string};
use crate::io::{Errno, UsbIo};
use crate::sys::FdIo;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Step {
    pub name: String,
    pub ok: bool,
    pub errno: Option<i32>,
    pub errno_name: Option<String>,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Default, PartialEq, Eq)]
pub struct EndpointSummary {
    pub address: String,
    pub kind: String,
    pub max_packet: u16,
}

#[derive(Debug, Clone, Serialize, Default, PartialEq, Eq)]
pub struct InterfaceSummary {
    pub number: u8,
    pub alt: u8,
    pub class: String,
    pub endpoints: Vec<EndpointSummary>,
}

#[derive(Debug, Clone, Serialize, Default, PartialEq, Eq)]
pub struct DeviceSummary {
    pub vid_pid: String,
    pub bcd_usb: String,
    pub device_class: String,
    pub num_configurations: u8,
    pub serial: Option<String>,
    pub interfaces: Vec<InterfaceSummary>,
}

#[derive(Debug, Clone, Serialize, Default, PartialEq, Eq)]
pub struct Report {
    pub device: Option<DeviceSummary>,
    pub steps: Vec<Step>,
    /// Number of failed steps.
    pub failed: usize,
    pub verdict: String,
}

/// Symbolic name for common errnos seen with usbfs on Android.
pub fn errno_name(e: Errno) -> String {
    let n = match e {
        libc::EPERM => "EPERM",
        libc::ENOENT => "ENOENT",
        libc::EIO => "EIO",
        libc::EBADF => "EBADF",
        libc::EAGAIN => "EAGAIN",
        libc::ENOMEM => "ENOMEM",
        libc::EACCES => "EACCES",
        libc::EFAULT => "EFAULT",
        libc::EBUSY => "EBUSY",
        libc::ENODEV => "ENODEV",
        libc::EINVAL => "EINVAL",
        libc::ENOTTY => "ENOTTY",
        libc::ENOSPC => "ENOSPC",
        libc::ESPIPE => "ESPIPE",
        libc::EPIPE => "EPIPE",
        libc::ENOSYS => "ENOSYS",
        libc::ENODATA => "ENODATA",
        libc::EPROTO => "EPROTO",
        libc::EOVERFLOW => "EOVERFLOW",
        libc::EOPNOTSUPP => "EOPNOTSUPP",
        libc::ESHUTDOWN => "ESHUTDOWN",
        libc::ETIMEDOUT => "ETIMEDOUT",
        libc::EREMOTEIO => "EREMOTEIO",
        _ => return format!("errno {e}"),
    };
    n.to_string()
}

struct Recorder {
    steps: Vec<Step>,
}

impl Recorder {
    fn rec(&mut self, name: impl Into<String>, r: Result<String, Errno>) -> bool {
        let (ok, errno, detail) = match r {
            Ok(d) => (true, None, Some(d).filter(|d| !d.is_empty())),
            Err(e) => (
                false,
                Some(e),
                Some(std::io::Error::from_raw_os_error(e).to_string()),
            ),
        };
        self.steps.push(Step {
            name: name.into(),
            ok,
            errno,
            errno_name: errno.map(errno_name),
            detail,
        });
        ok
    }
}

/// Run the self test on an owned usbfs fd. Must run inside a tokio runtime.
pub async fn diagnose_fd(fd: OwnedFd, set_alt0: bool) -> Report {
    match FdIo::new(fd) {
        Ok(io) => diagnose_io(Arc::new(io), set_alt0).await,
        Err(e) => {
            let mut r = Recorder { steps: Vec::new() };
            r.rec(
                "register_fd_with_runtime",
                Err(e.raw_os_error().unwrap_or(libc::EIO)),
            );
            finish(r.steps, None)
        }
    }
}

fn finish(steps: Vec<Step>, device: Option<DeviceSummary>) -> Report {
    let failed = steps.iter().filter(|s| !s.ok).count();
    let verdict = if failed == 0 {
        "all steps passed".to_string()
    } else {
        let names: Vec<&str> = steps
            .iter()
            .filter(|s| !s.ok)
            .map(|s| s.name.as_str())
            .collect();
        format!("{failed} step(s) failed: {}", names.join(", "))
    };
    Report {
        device,
        steps,
        failed,
        verdict,
    }
}

/// Run the self test on any [`UsbIo`].
pub async fn diagnose_io(io: Arc<dyn UsbIo>, set_alt0: bool) -> Report {
    let mut r = Recorder { steps: Vec::new() };

    let raw = match io.read_descriptors() {
        Ok(raw) => {
            r.rec("read_descriptors", Ok(format!("{} bytes", raw.len())));
            raw
        }
        Err(e) => {
            r.rec("read_descriptors", Err(e));
            return finish(r.steps, None);
        }
    };
    let parsed = match desc::parse(&raw) {
        Ok(p) => {
            r.rec(
                "parse_descriptors",
                Ok(format!("{} configuration(s)", p.configs.len())),
            );
            p
        }
        Err(e) => {
            r.steps.push(Step {
                name: "parse_descriptors".into(),
                ok: false,
                errno: None,
                errno_name: None,
                detail: Some(e.to_string()),
            });
            return finish(r.steps, None);
        }
    };

    r.rec(
        "get_speed",
        io.get_speed()
            .map(|v| format!("{:?} ({v})", desc::speed_from_ioctl(v))),
    );
    r.rec(
        "get_capabilities",
        io.capabilities().map(|c| format!("0x{c:x}")),
    );

    let mut cv = [0u8; 1];
    let cfg = io.control([0x80, 8, 0, 0, 0, 0, 1, 0], &mut cv, 1000);
    let active = match cfg {
        Ok(1) => Some(cv[0]),
        _ => None,
    };
    r.rec(
        "control_get_configuration",
        cfg.map(|_| format!("active configuration {}", cv[0])),
    );
    let mut st = [0u8; 2];
    r.rec(
        "control_get_status",
        io.control([0x80, 0, 0, 0, 0, 0, 2, 0], &mut st, 1000)
            .map(|n| format!("{n} bytes: {st:02x?}")),
    );

    let serial = read_string(&*io, parsed.device.serial_index);
    if parsed.device.serial_index != 0 {
        let res = serial.clone().ok_or(libc::EIO);
        r.rec("control_get_string_serial", res);
    }

    let config = active
        .and_then(|v| parsed.configs.iter().find(|c| desc::config_value(c) == v))
        .or_else(|| parsed.configs.first())
        .cloned()
        .unwrap_or_default();
    let ifaces = desc::interfaces(&config);
    let summary = DeviceSummary {
        vid_pid: format!(
            "{:04x}:{:04x}",
            parsed.device.vendor_id, parsed.device.product_id
        ),
        bcd_usb: format!(
            "{:x}.{:02x}",
            parsed.device.bcd_usb >> 8,
            parsed.device.bcd_usb & 0xff
        ),
        device_class: format!("{:02x}", parsed.device.class),
        num_configurations: parsed.device.num_configurations,
        serial,
        interfaces: ifaces
            .iter()
            .map(|i| InterfaceSummary {
                number: i.number,
                alt: i.alt_setting,
                class: format!("{:02x}/{:02x}/{:02x}", i.class, i.subclass, i.protocol),
                endpoints: i
                    .endpoints
                    .iter()
                    .map(|e| EndpointSummary {
                        address: format!("0x{:02x}", e.address),
                        kind: ["control", "iso", "bulk", "interrupt"]
                            [usize::from(e.attributes & 3)]
                        .to_string(),
                        max_packet: e.max_packet_size,
                    })
                    .collect(),
            })
            .collect(),
    };

    let numbers = desc::interface_numbers(&config);
    let mut claimed = Vec::new();
    for &n in &numbers {
        // Same path the server takes, but record which variant worked.
        let first = io.disconnect_claim(n);
        let res = match first {
            Ok(()) => Ok("DISCONNECT_CLAIM".to_string()),
            Err(e1) => {
                let fb = claim_one(&*io, n);
                match fb {
                    Ok(()) => Ok(format!(
                        "DISCONNECT_CLAIM failed ({}), fallback ok",
                        errno_name(e1)
                    )),
                    Err(e) => Err(e),
                }
            }
        };
        if r.rec(format!("claim_interface[{n}]"), res) {
            claimed.push(n);
        }
    }

    if set_alt0 {
        for &n in &claimed {
            r.rec(
                format!("set_interface[{n}]=alt0"),
                io.set_interface(n, 0).map(|()| String::new()),
            );
        }
    }

    // The asynchronous path the server really uses: SUBMITURB + poll + REAPURBNDELAY.
    let params = Params {
        busid: "diag".into(),
        label: "diagnose".into(),
        location: Location::default(),
        rebind_on_close: false,
    };
    match UsbfsDevice::with_io(io.clone(), params) {
        Err(e) => {
            r.rec(
                "async_urb_setup",
                Err(e.raw_os_error().unwrap_or(libc::EIO)),
            );
        }
        Ok(dev) => {
            let fut = dev.submit(UrbRequest {
                seqnum: 1,
                endpoint: 0,
                direction: Direction::In,
                transfer_type: TransferType::Control,
                transfer_flags: 0,
                length: 2,
                setup: [0x80, 0, 0, 0, 0, 0, 2, 0],
                data: Vec::new(),
                interval: 0,
                start_frame: 0,
                iso_packets: Vec::new(),
            });
            let res = match tokio::time::timeout(Duration::from_secs(3), fut).await {
                Ok(res) if res.status == 0 => Ok(format!(
                    "GET_STATUS via SUBMITURB/REAPURB: {:02x?}",
                    res.data
                )),
                Ok(res) => Err(-res.status),
                Err(_) => Err(libc::ETIMEDOUT),
            };
            r.rec("async_urb_control_get_status", res);
            dev.close().await;
        }
    }

    for &n in &claimed {
        r.rec(
            format!("release_interface[{n}]"),
            io.release_interface(n).map(|()| String::new()),
        );
    }
    finish(r.steps, Some(summary))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desc::testdata;
    use crate::fake::FakeIo;

    async fn drive(fake: &Arc<FakeIo>) {
        // Answer the diagnose URB like the kernel would.
        for _ in 0..200 {
            let ptr = fake.state.lock().unwrap().pending.first().copied();
            if let Some(p) = ptr {
                fake.complete(p, 0, &[1, 0]);
                return;
            }
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn passes_on_a_healthy_device_and_records_every_step() {
        let fake = FakeIo::new(testdata::xbox_02fe());
        let io: Arc<dyn UsbIo> = fake.clone();
        let (report, _) = tokio::join!(diagnose_io(io, true), drive(&fake));
        assert_eq!(report.failed, 0, "{report:#?}");
        let names: Vec<&str> = report.steps.iter().map(|s| s.name.as_str()).collect();
        for n in [
            "read_descriptors",
            "get_speed",
            "control_get_configuration",
            "control_get_status",
            "claim_interface[0]",
            "set_interface[0]=alt0",
            "async_urb_control_get_status",
            "release_interface[0]",
        ] {
            assert!(names.contains(&n), "missing step {n}: {names:?}");
        }
        let d = report.device.unwrap();
        assert_eq!(d.vid_pid, "045e:02fe");
        assert_eq!(d.interfaces[0].endpoints.len(), 8);
        assert_eq!(d.serial.as_deref(), Some("SN123"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn records_the_errno_of_a_refused_ioctl() {
        let fake = FakeIo::new(testdata::xbox_02fe());
        fake.fail("disconnect_claim", libc::EPERM);
        fake.fail("kernel_disconnect", libc::EPERM);
        fake.fail("claim_interface", libc::EACCES);
        fake.fail("get_speed", libc::ENOTTY);
        let io: Arc<dyn UsbIo> = fake.clone();
        let (report, _) = tokio::join!(diagnose_io(io, false), drive(&fake));
        let claim = report
            .steps
            .iter()
            .find(|s| s.name == "claim_interface[0]")
            .unwrap();
        assert!(!claim.ok);
        assert_eq!(claim.errno, Some(libc::EACCES));
        assert_eq!(claim.errno_name.as_deref(), Some("EACCES"));
        let speed = report.steps.iter().find(|s| s.name == "get_speed").unwrap();
        assert_eq!(speed.errno_name.as_deref(), Some("ENOTTY"));
        assert_eq!(report.failed, 2, "{report:#?}");
        assert!(report.verdict.contains("claim_interface[0]"));
    }

    #[tokio::test(flavor = "current_thread")]
    async fn unreadable_descriptors_stop_early_with_the_errno() {
        let fake = FakeIo::new(Vec::new());
        fake.fail("read_descriptors", libc::EACCES);
        let io: Arc<dyn UsbIo> = fake.clone();
        let report = diagnose_io(io, false).await;
        assert_eq!(report.steps.len(), 1);
        assert_eq!(report.steps[0].errno, Some(libc::EACCES));
        assert!(report.device.is_none());
    }
}
