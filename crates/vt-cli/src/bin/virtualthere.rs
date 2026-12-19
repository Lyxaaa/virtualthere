//! `virtualthere`: userspace USB/IP client tool.

use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use vt_cli::doctor::{self, Role};
use vt_cli::probe::{self, TestKind};
use vt_cli::watch::{self, WatchConfig};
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
    /// Linux only: attach a device and keep it attached: reattach (1 s, doubling up to 30 s,
    /// forever) after a server restart, network loss or a replug on the server. SIGTERM or
    /// SIGINT detaches it and exits 0. Needs root and vhci-hcd (loaded with modprobe if missing).
    Watch {
        #[arg(short, long)]
        remote: String,
        #[arg(short, long)]
        busid: String,
        /// First retry delay in seconds (doubles up to --max-backoff).
        #[arg(long, value_name = "SECS", default_value_t = 1)]
        min_backoff: u64,
        /// Longest retry delay in seconds.
        #[arg(long, value_name = "SECS", default_value_t = 30)]
        max_backoff: u64,
    },
    /// Check this machine for what USB/IP needs (vhci-hcd, permissions, drivers for an attached
    /// Xbox Wireless Adapter, firewall) and say how to fix each problem. Never needs root.
    Doctor {
        /// Which side to check: the machine that attaches devices, the one that exports them, or both.
        #[arg(long, value_enum, default_value = "both")]
        role: DoctorRole,
        /// Also check that this server answers.
        #[arg(short, long)]
        remote: Option<String>,
    },
    /// Linux only: detach a vhci_hcd port.
    Detach {
        #[arg(short, long)]
        port: u32,
    },
}

#[derive(Clone, Copy, clap::ValueEnum)]
enum DoctorRole {
    Client,
    Server,
    Both,
}

/// Resolves on SIGTERM or SIGINT.
async fn termination() {
    use tokio::signal::unix::{SignalKind, signal};
    let (Ok(mut term), Ok(mut int)) = (
        signal(SignalKind::terminate()),
        signal(SignalKind::interrupt()),
    ) else {
        return std::future::pending().await;
    };
    tokio::select! {
        _ = term.recv() => {}
        _ = int.recv() => {}
    }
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
        Cmd::Watch {
            remote,
            busid,
            min_backoff,
            max_backoff,
        } => {
            if !cfg!(target_os = "linux") {
                bail!("watch is only available on Linux (vhci_hcd)");
            }
            let mut cfg = WatchConfig::new(remote, busid);
            cfg.backoff_min = Duration::from_secs(min_backoff.max(1));
            cfg.backoff_max = Duration::from_secs(max_backoff.max(min_backoff.max(1)));
            watch::run(cfg, termination()).await
        }
        Cmd::Doctor { role, remote } => {
            let role = match role {
                DoctorRole::Client => Role::Client,
                DoctorRole::Server => Role::Server,
                DoctorRole::Both => Role::Both,
            };
            let mut findings = doctor::run(&doctor::Env::real(), role);
            if let Some(remote) = remote {
                let result = async {
                    let mut stream = vt_cli::connect(&remote)
                        .await
                        .map_err(|e| format!("{e:#}"))?;
                    vt_client::list_devices_on(&mut stream)
                        .await
                        .map(|d| d.len())
                        .map_err(|e| format!("{e:#}"))
                }
                .await;
                findings.push(doctor::remote_finding(&remote, result));
            }
            print!("{}", doctor::render(&findings));
            if doctor::has_failures(&findings) {
                bail!("doctor found problems (see above)");
            }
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
    let args = Args::parse();
    // `watch` runs unattended under systemd: its attach/reattach log lines are the point.
    vt_cli::init_tracing(if matches!(args.command, Cmd::Watch { .. }) {
        "info"
    } else {
        "warn"
    });
    match run(args).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e:#}");
            ExitCode::FAILURE
        }
    }
}
