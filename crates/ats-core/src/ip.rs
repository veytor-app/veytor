//! Which IP addresses are not global unicast: the one classifier behind the outbound address
//! rules of AI endpoints, SSO, and webhooks. Each caller adds its own policy on top.

/// Whether `ip` is anything but a global unicast address. This is an allow rule:
///
/// - IPv4: every address outside the special-purpose, multicast, and reserved blocks
///   ([`SPECIAL_IPV4`]);
/// - IPv6: `2000::/3` outside its special-purpose blocks ([`SPECIAL_IPV6`]).
///
/// An IPv4-mapped (`::ffff:0:0/96`), IPv4-compatible (`::/96`), or NAT64 (`64:ff9b::/96`)
/// address is checked as the IPv4 address it carries.
pub fn is_non_public_ip(ip: std::net::IpAddr) -> bool {
    use std::net::{IpAddr, Ipv4Addr};
    match ip {
        IpAddr::V4(v4) => SPECIAL_IPV4
            .iter()
            .any(|&(block, prefix)| (v4.to_bits() ^ block.to_bits()) >> (32 - prefix) == 0),
        IpAddr::V6(v6) => {
            if let [0, 0, 0, 0, 0, 0 | 0xffff, high, low] | [0x64, 0xff9b, 0, 0, 0, 0, high, low] =
                v6.segments()
            {
                let v4 = Ipv4Addr::from_bits(u32::from(high) << 16 | u32::from(low));
                return is_non_public_ip(IpAddr::V4(v4));
            }
            let bits = v6.to_bits();
            v6.segments()[0] & 0xe000 != 0x2000
                || SPECIAL_IPV6
                    .iter()
                    .any(|&(block, prefix)| (bits ^ block.to_bits()) >> (128 - prefix) == 0)
        }
    }
}

/// The IPv4 blocks that are not global unicast, or are reserved for a special purpose (IANA
/// special-purpose address registry).
const SPECIAL_IPV4: &[(std::net::Ipv4Addr, u32)] = {
    use std::net::Ipv4Addr;
    &[
        (Ipv4Addr::new(0, 0, 0, 0), 8),       // "this network"
        (Ipv4Addr::new(10, 0, 0, 0), 8),      // private
        (Ipv4Addr::new(100, 64, 0, 0), 10),   // shared (carrier-grade NAT)
        (Ipv4Addr::new(127, 0, 0, 0), 8),     // loopback
        (Ipv4Addr::new(169, 254, 0, 0), 16),  // link-local
        (Ipv4Addr::new(172, 16, 0, 0), 12),   // private
        (Ipv4Addr::new(192, 0, 0, 0), 24),    // IETF protocol assignments
        (Ipv4Addr::new(192, 0, 2, 0), 24),    // documentation
        (Ipv4Addr::new(192, 31, 196, 0), 24), // AS112
        (Ipv4Addr::new(192, 88, 99, 0), 24),  // 6to4 relay anycast
        (Ipv4Addr::new(192, 168, 0, 0), 16),  // private
        (Ipv4Addr::new(192, 175, 48, 0), 24), // AS112
        (Ipv4Addr::new(198, 18, 0, 0), 15),   // benchmarking
        (Ipv4Addr::new(198, 51, 100, 0), 24), // documentation
        (Ipv4Addr::new(203, 0, 113, 0), 24),  // documentation
        (Ipv4Addr::new(224, 0, 0, 0), 4),     // multicast
        (Ipv4Addr::new(240, 0, 0, 0), 4),     // reserved and broadcast
    ]
};

/// The special-purpose blocks inside `2000::/3`.
const SPECIAL_IPV6: &[(std::net::Ipv6Addr, u32)] = {
    use std::net::Ipv6Addr;
    &[
        // IETF protocol assignments: Teredo, benchmarking, ORCHID.
        (Ipv6Addr::new(0x2001, 0, 0, 0, 0, 0, 0, 0), 23),
        (Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 0), 32), // documentation
        (Ipv6Addr::new(0x2002, 0, 0, 0, 0, 0, 0, 0), 16),     // 6to4
        (Ipv6Addr::new(0x3fff, 0, 0, 0, 0, 0, 0, 0), 20),     // documentation
    ]
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_the_special_purpose_ranges_and_their_neighbours() {
        for (address, non_public) in [
            ("8.8.8.8", false),
            ("93.184.216.34", false),
            ("10.0.0.1", true),
            ("127.0.0.1", true),
            ("169.254.169.254", true),
            ("192.31.195.255", false),
            ("192.31.196.0", true),
            ("192.31.197.0", false),
            ("192.175.47.255", false),
            ("192.175.48.255", true),
            ("192.175.49.0", false),
            ("255.255.255.255", true),
            ("::1", true),
            ("::ffff:8.8.8.8", false),
            ("::ffff:10.0.0.1", true),
            ("64:ff9b::808:808", false),
            ("2001::1", true),
            ("2001:db8::1", true),
            ("2002:808:808::1", true),
            ("2606:4700::1111", false),
            ("3fff::1", true),
            ("fc00::1", true),
            ("fe80::1", true),
        ] {
            let ip = address.parse().unwrap();
            assert_eq!(is_non_public_ip(ip), non_public, "{address}");
        }
    }
}
