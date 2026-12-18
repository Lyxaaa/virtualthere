//! Endpoint transfer types from a configuration descriptor.

use std::collections::HashMap;

use vt_usb::{Direction, TransferType};

/// Endpoint (number, direction) to transfer type, for the active configuration and the active
/// alternate setting of each interface.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EndpointMap(HashMap<(u8, Direction), TransferType>);

impl EndpointMap {
    /// Parse a raw configuration descriptor. `active_alt` maps interface number to its selected
    /// alternate setting (default 0). Malformed trailing data is ignored.
    pub fn parse(config: &[u8], active_alt: &HashMap<u8, u8>) -> Self {
        let mut map = HashMap::new();
        let mut i = 0usize;
        // None until the first interface descriptor; Some(active?) afterwards.
        let mut iface_active: Option<bool> = None;
        while i + 2 <= config.len() {
            let len = config[i] as usize;
            if len < 2 || i + len > config.len() {
                break;
            }
            let kind = config[i + 1];
            let d = &config[i..i + len];
            match kind {
                0x04 if len >= 9 => {
                    let wanted = active_alt.get(&d[2]).copied().unwrap_or(0);
                    iface_active = Some(d[3] == wanted);
                }
                0x05 if len >= 7 && iface_active == Some(true) => {
                    let addr = d[2];
                    let dir = if addr & 0x80 != 0 {
                        Direction::In
                    } else {
                        Direction::Out
                    };
                    let ty = match d[3] & 0x03 {
                        0 => TransferType::Control,
                        1 => TransferType::Isochronous,
                        2 => TransferType::Bulk,
                        _ => TransferType::Interrupt,
                    };
                    map.insert((addr & 0x0f, dir), ty);
                }
                _ => {}
            }
            i += len;
        }
        Self(map)
    }

    /// Transfer type of an endpoint; endpoint 0 is always control.
    pub fn lookup(&self, endpoint: u8, dir: Direction) -> Option<TransferType> {
        if endpoint == 0 {
            return Some(TransferType::Control);
        }
        self.0.get(&(endpoint, dir)).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // config header, interface 0 alt 0 (bulk IN 1, bulk OUT 1), interface 0 alt 1 (interrupt IN 2)
    fn cfg() -> Vec<u8> {
        let mut v = vec![9, 2, 0, 0, 1, 1, 0, 0x80, 50];
        v.extend([9, 4, 0, 0, 2, 0xff, 0, 0, 0]);
        v.extend([7, 5, 0x81, 2, 0, 2, 0]);
        v.extend([7, 5, 0x01, 2, 0, 2, 0]);
        v.extend([9, 4, 0, 1, 1, 0xff, 0, 0, 0]);
        v.extend([7, 5, 0x82, 3, 64, 0, 1]);
        v
    }

    #[test]
    fn default_alt_zero() {
        let m = EndpointMap::parse(&cfg(), &HashMap::new());
        assert_eq!(m.lookup(1, Direction::In), Some(TransferType::Bulk));
        assert_eq!(m.lookup(1, Direction::Out), Some(TransferType::Bulk));
        assert_eq!(m.lookup(2, Direction::In), None);
        assert_eq!(m.lookup(0, Direction::Out), Some(TransferType::Control));
    }

    #[test]
    fn alt_one() {
        let m = EndpointMap::parse(&cfg(), &HashMap::from([(0u8, 1u8)]));
        assert_eq!(m.lookup(2, Direction::In), Some(TransferType::Interrupt));
        assert_eq!(m.lookup(1, Direction::In), None);
    }

    #[test]
    fn garbage_does_not_panic() {
        for cut in 0..cfg().len() {
            let _ = EndpointMap::parse(&cfg()[..cut], &HashMap::new());
        }
        let _ = EndpointMap::parse(&[0xff; 40], &HashMap::new());
        let _ = EndpointMap::parse(&[0, 0, 0, 0], &HashMap::new());
    }
}
