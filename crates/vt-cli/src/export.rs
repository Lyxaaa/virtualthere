//! `virtualthere-server --usb SPEC`: resolve specs to local USB devices and keep them exported
//! while they are unplugged and replugged.
//!
//! The server never exits because a device is missing: [`Exporter::reconcile`] runs once at start
//! and then every few seconds against a fresh scan of `/sys/bus/usb/devices`. It adds a device
//! to the [`Registry`] when a spec starts matching and removes it (ending any client session)
//! when it disappears or is re-enumerated under a new device number.
//!
//! Busids stay stable: a `VID:PID` spec keeps the busid it was first exported under, even if the
//! device later shows up in another port, so a client's `watch`/attach unit keeps working.

use std::collections::HashSet;
use std::io;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use vt_backend_usbfs::{LinuxUsbEntry, parse_usbfs_path};
use vt_server::Registry;
use vt_usb::UsbDevice;

/// What one `--usb` argument names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Spec {
    /// sysfs busid such as `1-2` or `3-1.4`: whatever sits in that port.
    Busid(String),
    /// Any device with this vendor and product id (exactly one must be connected).
    VidPid(u16, u16),
}

impl std::fmt::Display for Spec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Spec::Busid(b) => write!(f, "busid {b}"),
            Spec::VidPid(v, p) => write!(f, "{v:04x}:{p:04x}"),
        }
    }
}

fn valid_busid(s: &str) -> bool {
    // `bus-port[.port...]`, all decimal.
    let Some((bus, ports)) = s.split_once('-') else {
        return false;
    };
    !bus.is_empty()
        && bus.bytes().all(|b| b.is_ascii_digit())
        && ports
            .split('.')
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

/// Parse one `--usb` argument. A `/dev/bus/usb/BBB/DDD` path names a device that must exist right
/// now; it is then followed by its busid like a `Busid` spec (device numbers change on replug).
pub fn parse_spec(spec: &str, devices: &[LinuxUsbEntry]) -> Result<Spec> {
    if spec.starts_with('/') {
        let (bus, dev) = parse_usbfs_path(Path::new(spec))
            .with_context(|| format!("{spec} is not a /dev/bus/usb/BBB/DDD path"))?;
        let entry = devices
            .iter()
            .find(|e| e.busnum == bus && e.devnum == dev)
            .with_context(|| format!("no USB device at {spec}"))?;
        return Ok(Spec::Busid(entry.busid.clone()));
    }
    if let Some((v, p)) = spec.split_once(':') {
        let vid = u16::from_str_radix(v, 16).with_context(|| format!("bad vendor id in {spec}"))?;
        let pid =
            u16::from_str_radix(p, 16).with_context(|| format!("bad product id in {spec}"))?;
        return Ok(Spec::VidPid(vid, pid));
    }
    if valid_busid(spec) {
        return Ok(Spec::Busid(spec.to_owned()));
    }
    bail!(
        "{spec:?} is not a busid (like 1-2 or 3-1.4), a VID:PID pair (045e:02fe) or a /dev/bus/usb/BBB/DDD path (try --list-usb)"
    )
}

/// The device a spec names right now: `Ok(None)` when it is not connected, an error when the spec
/// is ambiguous.
pub fn resolve<'a>(spec: &Spec, devices: &'a [LinuxUsbEntry]) -> Result<Option<&'a LinuxUsbEntry>> {
    match spec {
        Spec::Busid(b) => Ok(devices.iter().find(|e| e.busid == *b)),
        Spec::VidPid(v, p) => {
            let mut found = devices
                .iter()
                .filter(|e| e.vendor_id == *v && e.product_id == *p);
            let first = found.next();
            if first.is_some() && found.next().is_some() {
                bail!("several {v:04x}:{p:04x} devices are connected; pick one by busid");
            }
            Ok(first)
        }
    }
}

