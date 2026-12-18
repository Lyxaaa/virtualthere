//! URB phase: `CMD_SUBMIT`, `RET_SUBMIT`, `CMD_UNLINK`, `RET_UNLINK` and ISO descriptors.

use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};

use crate::{
    MAX_ENDPOINT, MAX_ISO_PACKETS, MAX_TRANSFER_BUFFER, ProtoError, Result, be32, be32i,
    read_array, read_vec,
};

pub const CMD_SUBMIT: u32 = 0x0000_0001;
pub const CMD_UNLINK: u32 = 0x0000_0002;
pub const RET_SUBMIT: u32 = 0x0000_0003;
pub const RET_UNLINK: u32 = 0x0000_0004;

/// Every URB-phase header is exactly this long.
pub const URB_HEADER_LEN: usize = 48;
/// Size of one ISO packet descriptor on the wire.
pub const ISO_DESCRIPTOR_LEN: usize = 16;

/// Transfer direction in a URB header (`USBIP_DIR_OUT = 0`, `USBIP_DIR_IN = 1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Direction {
    Out,
    In,
}

impl Direction {
    fn to_wire(self) -> u32 {
        match self {
            Direction::Out => 0,
            Direction::In => 1,
        }
    }
    fn from_wire(v: u32) -> Result<Self> {
        match v {
            0 => Ok(Direction::Out),
            1 => Ok(Direction::In),
            _ => Err(ProtoError::Invalid("direction")),
        }
    }
}

/// One isochronous packet descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct IsoDescriptor {
    pub offset: u32,
    pub length: u32,
    pub actual_length: u32,
    pub status: i32,
}

/// `CMD_SUBMIT`. `data` is the OUT payload (empty for IN); `iso` is empty for non-ISO transfers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CmdSubmit {
    pub seqnum: u32,
    pub devid: u32,
    pub direction: Direction,
    pub ep: u8,
    pub transfer_flags: u32,
    /// For IN: bytes requested. For OUT: must equal `data.len()`.
    pub transfer_buffer_length: u32,
    pub start_frame: i32,
    pub interval: i32,
    pub setup: [u8; 8],
    pub data: Vec<u8>,
    pub iso: Vec<IsoDescriptor>,
}

/// `CMD_UNLINK`: cancel the URB submitted as `unlink_seqnum`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CmdUnlink {
    pub seqnum: u32,
    pub devid: u32,
    pub direction: Direction,
    pub ep: u8,
    pub unlink_seqnum: u32,
}

/// A command sent by the client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Submit(CmdSubmit),
    Unlink(CmdUnlink),
}

/// `RET_SUBMIT`. `data` is the IN payload (`actual_length` bytes; for ISO it is the compacted form
/// without padding between packets). Empty for OUT.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RetSubmit {
    pub seqnum: u32,
    pub status: i32,
    pub actual_length: u32,
    pub start_frame: i32,
    pub error_count: i32,
    pub data: Vec<u8>,
    pub iso: Vec<IsoDescriptor>,
}

/// `RET_UNLINK`: status `-ECONNRESET` (-104) when the URB was still pending and got cancelled
/// (no `RET_SUBMIT` follows for it), 0 when it had already completed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetUnlink {
    pub seqnum: u32,
    pub status: i32,
}

/// A reply sent by the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    Submit(RetSubmit),
    Unlink(RetUnlink),
}

fn check_buffer(len: usize) -> Result<()> {
    if len > MAX_TRANSFER_BUFFER {
        return Err(ProtoError::TooLarge {
            what: "transfer buffer",
            value: len as u64,
            max: MAX_TRANSFER_BUFFER as u64,
        });
    }
    Ok(())
}

fn check_iso_count(n: usize) -> Result<()> {
    if n > MAX_ISO_PACKETS {
        return Err(ProtoError::TooLarge {
            what: "iso packet count",
            value: n as u64,
            max: MAX_ISO_PACKETS as u64,
        });
    }
    Ok(())
}

fn put_base(out: &mut Vec<u8>, command: u32, seqnum: u32, devid: u32, dir: u32, ep: u32) {
    for v in [command, seqnum, devid, dir, ep] {
        out.extend_from_slice(&v.to_be_bytes());
    }
}

fn put_iso(out: &mut Vec<u8>, iso: &[IsoDescriptor]) {
    for d in iso {
        out.extend_from_slice(&d.offset.to_be_bytes());
        out.extend_from_slice(&d.length.to_be_bytes());
        out.extend_from_slice(&d.actual_length.to_be_bytes());
        out.extend_from_slice(&d.status.to_be_bytes());
    }
}

