//! Minimal, bounds-checked parsers for standard USB descriptors.

/// Standard 18-byte device descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeviceDescriptor {
    pub bcd_usb: u16,
    pub device_class: u8,
    pub device_subclass: u8,
    pub device_protocol: u8,
    pub max_packet_size0: u8,
    pub vendor_id: u16,
    pub product_id: u16,
    pub bcd_device: u16,
    pub manufacturer_index: u8,
    pub product_index: u8,
    pub serial_index: u8,
    pub num_configurations: u8,
}

impl DeviceDescriptor {
    pub fn parse(b: &[u8]) -> Option<Self> {
        if b.len() < 18 || b[1] != 1 {
            return None;
        }
        Some(Self {
            bcd_usb: u16::from_le_bytes([b[2], b[3]]),
            device_class: b[4],
            device_subclass: b[5],
            device_protocol: b[6],
            max_packet_size0: b[7],
            vendor_id: u16::from_le_bytes([b[8], b[9]]),
            product_id: u16::from_le_bytes([b[10], b[11]]),
            bcd_device: u16::from_le_bytes([b[12], b[13]]),
            manufacturer_index: b[14],
            product_index: b[15],
            serial_index: b[16],
            num_configurations: b[17],
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndpointType {
    Control,
    Isochronous,
    Bulk,
    Interrupt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EndpointDescriptor {
    /// Address including the direction bit (0x81 = EP1 IN).
    pub address: u8,
    pub attributes: u8,
    pub max_packet_size: u16,
    pub interval: u8,
}

impl EndpointDescriptor {
    pub fn number(&self) -> u8 {
        self.address & 0x0f
    }
    pub fn is_in(&self) -> bool {
        self.address & 0x80 != 0
    }
    pub fn transfer_type(&self) -> EndpointType {
        match self.attributes & 3 {
            0 => EndpointType::Control,
            1 => EndpointType::Isochronous,
            2 => EndpointType::Bulk,
            _ => EndpointType::Interrupt,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InterfaceDescriptor {
    pub number: u8,
    pub alternate_setting: u8,
    pub class: u8,
    pub subclass: u8,
    pub protocol: u8,
    pub string_index: u8,
    pub endpoints: Vec<EndpointDescriptor>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigDescriptor {
    pub total_length: u16,
    pub num_interfaces: u8,
    pub value: u8,
    pub string_index: u8,
    pub attributes: u8,
    /// In 2 mA units, as on the wire.
    pub max_power: u8,
    /// Every interface descriptor (all alternate settings), in order.
    pub interfaces: Vec<InterfaceDescriptor>,
}

impl ConfigDescriptor {
    /// Parse a full configuration descriptor with its interface and endpoint descriptors.
    pub fn parse(b: &[u8]) -> Option<Self> {
        if b.len() < 9 || b[1] != 2 {
            return None;
        }
        let mut cfg = Self {
            total_length: u16::from_le_bytes([b[2], b[3]]),
            num_interfaces: b[4],
            value: b[5],
            string_index: b[6],
            attributes: b[7],
            max_power: b[8],
            interfaces: Vec::new(),
        };
        let mut i = b[0] as usize;
        while i + 2 <= b.len() {
            let len = b[i] as usize;
            if len < 2 || i + len > b.len() {
                break;
            }
            let d = &b[i..i + len];
            match d[1] {
                4 if len >= 9 => cfg.interfaces.push(InterfaceDescriptor {
                    number: d[2],
                    alternate_setting: d[3],
                    class: d[5],
                    subclass: d[6],
                    protocol: d[7],
                    string_index: d[8],
                    endpoints: Vec::new(),
                }),
                5 if len >= 7 => {
                    if let Some(iface) = cfg.interfaces.last_mut() {
                        iface.endpoints.push(EndpointDescriptor {
                            address: d[2],
                            attributes: d[3],
                            max_packet_size: u16::from_le_bytes([d[4], d[5]]),
                            interval: d[6],
                        });
                    }
                }
                _ => {}
            }
            i += len;
        }
        Some(cfg)
    }

    /// Endpoints of alternate setting 0 of every interface.
    pub fn default_endpoints(&self) -> impl Iterator<Item = &EndpointDescriptor> {
        self.interfaces
            .iter()
            .filter(|i| i.alternate_setting == 0)
            .flat_map(|i| &i.endpoints)
    }
}

/// Decode a string descriptor (UTF-16LE) into a `String`.
pub fn decode_string_descriptor(b: &[u8]) -> Option<String> {
    if b.len() < 2 || b[1] != 3 {
        return None;
    }
    let len = (b[0] as usize).min(b.len());
    if len < 2 {
        return None;
    }
    let units: Vec<u16> = b[2..len]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    Some(String::from_utf16_lossy(&units))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_config_with_endpoints() {
        let mut v = vec![9, 2, 32, 0, 1, 1, 0, 0x80, 50];
        v.extend([9, 4, 0, 0, 2, 0xff, 0, 0, 0]);
        v.extend([7, 5, 0x81, 3, 64, 0, 1]);
        v.extend([7, 5, 0x01, 2, 0, 2, 0]);
        let c = ConfigDescriptor::parse(&v).unwrap();
        assert_eq!(c.interfaces.len(), 1);
        let eps: Vec<_> = c.default_endpoints().collect();
        assert_eq!(eps.len(), 2);
        assert!(eps[0].is_in() && eps[0].transfer_type() == EndpointType::Interrupt);
        assert_eq!(eps[1].max_packet_size, 512);
        for cut in 0..v.len() {
            let _ = ConfigDescriptor::parse(&v[..cut]);
        }
    }

    #[test]
    fn decodes_strings() {
        assert_eq!(
            decode_string_descriptor(&[8, 3, b'a', 0, b'b', 0, 0xe9, 0]),
            Some("abé".into())
        );
        assert_eq!(decode_string_descriptor(&[3, 3, 0]), Some(String::new()));
        assert_eq!(decode_string_descriptor(&[2]), None);
    }
}