/// A udev rule for one device, shown when the device node cannot be opened.
pub fn udev_hint(vendor_id: u16, product_id: u16) -> String {
    format!(
        "Without root, give this user access with a udev rule such as\n  \
         SUBSYSTEM==\"usb\", ENV{{DEVTYPE}}==\"usb_device\", ATTR{{idVendor}}==\"{vendor_id:04x}\", ATTR{{idProduct}}==\"{product_id:04x}\", GROUP=\"virtualthere\", MODE=\"0660\", TAG+=\"uaccess\"\n\
         in /etc/udev/rules.d/70-virtualthere.rules (the package installs a template), then run\n  \
         sudo udevadm control --reload && sudo udevadm trigger --subsystem-match=usb\n\
         TAG+=\"uaccess\" covers the logged-in desktop user; for a service or other users add them to the\n\
         `virtualthere` group (sudo usermod -aG virtualthere $USER, then log in again)"
    )
}

/// What changed during one [`Exporter::reconcile`] pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Added { busid: String },
    Removed { busid: String },
}

/// Opens a local device for export under the given busid.
pub type Opener<'a> = dyn FnMut(&LinuxUsbEntry, &str) -> io::Result<Arc<dyn UsbDevice>> + 'a;

struct Current {
    export_busid: String,
    sys_busid: String,
    busnum: u32,
    devnum: u32,
}

struct Slot {
    spec: Spec,
    /// First busid this slot was exported under; reused when the device comes back elsewhere.
    sticky: Option<String>,
    current: Option<Current>,
    /// Device instance (bus, dev) we last failed on, so a persistent error logs once.
    failed: Option<(u32, u32)>,
    /// Whether the "waiting for" / ambiguity notice was already logged.
    announced: bool,
}

/// Tracks the `--usb` specs against the devices that are plugged in.
pub struct Exporter {
    slots: Vec<Slot>,
}