/// `number_of_packets` as it goes on the wire: -1 for non-ISO transfers.
fn wire_packets(iso: &[IsoDescriptor]) -> i32 {
    if iso.is_empty() { -1 } else { iso.len() as i32 }
}

fn read_iso_descriptors(raw: &[u8]) -> Vec<IsoDescriptor> {
    raw.as_chunks::<ISO_DESCRIPTOR_LEN>()
        .0
        .iter()
        .map(|c| IsoDescriptor {
            offset: be32(c, 0),
            length: be32(c, 4),
            actual_length: be32(c, 8),
            status: be32i(c, 12),
        })
        .collect()
}

/// Encode a client command. Fails if it violates the protocol bounds.
pub fn encode_command(cmd: &Command) -> Result<Vec<u8>> {
    match cmd {
        Command::Submit(s) => {
            check_buffer(s.transfer_buffer_length as usize)?;
            check_iso_count(s.iso.len())?;
            if s.ep > MAX_ENDPOINT {
                return Err(ProtoError::Invalid("endpoint"));
            }
            if s.direction == Direction::Out && s.data.len() != s.transfer_buffer_length as usize {
                return Err(ProtoError::Invalid("OUT payload length"));
            }
            if s.direction == Direction::In && !s.data.is_empty() {
                return Err(ProtoError::Invalid("IN submit with payload"));
            }
            let mut out = Vec::with_capacity(
                URB_HEADER_LEN + s.data.len() + s.iso.len() * ISO_DESCRIPTOR_LEN,
            );
            put_base(
                &mut out,
                CMD_SUBMIT,
                s.seqnum,
                s.devid,
                s.direction.to_wire(),
                s.ep as u32,
            );
            out.extend_from_slice(&s.transfer_flags.to_be_bytes());
            out.extend_from_slice(&s.transfer_buffer_length.to_be_bytes());
            out.extend_from_slice(&s.start_frame.to_be_bytes());
            out.extend_from_slice(&wire_packets(&s.iso).to_be_bytes());
            out.extend_from_slice(&s.interval.to_be_bytes());
            out.extend_from_slice(&s.setup);
            out.extend_from_slice(&s.data);
            put_iso(&mut out, &s.iso);
            Ok(out)
        }
        Command::Unlink(u) => {
            if u.ep > MAX_ENDPOINT {
                return Err(ProtoError::Invalid("endpoint"));
            }
            let mut out = Vec::with_capacity(URB_HEADER_LEN);
            put_base(
                &mut out,
                CMD_UNLINK,
                u.seqnum,
                u.devid,
                u.direction.to_wire(),
                u.ep as u32,
            );
            out.extend_from_slice(&u.unlink_seqnum.to_be_bytes());
            out.resize(URB_HEADER_LEN, 0);
            Ok(out)
        }
    }
}

pub async fn write_command<W: AsyncWrite + Unpin>(w: &mut W, cmd: &Command) -> Result<()> {
    w.write_all(&encode_command(cmd)?).await?;
    Ok(())
}

/// Read one command (server side). Every length is validated before the payload is read:
/// the transfer buffer is capped at [`MAX_TRANSFER_BUFFER`], ISO packet counts at
/// [`MAX_ISO_PACKETS`], and each ISO descriptor must lie inside the buffer.
pub async fn read_command<R: AsyncRead + Unpin>(r: &mut R) -> Result<Command> {
    let h: [u8; URB_HEADER_LEN] = read_array(r).await?;
    let command = be32(&h, 0);
    let seqnum = be32(&h, 4);
    let devid = be32(&h, 8);
    let direction = Direction::from_wire(be32(&h, 12))?;
    let ep_raw = be32(&h, 16);
    if ep_raw > MAX_ENDPOINT as u32 {
        return Err(ProtoError::Invalid("endpoint"));
    }
    let ep = ep_raw as u8;
    match command {
        CMD_SUBMIT => {
            let transfer_flags = be32(&h, 20);
            let buf_len = be32i(&h, 24);
            let start_frame = be32i(&h, 28);
            let packets = be32i(&h, 32);
            let interval = be32i(&h, 36);
            let mut setup = [0u8; 8];
            setup.copy_from_slice(&h[40..48]);

            if buf_len < 0 {
                return Err(ProtoError::Invalid("negative transfer_buffer_length"));
            }
            let buf_len = buf_len as usize;
            check_buffer(buf_len)?;
            let n_iso = match packets {
                -1 | 0 => 0,
                n if n < 0 => return Err(ProtoError::Invalid("number_of_packets")),
                n => n as usize,
            };
            check_iso_count(n_iso)?;

            let data = if direction == Direction::Out {
                read_vec(r, buf_len).await?
            } else {
                Vec::new()
            };
            let iso = if n_iso > 0 {
                read_iso_descriptors(&read_vec(r, n_iso * ISO_DESCRIPTOR_LEN).await?)
            } else {
                Vec::new()
            };
            for d in &iso {
                let end = (d.offset as u64) + (d.length as u64);
                if end > buf_len as u64 {
                    return Err(ProtoError::Invalid(
                        "iso descriptor outside transfer buffer",
                    ));
                }
            }
            Ok(Command::Submit(CmdSubmit {
                seqnum,
                devid,
                direction,
                ep,
                transfer_flags,
                transfer_buffer_length: buf_len as u32,
                start_frame,
                interval,
                setup,
                data,
                iso,
            }))
        }
        CMD_UNLINK => Ok(Command::Unlink(CmdUnlink {
            seqnum,
            devid,
            direction,
            ep,
            unlink_seqnum: be32(&h, 20),
        })),
        other => Err(ProtoError::UnknownCommand(other)),
    }
}

