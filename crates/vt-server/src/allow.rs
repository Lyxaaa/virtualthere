//! CIDR allow list for incoming connections.

use std::net::IpAddr;
use std::str::FromStr;

/// One allowed network, e.g. `192.168.1.0/24`, `fd00::/8`, or a bare address (a host route).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cidr {
    addr: IpAddr,
    prefix: u8,
}

impl FromStr for Cidr {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let s = s.trim();
        let (addr_part, prefix_part) = match s.split_once('/') {
            Some((a, p)) => (a, Some(p)),
            None => (s, None),
        };
        let addr: IpAddr = addr_part
            .parse()
            .map_err(|_| format!("invalid network address in CIDR {s:?}"))?;
        let addr = addr.to_canonical();
        let max = if addr.is_ipv4() { 32 } else { 128 };
        let prefix = match prefix_part {
            None => max,
            Some(p) => {
                let n: u8 = p
                    .parse()
                    .map_err(|_| format!("invalid prefix length in CIDR {s:?}"))?;
                if n > max {
                    return Err(format!("prefix length {n} too large in CIDR {s:?}"));
                }
                n
            }
        };
        Ok(Self { addr, prefix })
    }
}

impl Cidr {
    pub fn contains(&self, ip: IpAddr) -> bool {
        match (self.addr, ip.to_canonical()) {
            (IpAddr::V4(net), IpAddr::V4(ip)) => masked(
                u32::from(net) as u128,
                u32::from(ip) as u128,
                self.prefix,
                32,
            ),
            (IpAddr::V6(net), IpAddr::V6(ip)) => {
                masked(u128::from(net), u128::from(ip), self.prefix, 128)
            }
            _ => false,
        }
    }
}

fn masked(net: u128, ip: u128, prefix: u8, bits: u32) -> bool {
    if prefix == 0 {
        return true;
    }
    let shift = bits - prefix as u32;
    (net >> shift) == (ip >> shift)
}

/// A parsed allow list. Empty means everyone is allowed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AllowList(Vec<Cidr>);

impl AllowList {
    pub fn parse<S: AsRef<str>>(entries: &[S]) -> Result<Self, String> {
        entries
            .iter()
            .map(|e| e.as_ref().parse())
            .collect::<Result<Vec<_>, _>>()
            .map(Self)
    }

    pub fn permits(&self, ip: IpAddr) -> bool {
        self.0.is_empty() || self.0.iter().any(|c| c.contains(ip))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn empty_allows_everyone() {
        assert!(AllowList::default().permits(ip("203.0.113.9")));
    }

    #[test]
    fn v4_prefixes() {
        let l = AllowList::parse(&["192.168.1.0/24", "10.0.0.5"]).unwrap();
        assert!(l.permits(ip("192.168.1.200")));
        assert!(!l.permits(ip("192.168.2.1")));
        assert!(l.permits(ip("10.0.0.5")));
        assert!(!l.permits(ip("10.0.0.6")));
        assert!(
            AllowList::parse(&["0.0.0.0/0"])
                .unwrap()
                .permits(ip("8.8.8.8"))
        );
    }

    #[test]
    fn v6_and_mapped() {
        let l = AllowList::parse(&["fd00::/8", "172.16.0.0/12"]).unwrap();
        assert!(l.permits(ip("fd12::1")));
        assert!(!l.permits(ip("fe80::1")));
        assert!(
            l.permits(ip("::ffff:172.20.1.1")),
            "v4-mapped v6 is matched as v4"
        );
    }

    #[test]
    fn rejects_garbage() {
        assert!(AllowList::parse(&["nope"]).is_err());
        assert!(AllowList::parse(&["10.0.0.0/33"]).is_err());
        assert!(AllowList::parse(&["10.0.0.0/x"]).is_err());
    }
}