impl Exporter {
    pub fn new(specs: Vec<Spec>) -> Self {
        Self {
            slots: specs
                .into_iter()
                .map(|spec| Slot {
                    spec,
                    sticky: None,
                    current: None,
                    failed: None,
                    announced: false,
                })
                .collect(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// Bring the registry in line with `devices` (a fresh sysfs scan). With `strict`, a device
    /// that is present but cannot be exported (hub, no permission) is an error instead of a
    /// warning, so a misconfigured service fails at start rather than idling.
    pub fn reconcile(
        &mut self,
        registry: &Registry,
        devices: &[LinuxUsbEntry],
        open: &mut Opener<'_>,
        strict: bool,
    ) -> Result<Vec<Change>> {
        let mut changes = Vec::new();

        // Pass 1: drop exports whose device is gone or was re-enumerated.
        for slot in &mut self.slots {
            let Some(cur) = &slot.current else { continue };
            let still_there = devices.iter().any(|e| {
                e.busid == cur.sys_busid && e.busnum == cur.busnum && e.devnum == cur.devnum
            });
            if still_there {
                continue;
            }
            tracing::info!(
                "{} unplugged: no longer exporting {}",
                slot.spec,
                cur.export_busid
            );
            registry.remove(&cur.export_busid);
            changes.push(Change::Removed {
                busid: cur.export_busid.clone(),
            });
            slot.current = None;
        }

        // Pass 2: export devices that match a spec and are not exported yet.
        for i in 0..self.slots.len() {
            if self.slots[i].current.is_some() {
                continue;
            }
            let found = match resolve(&self.slots[i].spec, devices) {
                Ok(f) => f,
                Err(e) => {
                    if strict {
                        return Err(e);
                    }
                    let slot = &mut self.slots[i];
                    if !slot.announced {
                        tracing::warn!("{}: {e:#}", slot.spec);
                        slot.announced = true;
                    }
                    continue;
                }
            };
            let Some(entry) = found else {
                let slot = &mut self.slots[i];
                if !slot.announced {
                    tracing::info!(
                        "{} is not connected; waiting for it to be plugged in",
                        slot.spec
                    );
                    slot.announced = true;
                }
                continue;
            };
            let taken: HashSet<String> =
                registry.list().into_iter().map(|s| s.info.busid).collect();
            let slot = &mut self.slots[i];
            slot.announced = false;
            if entry.is_hub() {
                let msg = format!(
                    "{} is a USB hub; export the devices behind it instead",
                    entry.busid
                );
                if strict {
                    bail!(msg);
                }
                if slot.failed != Some((entry.busnum, entry.devnum)) {
                    tracing::warn!("{msg}");
                    slot.failed = Some((entry.busnum, entry.devnum));
                }
                continue;
            }
            let export_busid = match &slot.sticky {
                Some(b) if !taken.contains(b) => b.clone(),
                _ => entry.busid.clone(),
            };
            match open(entry, &export_busid) {
                Ok(device) => {
                    if let Err(e) = registry.add(device) {
                        let msg = format!("cannot export {export_busid}: {e}");
                        if strict {
                            bail!(msg);
                        }
                        if slot.failed != Some((entry.busnum, entry.devnum)) {
                            tracing::warn!("{msg}");
                            slot.failed = Some((entry.busnum, entry.devnum));
                        }
                        continue;
                    }
                    slot.sticky.get_or_insert_with(|| export_busid.clone());
                    slot.failed = None;
                    slot.current = Some(Current {
                        export_busid: export_busid.clone(),
                        sys_busid: entry.busid.clone(),
                        busnum: entry.busnum,
                        devnum: entry.devnum,
                    });
                    changes.push(Change::Added {
                        busid: export_busid,
                    });
                }
                Err(e) => {
                    let mut msg = format!("cannot open {} ({}): {e}", entry.path, entry.label());
                    if e.kind() == io::ErrorKind::PermissionDenied {
                        msg += &format!("\n{}", udev_hint(entry.vendor_id, entry.product_id));
                    }
                    if strict {
                        bail!(msg);
                    }
                    if slot.failed != Some((entry.busnum, entry.devnum)) {
                        tracing::warn!("{msg}");
                        slot.failed = Some((entry.busnum, entry.devnum));
                    }
                }
            }
        }
        Ok(changes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vt_server::sim::EchoDevice;

    fn entry(busid: &str, bus: u32, dev: u32, vid: u16, pid: u16) -> LinuxUsbEntry {
        LinuxUsbEntry {
            busid: busid.into(),
            busnum: bus,
            devnum: dev,
            vendor_id: vid,
            product_id: pid,
            device_class: 0,
            manufacturer: None,
            product: Some("Test".into()),
            serial: None,
            path: format!("/dev/bus/usb/{bus:03}/{dev:03}"),
        }
    }

    fn echo_opener(
        opened: &mut Vec<String>,
    ) -> impl FnMut(&LinuxUsbEntry, &str) -> io::Result<Arc<dyn UsbDevice>> + '_ {
        move |_e, busid| {
            opened.push(busid.to_owned());
            Ok(Arc::new(EchoDevice::new(busid)))
        }
    }

    fn exported(registry: &Registry) -> Vec<String> {
        registry.list().into_iter().map(|s| s.info.busid).collect()
    }

    #[test]
    fn parses_specs() {
        let devices = [entry("1-2", 1, 5, 0x045e, 0x02fe)];
        assert_eq!(
            parse_spec("045e:02fe", &devices).unwrap(),
            Spec::VidPid(0x045e, 0x02fe)
        );
        assert_eq!(
            parse_spec("3-1.4", &[]).unwrap(),
            Spec::Busid("3-1.4".into())
        );
        assert_eq!(
            parse_spec("/dev/bus/usb/001/005", &devices).unwrap(),
            Spec::Busid("1-2".into())
        );
        assert!(parse_spec("/dev/bus/usb/001/006", &devices).is_err());
        assert!(parse_spec("zzzz:02fe", &devices).is_err());
        assert!(parse_spec("hello", &devices).is_err());
        assert!(parse_spec("1-", &devices).is_err());
        assert!(parse_spec("1-2..3", &devices).is_err());
    }

    #[test]
    fn resolve_finds_ambiguity_and_absence() {
        let devices = [
            entry("1-2", 1, 5, 0x045e, 0x02fe),
            entry("1-3", 1, 6, 0x045e, 0x02fe),
            entry("1-4", 1, 7, 0x1209, 0x0001),
        ];
        assert!(resolve(&Spec::VidPid(0x045e, 0x02fe), &devices).is_err());
        assert_eq!(
            resolve(&Spec::VidPid(0x1209, 0x0001), &devices)
                .unwrap()
                .unwrap()
                .busid,
            "1-4"
        );
        assert!(
            resolve(&Spec::VidPid(0xdead, 0xbeef), &devices)
                .unwrap()
                .is_none()
        );
        assert!(
            resolve(&Spec::Busid("9-9".into()), &devices)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn hint_does_not_use_plugdev() {
        let h = udev_hint(0x045e, 0x02fe);
        assert!(!h.contains("plugdev"), "{h}");
        assert!(h.contains("GROUP=\"virtualthere\""));
        assert!(h.contains("TAG+=\"uaccess\""));
        assert!(h.contains("045e") && h.contains("02fe"));
    }

    #[tokio::test]
    async fn absent_at_start_then_plugged_unplugged_replugged() {
        let registry = Registry::new();
        let mut ex = Exporter::new(vec![Spec::VidPid(0x045e, 0x02fe)]);
        let mut opened = Vec::new();

        // Not connected at start: the server keeps going, nothing is exported.
        let c = ex
            .reconcile(&registry, &[], &mut echo_opener(&mut opened), true)
            .unwrap();
        assert!(c.is_empty() && exported(&registry).is_empty());

        // Plugged in.
        let dev = [entry("1-2", 1, 5, 0x045e, 0x02fe)];
        let c = ex
            .reconcile(&registry, &dev, &mut echo_opener(&mut opened), false)
            .unwrap();
        assert_eq!(
            c,
            vec![Change::Added {
                busid: "1-2".into()
            }]
        );
        assert_eq!(exported(&registry), ["1-2"]);

        // Steady state: no churn.
        let c = ex
            .reconcile(&registry, &dev, &mut echo_opener(&mut opened), false)
            .unwrap();
        assert!(c.is_empty());
        assert_eq!(opened.len(), 1);

        // Unplugged.
        let c = ex
            .reconcile(&registry, &[], &mut echo_opener(&mut opened), false)
            .unwrap();
        assert_eq!(
            c,
            vec![Change::Removed {
                busid: "1-2".into()
            }]
        );
        assert!(exported(&registry).is_empty());

        // Replugged into the same port: same busid.
        let dev = [entry("1-2", 1, 9, 0x045e, 0x02fe)];
        ex.reconcile(&registry, &dev, &mut echo_opener(&mut opened), false)
            .unwrap();
        assert_eq!(exported(&registry), ["1-2"]);
    }

    #[tokio::test]
    async fn vidpid_busid_is_sticky_across_ports() {
        let registry = Registry::new();
        let mut ex = Exporter::new(vec![Spec::VidPid(0x045e, 0x02fe)]);
        let mut opened = Vec::new();
        ex.reconcile(
            &registry,
            &[entry("1-2", 1, 5, 0x045e, 0x02fe)],
            &mut echo_opener(&mut opened),
            true,
        )
        .unwrap();
        ex.reconcile(&registry, &[], &mut echo_opener(&mut opened), false)
            .unwrap();
        // Back in another port: still exported as 1-2, the busid clients already know.
        ex.reconcile(
            &registry,
            &[entry("1-4", 1, 11, 0x045e, 0x02fe)],
            &mut echo_opener(&mut opened),
            false,
        )
        .unwrap();
        assert_eq!(exported(&registry), ["1-2"]);
    }

    #[tokio::test]
    async fn quick_replug_with_new_device_number_reexports() {
        let registry = Registry::new();
        let mut ex = Exporter::new(vec![Spec::Busid("1-2".into())]);
        let mut opened = Vec::new();
        ex.reconcile(
            &registry,
            &[entry("1-2", 1, 5, 0x1209, 1)],
            &mut echo_opener(&mut opened),
            true,
        )
        .unwrap();
        // Same port and ids, but the kernel assigned a new device number between two scans.
        let c = ex
            .reconcile(
                &registry,
                &[entry("1-2", 1, 6, 0x1209, 1)],
                &mut echo_opener(&mut opened),
                false,
            )
            .unwrap();
        assert_eq!(
            c,
            vec![
                Change::Removed {
                    busid: "1-2".into()
                },
                Change::Added {
                    busid: "1-2".into()
                }
            ]
        );
        assert_eq!(opened.len(), 2);
    }

    #[tokio::test]
    async fn permission_errors_are_fatal_only_at_start() {
        let registry = Registry::new();
        let dev = [entry("1-2", 1, 5, 0x045e, 0x02fe)];
        let mut deny = |_: &LinuxUsbEntry, _: &str| -> io::Result<Arc<dyn UsbDevice>> {
            Err(io::Error::from(io::ErrorKind::PermissionDenied))
        };
        let mut ex = Exporter::new(vec![Spec::VidPid(0x045e, 0x02fe)]);
        let e = ex
            .reconcile(&registry, &dev, &mut deny, true)
            .unwrap_err()
            .to_string();
        assert!(e.contains("udevadm") && !e.contains("plugdev"), "{e}");
        // Later passes only warn, and retry on the next scan once permissions are fixed.
        assert!(
            ex.reconcile(&registry, &dev, &mut deny, false)
                .unwrap()
                .is_empty()
        );
        let mut opened = Vec::new();
        let c = ex
            .reconcile(&registry, &dev, &mut echo_opener(&mut opened), false)
            .unwrap();
        assert_eq!(
            c,
            vec![Change::Added {
                busid: "1-2".into()
            }]
        );
    }

    #[tokio::test]
    async fn hubs_are_refused_and_ambiguity_is_not_fatal_later() {
        let registry = Registry::new();
        let mut hub = entry("1-1", 1, 2, 0x05e3, 0x0610);
        hub.device_class = 9;
        let mut ex = Exporter::new(vec![Spec::Busid("1-1".into())]);
        let mut opened = Vec::new();
        assert!(
            ex.reconcile(
                &registry,
                std::slice::from_ref(&hub),
                &mut echo_opener(&mut opened),
                true
            )
            .is_err()
        );
        assert!(opened.is_empty());

        let two = [entry("1-2", 1, 5, 1, 2), entry("1-3", 1, 6, 1, 2)];
        let mut ex = Exporter::new(vec![Spec::VidPid(1, 2)]);
        assert!(
            ex.reconcile(&registry, &two, &mut echo_opener(&mut opened), true)
                .is_err()
        );
        assert!(
            ex.reconcile(&registry, &two, &mut echo_opener(&mut opened), false)
                .unwrap()
                .is_empty()
        );
        // One of them goes away: now it is unambiguous and gets exported.
        let c = ex
            .reconcile(&registry, &two[..1], &mut echo_opener(&mut opened), false)
            .unwrap();
        assert_eq!(
            c,
            vec![Change::Added {
                busid: "1-2".into()
            }]
        );
    }

    #[tokio::test]
    async fn two_specs_never_collide_on_a_busid() {
        let registry = Registry::new();
        let mut ex = Exporter::new(vec![Spec::VidPid(1, 2), Spec::VidPid(3, 4)]);
        let mut opened = Vec::new();
        ex.reconcile(
            &registry,
            &[entry("1-2", 1, 5, 1, 2), entry("1-3", 1, 6, 3, 4)],
            &mut echo_opener(&mut opened),
            true,
        )
        .unwrap();
        // Unplug both, plug the second device into the first one's old port and the first away.
        ex.reconcile(&registry, &[], &mut echo_opener(&mut opened), false)
            .unwrap();
        ex.reconcile(
            &registry,
            &[entry("1-2", 1, 8, 3, 4), entry("1-5", 1, 9, 1, 2)],
            &mut echo_opener(&mut opened),
            false,
        )
        .unwrap();
        let mut got = exported(&registry);
        got.sort();
        assert_eq!(got.len(), 2, "{got:?}");
        assert_eq!(got.iter().collect::<HashSet<_>>().len(), 2);
    }
}
