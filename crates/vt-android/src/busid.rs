//! Stable busid allocation: the same VID/PID/serial always gets the same busid, so a Windows
//! client can re-attach to the busid it used before the device re-enumerated.

use std::collections::HashMap;

/// `vid:pid:serial` (serial omitted when the device has none).
pub fn identity_key(vendor_id: u16, product_id: u16, serial: Option<&str>) -> String {
    match serial.map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => format!("{vendor_id:04x}:{product_id:04x}:{s}"),
        None => format!("{vendor_id:04x}:{product_id:04x}"),
    }
}

fn fnv1a(s: &str) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for b in s.bytes() {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

/// Maps identity keys to busids of the usual `bus-port` shape (`1-17`). The starting slot is a
/// hash of the key, so it is the same after an app restart too (as long as the same devices
/// show up); collisions with another key probe forward. A key keeps its busid for the process
/// lifetime even while the device is unplugged.
#[derive(Default)]
pub struct BusidAllocator {
    by_key: HashMap<String, String>,
}

impl BusidAllocator {
    pub fn busid_for(&mut self, key: &str) -> String {
        if let Some(b) = self.by_key.get(key) {
            return b.clone();
        }
        let mut slot = 1 + fnv1a(key) % 99;
        loop {
            let candidate = format!("1-{slot}");
            if !self.by_key.values().any(|b| *b == candidate) {
                self.by_key.insert(key.to_string(), candidate.clone());
                return candidate;
            }
            slot = slot % 9999 + 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_identity_same_busid_across_reattach_and_allocators() {
        let key = identity_key(0x045e, 0x02fe, Some("SN123"));
        let mut a = BusidAllocator::default();
        let first = a.busid_for(&key);
        assert_eq!(a.busid_for(&key), first);
        // A fresh allocator (app restart) derives the same busid for the same device.
        assert_eq!(BusidAllocator::default().busid_for(&key), first);
    }

    #[test]
    fn different_devices_never_share_a_busid() {
        let mut a = BusidAllocator::default();
        let mut seen = std::collections::HashSet::new();
        for i in 0..500 {
            let b = a.busid_for(&identity_key(0x1234, 0x5678, Some(&format!("S{i}"))));
            assert!(b.len() <= 31 && b.is_ascii());
            assert!(seen.insert(b), "duplicate busid");
        }
    }

    #[test]
    fn key_format() {
        assert_eq!(identity_key(0x45e, 0x2e6, None), "045e:02e6");
        assert_eq!(identity_key(0x45e, 0x2e6, Some(" ")), "045e:02e6");
        assert_eq!(identity_key(0x45e, 0x2e6, Some("A1")), "045e:02e6:A1");
    }
}
