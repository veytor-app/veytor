//! Which addresses a webhook may connect to (MCP and webhooks spec §6.6): pure functions, so
//! the rules are proven over every address form.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::str::FromStr;

/// An address block such as `10.0.0.0/8` or `fc00::/7`. A bare address is its own block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cidr {
    network: IpAddr,
    prefix: u8,
}

/// The text is not an address block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("not an address block")]
pub struct InvalidCidr;

impl FromStr for Cidr {
    type Err = InvalidCidr;

    fn from_str(text: &str) -> Result<Self, InvalidCidr> {
        let (address, prefix) = match text.split_once('/') {
            Some((address, prefix)) => (address, Some(prefix)),
            None => (text, None),
        };
        let network: IpAddr = address.parse().map_err(|_| InvalidCidr)?;
        let width = if network.is_ipv4() { 32 } else { 128 };
        let prefix = match prefix {
            Some(prefix) => prefix.parse::<u8>().map_err(|_| InvalidCidr)?,
            None => width,
        };
        if prefix > width {
            return Err(InvalidCidr);
        }
        Ok(Self { network, prefix })
    }
}

impl Cidr {
    /// Whether `address`, of the same family, is inside the block.
    pub fn contains(&self, address: IpAddr) -> bool {
        match (self.network, address) {
            (IpAddr::V4(network), IpAddr::V4(address)) => {
                let shift = 32 - u32::from(self.prefix);
                u32::from(network).checked_shr(shift).unwrap_or(0)
                    == u32::from(address).checked_shr(shift).unwrap_or(0)
            }
            (IpAddr::V6(network), IpAddr::V6(address)) => {
                let shift = 128 - u32::from(self.prefix);
                u128::from(network).checked_shr(shift).unwrap_or(0)
                    == u128::from(address).checked_shr(shift).unwrap_or(0)
            }
            _ => false,
        }
    }
}

/// The operator's additions to the rules.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AddressPolicy {
    /// `WEBHOOK_ALLOWED_CIDRS`: blocked addresses that are accepted all the same.
    pub allowed: Vec<Cidr>,
    /// `WEBHOOK_DENIED_CIDRS`: refused even when public. It wins over `allowed`.
    pub denied: Vec<Cidr>,
}

/// The IPv4 address an IPv6 address carries: IPv4-mapped, IPv4-compatible, NAT64
/// (`64:ff9b::/96`), or 6to4 (`2002::/16`).
fn embedded_ipv4(address: Ipv6Addr) -> Option<Ipv4Addr> {
    let s = address.segments();
    let tail = || Ipv4Addr::from((u32::from(s[6]) << 16) | u32::from(s[7]));
    match s {
        [0, 0, 0, 0, 0, 0xffff | 0, _, _] => Some(tail()),
        [0x64, 0xff9b, 0, 0, 0, 0, _, _] => Some(tail()),
        [0x2002, high, low, ..] => Some(Ipv4Addr::from(
            (u32::from(high) << 16) | u32::from(low),
        )),
        _ => None,
    }
}

fn v4_in(address: Ipv4Addr, network: [u8; 4], prefix: u8) -> bool {
    Cidr {
        network: IpAddr::V4(network.into()),
        prefix,
    }
    .contains(IpAddr::V4(address))
}

/// Loopback, unspecified, private, shared, link-local, multicast, broadcast, documentation, and
/// reserved ranges.
fn blocked_v4(address: Ipv4Addr) -> bool {
    [
        ([0, 0, 0, 0], 8),
        ([10, 0, 0, 0], 8),
        ([100, 64, 0, 0], 10),
        ([127, 0, 0, 0], 8),
        ([169, 254, 0, 0], 16),
        ([172, 16, 0, 0], 12),
        ([192, 0, 0, 0], 24),
        ([192, 0, 2, 0], 24),
        ([192, 88, 99, 0], 24),
        ([192, 168, 0, 0], 16),
        ([198, 18, 0, 0], 15),
        ([198, 51, 100, 0], 24),
        ([203, 0, 113, 0], 24),
        ([224, 0, 0, 0], 4),
        ([240, 0, 0, 0], 4),
    ]
    .into_iter()
    .any(|(network, prefix)| v4_in(address, network, prefix))
}

fn blocked_v6(address: Ipv6Addr) -> bool {
    if let Some(inner) = embedded_ipv4(address) {
        return blocked_v4(inner);
    }
    let s = address.segments();
    // Everything outside global unicast (`2000::/3`) is loopback, unspecified, unique local,
    // link-local, multicast, or reserved.
    (s[0] & 0xe000) != 0x2000
        // Teredo, benchmarking, ORCHID, and the other IETF protocol assignments (2001::/23).
        || (s[0] == 0x2001 && s[1] < 0x0200)
        // Documentation.
        || (s[0] == 0x2001 && s[1] == 0x0db8)
        || (s[0] == 0x3fff && s[1] < 0x1000)
}

/// Whether a webhook may connect to `address`. A block of the policy covers an IPv6 address that
/// carries an IPv4 address when it covers either form.
pub fn is_allowed(address: IpAddr, policy: &AddressPolicy) -> bool {
    let inner = match address {
        IpAddr::V6(v6) => embedded_ipv4(v6).map(IpAddr::V4),
        IpAddr::V4(_) => None,
    };
    let covered = |blocks: &[Cidr]| {
        blocks
            .iter()
            .any(|block| block.contains(address) || inner.is_some_and(|ip| block.contains(ip)))
    };
    if covered(&policy.denied) {
        return false;
    }
    if covered(&policy.allowed) {
        return true;
    }
    match address {
        IpAddr::V4(v4) => !blocked_v4(v4),
        IpAddr::V6(v6) => !blocked_v6(v6),
    }
}
