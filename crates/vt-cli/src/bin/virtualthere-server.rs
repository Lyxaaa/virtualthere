//! `virtualthere-server`: export USB devices over USB/IP.

use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::{Context, Result};
use clap::{Parser, ValueEnum};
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

/// BACKEND HOOK: real USB backends get registered here.
///
/// Later work adds, for example, a Linux usbfs backend (`vt-backend-nusb`): enumerate the
/// physical devices the user asked to share and call `registry.add(Arc::new(backend_device))` for
/// each one, then watch for hotplug and call `registry.remove(busid)` on unplug. Intentionally
/// empty for now: only simulated devices are exported.
fn add_real_backends(_registry: &Registry) -> Result<()> {
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    vt_cli::init_tracing("info");
    let args = Args::parse();

    let server = Server::new(ServerConfig {
        listen: args.listen,
        allow: args.allow,
    });
    let registry = server.registry();
    add_sims(&registry, &args.sim)?;
    add_real_backends(&registry)?;
    if registry.list().is_empty() {
        tracing::warn!(
            "no devices exported; pass --sim echo|gamepad|cdc-acm|xbox360 to export simulated devices"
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
