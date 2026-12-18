//! USB/IP v1.1.1 wire codec.
//!
//! Two phases share one TCP connection:
//! - the **management phase** ([`mgmt`]): `OP_REQ/REP_DEVLIST` and `OP_REQ/REP_IMPORT`, framed by an
//!   8-byte header, and
//! - the **URB phase** ([`urb`]): `CMD_SUBMIT`, `RET_SUBMIT`, `CMD_UNLINK`, `RET_UNLINK`, each with
//!   a 48-byte header followed by optional payload and ISO descriptors.
//!
//! Everything is big-endian except the 8-byte USB setup packet, which is passed through as raw bytes.
//! Every length that comes off the wire is bounded before any allocation
//! ([`MAX_TRANSFER_BUFFER`], [`MAX_ISO_PACKETS`], [`MAX_DEVLIST_DEVICES`]), so a hostile peer can
//! make a reader fail but not panic or exhaust memory with a single header.
//!
//! The async readers use exact reads and therefore tolerate arbitrary TCP fragmentation. The
//! `encode_*` functions build one contiguous buffer per message so the caller can send it with a
//! single `write_all` (important with `TCP_NODELAY`).

mod error;
pub mod mgmt;
pub mod urb;

pub use error::{ProtoError, Result};

/// Protocol version carried in every management header (v1.1.1).
pub const USBIP_VERSION: u16 = 0x0111;
/// Largest transfer buffer accepted or produced (16 MiB).
pub const MAX_TRANSFER_BUFFER: usize = 16 * 1024 * 1024;
/// Largest number of isochronous packet descriptors in one URB.
pub const MAX_ISO_PACKETS: usize = 1024;
/// Largest device count accepted in a DEVLIST reply.
pub const MAX_DEVLIST_DEVICES: usize = 4096;
/// Largest USB endpoint number.
pub const MAX_ENDPOINT: u8 = 15;

use tokio::io::{AsyncRead, AsyncReadExt};

/// Read exactly `N` bytes.
pub(crate) async fn read_array<R: AsyncRead + Unpin, const N: usize>(r: &mut R) -> Result<[u8; N]> {
    let mut buf = [0u8; N];
    r.read_exact(&mut buf).await?;
    Ok(buf)
}

/// Read exactly `len` bytes without trusting `len` for an upfront allocation: the buffer grows as
/// data actually arrives, so a header that claims 16 MiB costs nothing until the bytes show up.
pub(crate) async fn read_vec<R: AsyncRead + Unpin>(r: &mut R, len: usize) -> Result<Vec<u8>> {
    let mut v = Vec::with_capacity(len.min(64 * 1024));
    let n = r.take(len as u64).read_to_end(&mut v).await?;
    if n != len {
        return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof).into());
    }
    Ok(v)
}

pub(crate) fn be32(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

pub(crate) fn be32i(b: &[u8], at: usize) -> i32 {
    be32(b, at) as i32
}

pub(crate) fn be16(b: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([b[at], b[at + 1]])
}

/// NUL-terminated (or full-width) fixed field to string; non-UTF-8 bytes are replaced.
pub(crate) fn cstr(b: &[u8]) -> String {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..end]).into_owned()
}

/// Write `s` into `out` as a NUL-padded field of `width` bytes, keeping the last byte NUL.
pub(crate) fn put_cstr(out: &mut Vec<u8>, s: &str, width: usize) {
    let bytes = s.as_bytes();
    let n = bytes.len().min(width - 1);
    out.extend_from_slice(&bytes[..n]);
    out.resize(out.len() + (width - n), 0);
}