/// Encode a server reply. Replies carry zero `devid`/`direction`/`ep` per the protocol.
pub fn encode_reply(reply: &Reply) -> Result<Vec<u8>> {
    match reply {
        Reply::Submit(s) => {
            check_buffer(s.data.len())?;
            check_iso_count(s.iso.len())?;
            let mut out = Vec::with_capacity(
                URB_HEADER_LEN + s.data.len() + s.iso.len() * ISO_DESCRIPTOR_LEN,
            );
            put_base(&mut out, RET_SUBMIT, s.seqnum, 0, 0, 0);
            out.extend_from_slice(&s.status.to_be_bytes());
            out.extend_from_slice(&s.actual_length.to_be_bytes());
            out.extend_from_slice(&s.start_frame.to_be_bytes());
            out.extend_from_slice(&wire_packets(&s.iso).to_be_bytes());
            out.extend_from_slice(&s.error_count.to_be_bytes());
            out.resize(URB_HEADER_LEN, 0);
            out.extend_from_slice(&s.data);
            put_iso(&mut out, &s.iso);
            Ok(out)
        }
        Reply::Unlink(u) => {
            let mut out = Vec::with_capacity(URB_HEADER_LEN);
            put_base(&mut out, RET_UNLINK, u.seqnum, 0, 0, 0);
            out.extend_from_slice(&u.status.to_be_bytes());
            out.resize(URB_HEADER_LEN, 0);
            Ok(out)
        }
    }
}

pub async fn write_reply<W: AsyncWrite + Unpin>(w: &mut W, reply: &Reply) -> Result<()> {
    w.write_all(&encode_reply(reply)?).await?;
    Ok(())
}

/// Read one reply (client side).
///
/// A `RET_SUBMIT` header does not say whether payload follows (its direction field is zero), so
/// `has_payload(seqnum)` must tell whether the matching request was an IN transfer.
pub async fn read_reply<R, F>(r: &mut R, has_payload: F) -> Result<Reply>
where
    R: AsyncRead + Unpin,
    F: FnOnce(u32) -> bool,
{
    let h: [u8; URB_HEADER_LEN] = read_array(r).await?;
    let command = be32(&h, 0);
    let seqnum = be32(&h, 4);
    match command {
        RET_SUBMIT => {
            let status = be32i(&h, 20);
            let actual = be32i(&h, 24);
            let start_frame = be32i(&h, 28);
            let packets = be32i(&h, 32);
            let error_count = be32i(&h, 36);
            if actual < 0 {
                return Err(ProtoError::Invalid("negative actual_length"));
            }
            let actual = actual as usize;
            check_buffer(actual)?;
            let n_iso = match packets {
                -1 | 0 => 0,
                n if n < 0 => return Err(ProtoError::Invalid("number_of_packets")),
                n => n as usize,
            };
            check_iso_count(n_iso)?;
            let data = if has_payload(seqnum) {
                read_vec(r, actual).await?
            } else {
                Vec::new()
            };
            let iso = if n_iso > 0 {
                read_iso_descriptors(&read_vec(r, n_iso * ISO_DESCRIPTOR_LEN).await?)
            } else {
                Vec::new()
            };
            Ok(Reply::Submit(RetSubmit {
                seqnum,
                status,
                actual_length: actual as u32,
                start_frame,
                error_count,
                data,
                iso,
            }))
        }
        RET_UNLINK => Ok(Reply::Unlink(RetUnlink {
            seqnum,
            status: be32i(&h, 20),
        })),
        other => Err(ProtoError::UnknownCommand(other)),
    }
}
