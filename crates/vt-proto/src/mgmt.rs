//! Management phase: `OP_REQ_DEVLIST`, `OP_REP_DEVLIST`, `OP_REQ_IMPORT`, `OP_REP_IMPORT`.

use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};

use crate::{
    MAX_DEVLIST_DEVICES, ProtoError, Result, USBIP_VERSION, be16, be32, cstr, put_cstr, read_array,
};

pub const OP_REQ_IMPORT: u16 = 0x8003;
pub const OP_REP_IMPORT: u16 = 0x0003;
pub const OP_REQ_DEVLIST: u16 = 0x8005;
pub const OP_REP_DEVLIST: u16 = 0x0005;

/// Management status codes used by the Linux reference implementation.
pub mod st {
    pub const OK: u32 = 0;
    /// Not available / generic failure.
    pub const NA: u32 = 1;
    /// Device already imported by another client.
    pub const DEV_BUSY: u32 = 2;
    /// Device could not be opened.
    pub const DEV_ERR: u32 = 3;
    /// No such device (unknown busid).
    pub const NODEV: u32 = 4;
    /// Other error.
    pub const ERROR: u32 = 5;
}

/// Size of the management header.
pub const OP_HEADER_LEN: usize = 8;
/// Size of the fixed device record.
pub const DEVICE_RECORD_LEN: usize = 312;
/// Size of one DEVLIST interface record.
pub const INTERFACE_RECORD_LEN: usize = 4;
/// Width of the NUL-padded busid field.
pub const BUSID_LEN: usize = 32;
/// Width of the NUL-padded path field.
pub const PATH_LEN: usize = 256;

/// The 312-byte device record shared by DEVLIST and IMPORT replies.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DeviceRecord {
    pub path: String,
    pub busid: String,
    pub busnum: u32,
    pub devnum: u32,
    /// Linux `enum usb_device_speed`.
    pub speed: u32,
    pub vendor_id: u16,
    pub product_id: u16,
    pub bcd_device: u16,
    pub device_class: u8,
    pub device_subclass: u8,
    pub device_protocol: u8,
    pub configuration_value: u8,
    pub num_configurations: u8,
    /// Number of interface records that follow in a DEVLIST reply. Ignored when encoding a
    /// DEVLIST reply (taken from [`ExportedDevice::interfaces`]).
    pub num_interfaces: u8,
}

impl DeviceRecord {
    /// `devid` as used in URB headers: `(busnum << 16) | devnum`.
    pub fn devid(&self) -> u32 {
        (self.busnum << 16) | (self.devnum & 0xffff)
    }

    fn encode(&self, out: &mut Vec<u8>, num_interfaces: u8) {
        put_cstr(out, &self.path, PATH_LEN);
        put_cstr(out, &self.busid, BUSID_LEN);
        out.extend_from_slice(&self.busnum.to_be_bytes());
        out.extend_from_slice(&self.devnum.to_be_bytes());
        out.extend_from_slice(&self.speed.to_be_bytes());
        out.extend_from_slice(&self.vendor_id.to_be_bytes());
        out.extend_from_slice(&self.product_id.to_be_bytes());
        out.extend_from_slice(&self.bcd_device.to_be_bytes());
        out.extend_from_slice(&[
            self.device_class,
            self.device_subclass,
            self.device_protocol,
            self.configuration_value,
            self.num_configurations,
            num_interfaces,
        ]);
    }

    fn decode(b: &[u8; DEVICE_RECORD_LEN]) -> Self {
        Self {
            path: cstr(&b[0..PATH_LEN]),
            busid: cstr(&b[PATH_LEN..PATH_LEN + BUSID_LEN]),
            busnum: be32(b, 288),
            devnum: be32(b, 292),
            speed: be32(b, 296),
            vendor_id: be16(b, 300),
            product_id: be16(b, 302),
            bcd_device: be16(b, 304),
            device_class: b[306],
            device_subclass: b[307],
            device_protocol: b[308],
            configuration_value: b[309],
            num_configurations: b[310],
            num_interfaces: b[311],
        }
    }
}

/// One 4-byte interface record of a DEVLIST reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct InterfaceRecord {
    pub class: u8,
    pub subclass: u8,
    pub protocol: u8,
}

/// A device plus its interface records, as listed in `OP_REP_DEVLIST`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportedDevice {
    pub device: DeviceRecord,
    pub interfaces: Vec<InterfaceRecord>,
}

/// A management request from a client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MgmtRequest {
    DevList,
    Import { busid: String },
}

/// Result of `OP_REQ_IMPORT`: the device record, or the nonzero status of a failed import
/// (a failed reply carries no device record).
pub type ImportReply = std::result::Result<DeviceRecord, u32>;

fn op_header(code: u16, status: u32) -> [u8; OP_HEADER_LEN] {
    let mut h = [0u8; OP_HEADER_LEN];
    h[0..2].copy_from_slice(&USBIP_VERSION.to_be_bytes());
    h[2..4].copy_from_slice(&code.to_be_bytes());
    h[4..8].copy_from_slice(&status.to_be_bytes());
    h
}

/// Read and validate an 8-byte management header. Returns `(code, status)`.
async fn read_op_header<R: AsyncRead + Unpin>(r: &mut R) -> Result<(u16, u32)> {
    let h: [u8; OP_HEADER_LEN] = read_array(r).await?;
    let version = be16(&h, 0);
    if version != USBIP_VERSION {
        return Err(ProtoError::BadVersion(version));
    }
    Ok((be16(&h, 2), be32(&h, 4)))
}

