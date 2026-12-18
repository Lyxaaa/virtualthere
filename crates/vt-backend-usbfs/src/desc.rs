//! Parsing of the raw descriptors read from a usbfs file descriptor.

use vt_usb::{InterfaceInfo, Speed};

pub const DT_CONFIG: u8 = 2;
pub const DT_INTERFACE: u8 = 4;
pub const DT_ENDPOINT: u8 = 5;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceDescriptor {
    pub bcd_usb: u16,
    pub class: u8,
    pub subclass: u8,
    pub protocol: u8,
    pub max_packet_size0: u8,
    pub vendor_id: u16,
    pub product_id: u16,
    pub bcd_device: u16,
    pub manufacturer_index: u8,
    pub product_index: u8,
    pub serial_index: u8,
    pub num_configurations: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EndpointDesc {
    pub address: u8,
    pub attributes: u8,
    pub max_packet_size: u16,
    pub interval: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InterfaceDesc {
    pub number: u8,
    pub alt_setting: u8,
    pub class: u8,
    pub subclass: u8,
    pub protocol: u8,
    pub endpoints: Vec<EndpointDesc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Descriptors {
    pub device: DeviceDescriptor,
    /// Raw configuration descriptors, each with its interface and endpoint descriptors.
    pub configs: Vec<Vec<u8>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DescError {
    TooShort,
    BadConfig,
}

impl std::fmt::Display for DescError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DescError::TooShort => f.write_str("descriptor data shorter than a device descriptor"),
            DescError::BadConfig => f.write_str("malformed configuration descriptor"),
        }
    }
}

impl std::error::Error for DescError {}

fn le16(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

/// Parse `read()` output of a usbfs fd: 18-byte device descriptor, then every configuration.
pub fn parse(raw: &[u8]) -> Result<Descriptors, DescError> {
    if raw.len() < 18 || raw[0] < 18 || raw[1] != 1 {
        return Err(DescError::TooShort);
    }
    let device = DeviceDescriptor {
        bcd_usb: le16(raw, 2),
        class: raw[4],
        subclass: raw[5],
        protocol: raw[6],
        max_packet_size0: raw[7],
        vendor_id: le16(raw, 8),
        product_id: le16(raw, 10),
        bcd_device: le16(raw, 12),
        manufacturer_index: raw[14],
        product_index: raw[15],
        serial_index: raw[16],
        num_configurations: raw[17],
    };
    let mut configs = Vec::new();
    let mut pos = usize::from(raw[0]).max(18);
    for _ in 0..device.num_configurations {
        if pos + 9 > raw.len() {
            break;
        }
        let head = &raw[pos..];
        if head[1] != DT_CONFIG {
            return Err(DescError::BadConfig);
        }
        let total = usize::from(le16(head, 2));
        if total < 9 {
            return Err(DescError::BadConfig);
        }
        let end = (pos + total).min(raw.len());
        configs.push(raw[pos..end].to_vec());
        pos += total;
    }
    Ok(Descriptors { device, configs })
}

/// `bConfigurationValue` of a raw configuration descriptor.
pub fn config_value(config: &[u8]) -> u8 {
    config.get(5).copied().unwrap_or(0)
}

/// Walk the descriptors of one configuration and list every interface (all alternate settings)
/// with its endpoints. Malformed trailing data is ignored.
pub fn interfaces(config: &[u8]) -> Vec<InterfaceDesc> {
    let mut out: Vec<InterfaceDesc> = Vec::new();
    let mut pos = 0usize;
    while pos + 2 <= config.len() {
        let len = usize::from(config[pos]);
        if len < 2 || pos + len > config.len() {
            break;
        }
        let d = &config[pos..pos + len];
        match d[1] {
            DT_INTERFACE if len >= 9 => out.push(InterfaceDesc {
                number: d[2],
                alt_setting: d[3],
                class: d[5],
                subclass: d[6],
                protocol: d[7],
                endpoints: Vec::new(),
            }),
            DT_ENDPOINT if len >= 7 => {
                if let Some(last) = out.last_mut() {
                    last.endpoints.push(EndpointDesc {
                        address: d[2],
                        attributes: d[3],
                        max_packet_size: le16(d, 4),
                        interval: d[6],
                    });
                }
            }
            _ => {}
        }
        pos += len;
    }
    out
}

/// Distinct interface numbers of a configuration, ascending.
pub fn interface_numbers(config: &[u8]) -> Vec<u8> {
    let mut n: Vec<u8> = interfaces(config).iter().map(|i| i.number).collect();
    n.sort_unstable();
    n.dedup();
    n
}

/// Class triple of alternate setting 0 of each interface, for OP_REP_DEVLIST.
pub fn interface_infos(config: &[u8]) -> Vec<InterfaceInfo> {
    interfaces(config)
        .into_iter()
        .filter(|i| i.alt_setting == 0)
        .map(|i| InterfaceInfo {
            class: i.class,
            subclass: i.subclass,
            protocol: i.protocol,
        })
        .collect()
}

/// Map the value of `USBDEVFS_GET_SPEED`.
pub fn speed_from_ioctl(v: u32) -> Speed {
    match v {
        1 => Speed::Low,
        2 => Speed::Full,
        3 => Speed::High,
        4 => Speed::Wireless,
        5 => Speed::Super,
        6 => Speed::SuperPlus,
        _ => Speed::Unknown,
    }
}

/// Best-effort speed guess used when `USBDEVFS_GET_SPEED` fails (Android kernels, old kernels).
///
/// bcdUSB >= 3.0 is SuperSpeed. A 2.x device with a 512-byte bulk endpoint or a high-bandwidth
/// interrupt endpoint is High speed; otherwise EP0 max packet 64 with bcdUSB >= 2.0 is taken as
/// High (a full-speed device that declares 2.0 is rare but exists, hence "guess"). Everything
/// else is Full; Low speed cannot be told apart from Full here (EP0 max packet 8 is legal on
/// both) and is only reported when every endpoint is 8 bytes or less on a 1.x device.
pub fn guess_speed(dev: &DeviceDescriptor, config: Option<&[u8]>) -> Speed {
    if dev.bcd_usb >= 0x0300 {
        return Speed::Super;
    }
    let eps: Vec<EndpointDesc> = config
        .map(|c| {
            interfaces(c)
                .into_iter()
                .flat_map(|i| i.endpoints)
                .collect()
        })
        .unwrap_or_default();
    if dev.bcd_usb >= 0x0200 {
        let bulk_hs = eps
            .iter()
            .any(|e| e.attributes & 3 == 2 && e.max_packet_size >= 512);
        let big_intr = eps
            .iter()
            .any(|e| e.attributes & 3 == 3 && e.max_packet_size > 64);
        if bulk_hs || big_intr || dev.max_packet_size0 == 64 {
            return Speed::High;
        }
        return Speed::Full;
    }
    if dev.max_packet_size0 == 8 && !eps.is_empty() && eps.iter().all(|e| e.max_packet_size <= 8) {
        return Speed::Low;
    }
    Speed::Full
}

/// Decode a USB string descriptor (UTF-16LE after a 2-byte header).
pub fn decode_string(raw: &[u8]) -> Option<String> {
    if raw.len() < 2 || raw[1] != 3 {
        return None;
    }
    let len = usize::from(raw[0]).min(raw.len());
    let units: Vec<u16> = raw[2..len]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    Some(String::from_utf16_lossy(&units))
}

#[cfg(test)]
pub(crate) mod testdata {
    /// Xbox Wireless Adapter 045e:02fe as described in docs/research-xbox-android.md:
    /// USB 2.01, EP0 64, one configuration, one interface ff/ff/ff with 8 bulk endpoints of 512.
    pub fn xbox_02fe() -> Vec<u8> {
        let mut raw = vec![
            18, 1, 0x01, 0x02, 0, 0, 0, 64, 0x5e, 0x04, 0xfe, 0x02, 0x00, 0x01, 1, 2, 3, 1,
        ];
        let eps: [u8; 8] = [0x84, 0x85, 0x08, 0x04, 0x05, 0x06, 0x07, 0x09];
        let total = 9 + 9 + 7 * eps.len();
        raw.extend_from_slice(&[9, 2, total as u8, 0, 1, 1, 0, 0x80, 250]);
        raw.extend_from_slice(&[9, 4, 0, 0, eps.len() as u8, 0xff, 0xff, 0xff, 0]);
        for e in eps {
            raw.extend_from_slice(&[7, 5, e, 2, 0x00, 0x02, 0]);
        }
        raw
    }

    /// Device 1234:5678 (USB 2.0, EP0 64) with the given configurations. Each configuration is
    /// `(bConfigurationValue, [interface numbers])`; every interface has one interrupt IN and one
    /// bulk OUT endpoint.
    pub fn build(configs: &[(u8, &[u8])]) -> Vec<u8> {
        let mut raw = vec![
            18,
            1,
            0x00,
            0x02,
            0,
            0,
            0,
            64,
            0x34,
            0x12,
            0x78,
            0x56,
            0x00,
            0x01,
            0,
            0,
            0,
            configs.len() as u8,
        ];
        for (value, ifaces) in configs {
            let total = 9 + ifaces.len() * (9 + 14);
            raw.extend_from_slice(&[
                9,
                2,
                total as u8,
                0,
                ifaces.len() as u8,
                *value,
                0,
                0x80,
                50,
            ]);
            for i in *ifaces {
                raw.extend_from_slice(&[9, 4, *i, 0, 2, 3, 0, 0, 0]);
                raw.extend_from_slice(&[7, 5, 0x81, 3, 8, 0, 4]);
                raw.extend_from_slice(&[7, 5, 0x02, 2, 64, 0, 0]);
            }
        }
        raw
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_xbox_adapter_descriptors() {
        let d = parse(&testdata::xbox_02fe()).unwrap();
        assert_eq!(d.device.vendor_id, 0x045e);
        assert_eq!(d.device.product_id, 0x02fe);
        assert_eq!(d.device.bcd_usb, 0x0201);
        assert_eq!(d.device.serial_index, 3);
        assert_eq!(d.configs.len(), 1);
        assert_eq!(config_value(&d.configs[0]), 1);
        let ifs = interfaces(&d.configs[0]);
        assert_eq!(ifs.len(), 1);
        assert_eq!(ifs[0].endpoints.len(), 8);
        assert_eq!(ifs[0].endpoints[0].address, 0x84);
        assert_eq!(ifs[0].endpoints[0].max_packet_size, 512);
        assert_eq!(interface_numbers(&d.configs[0]), vec![0]);
        assert_eq!(
            interface_infos(&d.configs[0]),
            vec![InterfaceInfo {
                class: 0xff,
                subclass: 0xff,
                protocol: 0xff
            }]
        );
    }

    #[test]
    fn speed_guess_for_the_xbox_adapter_is_high() {
        let d = parse(&testdata::xbox_02fe()).unwrap();
        assert_eq!(guess_speed(&d.device, Some(&d.configs[0])), Speed::High);
    }

    #[test]
    fn speed_guess_super_and_full() {
        let mut d = parse(&testdata::xbox_02fe()).unwrap().device;
        d.bcd_usb = 0x0320;
        assert_eq!(guess_speed(&d, None), Speed::Super);
        d.bcd_usb = 0x0110;
        d.max_packet_size0 = 64;
        assert_eq!(guess_speed(&d, None), Speed::Full);
    }

    #[test]
    fn truncated_and_garbage_input_is_rejected_not_panicking() {
        assert_eq!(parse(&[]), Err(DescError::TooShort));
        assert_eq!(parse(&[1, 2, 3]), Err(DescError::TooShort));
        let mut raw = testdata::xbox_02fe();
        raw[18 + 1] = 9; // configuration descriptor type corrupted
        assert_eq!(parse(&raw), Err(DescError::BadConfig));
        // Truncated configuration is kept as far as it goes.
        let raw = testdata::xbox_02fe();
        let d = parse(&raw[..raw.len() - 10]).unwrap();
        assert_eq!(d.configs.len(), 1);
        // Descriptor walk must stop on a zero length instead of looping.
        assert!(interfaces(&[0, 0, 0, 0]).is_empty());
    }

    #[test]
    fn decodes_strings() {
        let s = [8, 3, b'A', 0, b'B', 0, b'1', 0];
        assert_eq!(decode_string(&s).as_deref(), Some("AB1"));
        assert_eq!(decode_string(&[2, 4]), None);
    }
}
