//! `virtualthere`: userspace USB/IP client tool.

use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use vt_cli::probe::{self, TestKind};
use vt_cli::{lsusb, normalize_remote, vhci};

#[derive(Parser)]
#[command(version, about = "VirtualThere USB/IP client")]
struct Args {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// List the devices a server exports.
    List {
        /// Server, HOST or HOST:PORT (default port 3240).
        #[arg(short, long)]
        remote: String,
    },
    /// Import a device in userspace, print its descriptors and run a self test.
    Probe {
        #[arg(short, long)]
        remote: String,
        #[arg(short, long)]
        busid: String,
        /// Which test to run. `auto` recognises VirtualThere's simulated devices by serial number
        /// and does nothing for other devices.
        #[arg(long, value_enum, default_value = "auto")]
        test: TestKind,
        /// Input reports to read in the gamepad test.
        #[arg(long, default_value_t = 100)]
        reports: usize,
        /// Rumble round trips in the gamepad test.
        #[arg(long, default_value_t = 20)]
        rumbles: usize,
    },
    /// Linux only: import a device and attach it to vhci_hcd (needs root and the vhci-hcd module).
    Attach {
        #[arg(short, long)]
        remote: String,
        #[arg(short, long)]
        busid: String,
    },
    /// Linux only: detach a vhci_hcd port.
    Detach {
        #[arg(short, long)]
        port: u32,
    },
}

async fn run(args: Args) -> Result<()> {
    match args.command {
        Cmd::List { remote } => {
            let mut stream = vt_cli::connect(&remote).await?;
            let devices = vt_client::list_devices_on(&mut stream)
                .await
                .context("DEVLIST failed")?;
            println!("Exportable USB devices");
            println!("======================");
            println!(" - {}", normalize_remote(&remote));
            for d in &devices {
                let r = &d.device;
                println!("{:>11}: {:04x}:{:04x}", r.busid, r.vendor_id, r.product_id);
                println!("            : {}", r.path);
                println!(
                    "            : ({}) ({:02x}/{:02x}/{:02x})",
                    lsusb::class_name(r.device_class),
                    r.device_class,
                    r.device_subclass,
                    r.device_protocol
                );
                for (i, itf) in d.interfaces.iter().enumerate() {
                    println!(
                        "            :{:>3} - {} ({:02x}/{:02x}/{:02x})",
                        i,
                        lsusb::class_name(itf.class),
                        itf.class,
                        itf.subclass,
                        itf.protocol
                    );
                }
                println!();
            }
            if devices.is_empty() {
                println!("(no devices exported)");
            }
            Ok(())
        }
        Cmd::Probe {
            remote,
            busid,
            test,
            reports,
            rumbles,
        } => {
            let stream = vt_cli::connect(&remote).await?;
            let dev = vt_client::Device::import_over(stream, &busid)
                .await
                .with_context(|| format!("cannot import {busid} from {remote}"))?;
            println!("imported {busid} from {}", normalize_remote(&remote));
            let (text, _cfg) = lsusb::describe(&dev).await.context("enumeration failed")?;
            print!("{text}");
            let kind = if test == TestKind::Auto {
                probe::detect(&dev).await?
            } else {
                test
            };
            match kind {
                TestKind::Echo => probe::echo(&dev).await?,
                TestKind::Gamepad => probe::gamepad(&dev, reports, rumbles).await?,
                TestKind::None | TestKind::Auto => {
                    println!("no self test applies to this device; enumeration only");
                }
            }
            println!("PROBE OK ({busid})");
            Ok(())
        }
        Cmd::Attach { remote, busid } => {
            if !cfg!(target_os = "linux") {
                bail!(
                    "attach is only available on Linux (vhci_hcd); use `probe` for a userspace test"
                );
            }
            let port = vhci::attach(&remote, &busid).await?;
            println!(
                "attached {busid} from {} on vhci port {port}",
                normalize_remote(&remote)
            );
            Ok(())
        }
        Cmd::Detach { port } => {
            if !cfg!(target_os = "linux") {
                bail!("detach is only available on Linux (vhci_hcd)");
            }
            vhci::detach(port)?;
            println!("detached port {port}");
            Ok(())
        }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    vt_cli::init_tracing("warn");
    match run(Args::parse()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}