pub fn encode_mgmt_request(req: &MgmtRequest) -> Vec<u8> {
    match req {
        MgmtRequest::DevList => op_header(OP_REQ_DEVLIST, 0).to_vec(),
        MgmtRequest::Import { busid } => {
            let mut v = op_header(OP_REQ_IMPORT, 0).to_vec();
            put_cstr(&mut v, busid, BUSID_LEN);
            v
        }
    }
}

pub async fn write_mgmt_request<W: AsyncWrite + Unpin>(w: &mut W, req: &MgmtRequest) -> Result<()> {
    w.write_all(&encode_mgmt_request(req)).await?;
    w.flush().await?;
    Ok(())
}

/// Read a client's management request (server side).
pub async fn read_mgmt_request<R: AsyncRead + Unpin>(r: &mut R) -> Result<MgmtRequest> {
    let (code, _status) = read_op_header(r).await?;
    match code {
        OP_REQ_DEVLIST => Ok(MgmtRequest::DevList),
        OP_REQ_IMPORT => {
            let raw: [u8; BUSID_LEN] = read_array(r).await?;
            Ok(MgmtRequest::Import { busid: cstr(&raw) })
        }
        other => Err(ProtoError::UnknownCommand(other as u32)),
    }
}

/// Build an `OP_REP_DEVLIST`. Devices beyond [`MAX_DEVLIST_DEVICES`] and interfaces beyond 255 per
/// device are dropped.
pub fn encode_devlist_reply(devices: &[ExportedDevice]) -> Vec<u8> {
    let devices = &devices[..devices.len().min(MAX_DEVLIST_DEVICES)];
    let mut out = Vec::with_capacity(OP_HEADER_LEN + 4 + devices.len() * (DEVICE_RECORD_LEN + 16));
    out.extend_from_slice(&op_header(OP_REP_DEVLIST, st::OK));
    out.extend_from_slice(&(devices.len() as u32).to_be_bytes());
    for d in devices {
        let ifaces = &d.interfaces[..d.interfaces.len().min(255)];
        d.device.encode(&mut out, ifaces.len() as u8);
        for i in ifaces {
            out.extend_from_slice(&[i.class, i.subclass, i.protocol, 0]);
        }
    }
    out
}

pub async fn write_devlist_reply<W: AsyncWrite + Unpin>(
    w: &mut W,
    devices: &[ExportedDevice],
) -> Result<()> {
    w.write_all(&encode_devlist_reply(devices)).await?;
    w.flush().await?;
    Ok(())
}

/// Read an `OP_REP_DEVLIST` (client side). Interface records are read per device according to its
/// own `bNumInterfaces`, so the stride is variable.
pub async fn read_devlist_reply<R: AsyncRead + Unpin>(r: &mut R) -> Result<Vec<ExportedDevice>> {
    let (code, status) = read_op_header(r).await?;
    if code != OP_REP_DEVLIST {
        return Err(ProtoError::UnknownCommand(code as u32));
    }
    if status != st::OK {
        return Err(ProtoError::Remote(status));
    }
    let count = u32::from_be_bytes(read_array::<_, 4>(r).await?) as usize;
    if count > MAX_DEVLIST_DEVICES {
        return Err(ProtoError::TooLarge {
            what: "device count",
            value: count as u64,
            max: MAX_DEVLIST_DEVICES as u64,
        });
    }
    let mut devices = Vec::with_capacity(count.min(64));
    for _ in 0..count {
        let rec: [u8; DEVICE_RECORD_LEN] = read_array(r).await?;
        let device = DeviceRecord::decode(&rec);
        let mut interfaces = Vec::with_capacity(device.num_interfaces as usize);
        for _ in 0..device.num_interfaces {
            let i: [u8; INTERFACE_RECORD_LEN] = read_array(r).await?;
            interfaces.push(InterfaceRecord {
                class: i[0],
                subclass: i[1],
                protocol: i[2],
            });
        }
        devices.push(ExportedDevice { device, interfaces });
    }
    Ok(devices)
}

/// Build an `OP_REP_IMPORT`. `Err(status)` yields the bare 8-byte header (no device record).
pub fn encode_import_reply(reply: &ImportReply) -> Vec<u8> {
    match reply {
        Ok(dev) => {
            let mut out = Vec::with_capacity(OP_HEADER_LEN + DEVICE_RECORD_LEN);
            out.extend_from_slice(&op_header(OP_REP_IMPORT, st::OK));
            // The IMPORT reply carries the record only; the interface count byte is informational.
            dev.encode(&mut out, dev.num_interfaces);
            out
        }
        Err(status) => op_header(
            OP_REP_IMPORT,
            if *status == st::OK {
                st::ERROR
            } else {
                *status
            },
        )
        .to_vec(),
    }
}

pub async fn write_import_reply<W: AsyncWrite + Unpin>(
    w: &mut W,
    reply: &ImportReply,
) -> Result<()> {
    w.write_all(&encode_import_reply(reply)).await?;
    w.flush().await?;
    Ok(())
}

/// Read an `OP_REP_IMPORT` (client side). On a nonzero status nothing further is read.
pub async fn read_import_reply<R: AsyncRead + Unpin>(r: &mut R) -> Result<ImportReply> {
    let (code, status) = read_op_header(r).await?;
    if code != OP_REP_IMPORT {
        return Err(ProtoError::UnknownCommand(code as u32));
    }
    if status != st::OK {
        return Ok(Err(status));
    }
    let rec: [u8; DEVICE_RECORD_LEN] = read_array(r).await?;
    Ok(Ok(DeviceRecord::decode(&rec)))
}
