//! `virtualthere-server`: export USB devices over USB/IP.

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use clap::{Parser, ValueEnum};
use vt_backend_usbfs::{LinuxUsbEntry, UsbfsDevice, list_linux_devices, parse_usbfs_path};
use vt_server::sim::{CdcAcmDevice, EchoDevice, GamepadDevice, Xbox360Device};
use vt_server::{Registry, Server, ServerConfig, ServerEvent};

#[derive(Parser)]
#[command(version, about = "VirtualThere USB/IP server")]
struct Args {
    /// Address to listen on.
    #[arg(long, default_value = "0.0.0.0:3240")]
    listen: SocketAddr,
    /// Only accept clients from this network (repeatable), e.g. 192.168.1.0/24.
    #[arg(long = "allow", value_name = "CIDR")]
    allow: Vec<String>,
    /// Export a simulated device (repeatable): `echo`, `gamepad`, `cdc-acm` or `xbox360`. They get busids 1-1, 1-2, ...
    /// in the order given.
    #[arg(long = "sim", value_enum, value_name = "KIND")]
    sim: Vec<SimKind>,
    /// Export a real USB device through Linux usbfs (repeatable). SPEC is a sysfs busid
    /// (`1-2`, `3-1.4`), a `VID:PID` pair in hex (`045e:02fe`) or a `/dev/bus/usb/BBB/DDD` path.
    /// No root needed when a udev rule gives this user read/write access to the device node.
    #[arg(long = "usb", value_name = "SPEC")]
    usb: Vec<String>,
    /// List the local USB devices that `--usb` can export, then exit.
    #[arg(long)]
    list_usb: bool,
}

#[derive(Clone, Copy, ValueEnum)]
enum SimKind {
    Echo,
    Gamepad,
    CdcAcm,
    Xbox360,
}

fn add_sims(registry: &Registry, sims: &[SimKind]) -> Result<()> {
    for (i, kind) in sims.iter().enumerate() {
        let busid = format!("1-{}", i + 1);
        let device: Arc<dyn vt_usb::UsbDevice> = match kind {
            SimKind::Echo => Arc::new(EchoDevice::new(&busid)),
            SimKind::Gamepad => Arc::new(GamepadDevice::new(&busid)),
            SimKind::CdcAcm => Arc::new(CdcAcmDevice::new(&busid)),
            SimKind::Xbox360 => Arc::new(Xbox360Device::new(&busid)),
        };
        registry
            .add(device)
            .with_context(|| format!("cannot export simulated device {busid}"))?;
    }
    Ok(())
}

/// Resolve one `--usb` SPEC to the local device it names.
fn resolve_usb(spec: &str, devices: &[LinuxUsbEntry]) -> Result<LinuxUsbEntry> {
    if spec.starts_with('/') {
        let (bus, dev) = parse_usbfs_path(Path::new(spec))
            .with_context(|| format!("{spec} is not a /dev/bus/usb/BBB/DDD path"))?;
        return devices
            .iter()
            .find(|e| e.busnum == bus && e.devnum == dev)
            .cloned()
            .with_context(|| format!("no USB device at {spec}"));
    }
    if let Some((v, p)) = spec.split_once(':') {
        let vid = u16::from_str_radix(v, 16).with_context(|| format!("bad vendor id in {spec}"))?;
        let pid =
            u16::from_str_radix(p, 16).with_context(|| format!("bad product id in {spec}"))?;
        let mut found = devices
            .iter()
            .filter(|e| e.vendor_id == vid && e.product_id == pid);
        let first = found
            .next()
            .with_context(|| format!("no USB device {vid:04x}:{pid:04x} connected"))?;
        if found.next().is_some() {
            bail!("several {vid:04x}:{pid:04x} devices are connected; pick one by busid");
        }
        return Ok(first.clone());
    }
    devices
        .iter()
        .find(|e| e.busid == spec)
        .cloned()
        .with_context(|| format!("no USB device with busid {spec} (try --list-usb)"))
}

/// Export the real devices named by `--usb` through the usbfs backend.
fn add_real_backends(registry: &Registry, specs: &[String]) -> Result<()> {
    if specs.is_empty() {
        return Ok(());
    }
    let devices = list_linux_devices();
    for spec in specs {
        let entry = resolve_usb(spec, &devices)?;
        if entry.is_hub() {
            bail!(
                "{} is a USB hub; export the devices behind it instead",
                entry.busid
            );
        }
        let device = UsbfsDevice::open_path_as(&entry.path, &entry.busid, entry.label())
            .with_context(|| {
                format!(
                    "cannot open {} ({}). Without root, add a udev rule such as\n  \
                     SUBSYSTEM==\"usb\", ATTR{{idVendor}}==\"{:04x}\", ATTR{{idProduct}}==\"{:04x}\", MODE=\"0660\", GROUP=\"plugdev\"\n\
                     and make sure this user is in that group",
                    entry.path,
                    entry.label(),
                    entry.vendor_id,
                    entry.product_id
                )
            })?;
        registry
            .add(Arc::new(device))
            .with_context(|| format!("cannot export {}", entry.busid))?;
    }
    Ok(())
}

fn print_local_devices() {
    let devices = list_linux_devices();
    if devices.is_empty() {
        println!("no USB devices found in /sys/bus/usb/devices");
    }
    for e in devices {
        let access = if std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&e.path)
            .is_ok()
        {
            "ok"
        } else {
            "no access"
        };
        let kind = if e.is_hub() { " [hub]" } else { "" };
        println!(
            "{:<10} {:04x}:{:04x}  {:<9} {}{}",
            e.busid,
            e.vendor_id,
            e.product_id,
            access,
            e.label(),
            kind
        );
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    vt_cli::init_tracing("info");
    let args = Args::parse();
    if args.list_usb {
        print_local_devices();
        return Ok(());
    }

    let server = Server::new(ServerConfig {
        listen: args.listen,
        allow: args.allow,
    });
    let registry = server.registry();
    add_sims(&registry, &args.sim)?;
    add_real_backends(&registry, &args.usb)?;
    if registry.list().is_empty() {
        tracing::warn!(
            "no devices exported; pass --usb SPEC to export a real device or --sim echo|gamepad|cdc-acm|xbox360 for a simulated one"
        );
    }

    let mut events = registry.subscribe();
    tokio::spawn(async move {
        loop {
            match events.recv().await {
                Ok(ServerEvent::Listening(a)) => tracing::info!("listening on {a}"),
                Ok(ServerEvent::DeviceAdded(d)) => {
                    tracing::info!(
                        "exporting {} {:04x}:{:04x} ({})",
                        d.busid,
                        d.vendor_id,
                        d.product_id,
                        d.label
                    )
                }
                Ok(ServerEvent::DeviceRemoved { busid }) => {
                    tracing::info!("device {busid} removed")
                }
                Ok(ServerEvent::Attached { busid, client }) => {
                    tracing::info!("{busid} attached by {client}")
                }
                Ok(ServerEvent::Detached { busid, client }) => {
                    tracing::info!("{busid} detached from {client}")
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    tracing::warn!("{n} events dropped")
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    });

    tokio::select! {
        r = server.run() => r,
        _ = tokio::signal::ctrl_c() => {
            tracing::info!("shutting down");
            Ok(())
        }
    }
}
