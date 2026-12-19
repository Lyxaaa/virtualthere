//! Shared pieces of the `virtualthere` and `virtualthere-server` binaries.

pub mod doctor;
pub mod export;
pub mod lsusb;
pub mod probe;
pub mod vhci;
pub mod watch;

use anyhow::{Context, Result};

/// Default USB/IP port.
pub const DEFAULT_PORT: u16 = 3240;

/// Turn `HOST`, `HOST:PORT`, `[v6]:PORT` or a bare IPv6 address into something connectable,
/// defaulting the port to 3240.
pub fn normalize_remote(remote: &str) -> String {
    let remote = remote.trim();
    if remote.starts_with('[') {
        return if remote.contains("]:") {
            remote.to_owned()
        } else {
            format!("{remote}:{DEFAULT_PORT}")
        };
    }
    match remote.matches(':').count() {
        0 => format!("{remote}:{DEFAULT_PORT}"),
        1 => remote.to_owned(),
        _ => format!("[{remote}]:{DEFAULT_PORT}"),
    }
}

/// Install the tracing subscriber used by both binaries (`RUST_LOG` overrides `default_filter`).
pub fn init_tracing(default_filter: &str) {
    use tracing_subscriber::EnvFilter;
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default_filter));
    // Plain text unless a human is watching, so container logs stay greppable.
    let ansi = std::io::IsTerminal::is_terminal(&std::io::stdout());
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false)
        .with_ansi(ansi)
        .init();
}

/// Connect with a clear error message.
pub async fn connect(remote: &str) -> Result<tokio::net::TcpStream> {
    let addr = normalize_remote(remote);
    let stream = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        tokio::net::TcpStream::connect(&addr),
    )
    .await
    .with_context(|| format!("timed out connecting to {addr}"))?
    .with_context(|| format!("cannot connect to {addr}"))?;
    stream.set_nodelay(true)?;
    Ok(stream)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_normalisation() {
        assert_eq!(normalize_remote("server"), "server:3240");
        assert_eq!(normalize_remote("server:1234"), "server:1234");
        assert_eq!(normalize_remote("10.0.0.2"), "10.0.0.2:3240");
        assert_eq!(normalize_remote("::1"), "[::1]:3240");
        assert_eq!(normalize_remote("[::1]"), "[::1]:3240");
        assert_eq!(normalize_remote("[::1]:99"), "[::1]:99");
    }
}
