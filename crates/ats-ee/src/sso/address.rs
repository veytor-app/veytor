//! The address policy of the identity-provider calls (spec §9.2.5).
//!
//! Every URL the API fetches for SSO must be `https`, and its host must not resolve to a
//! refused address, unless `SSO_ALLOW_PRIVATE_ISSUERS=true`. The check is enforced at the
//! connection: the client's DNS resolver drops every refused address and fails when none is
//! left, so DNS rebinding cannot get past it, and an IP-literal host is checked before the
//! request. A proxy from the environment is never used.

use std::net::{IpAddr, SocketAddr};

use ats_core::ai::adapters::is_non_public_ip;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};

/// Whether a URL's scheme is allowed: `https` always; `http` only for a loopback host, and only
/// when private issuers are allowed.
pub fn scheme_allowed(scheme: &str, host: Option<&str>, allow_private: bool) -> bool {
    match scheme {
        "https" => true,
        "http" => allow_private && host.is_some_and(is_loopback_host),
        _ => false,
    }
}

/// A host name that names the loopback interface.
pub fn is_loopback_host(host: &str) -> bool {
    let host = host.trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost")
        || host.to_ascii_lowercase().ends_with(".localhost")
        || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// An IP-literal host in a refused range, when private issuers are not allowed.
pub fn literal_refused(host: &str, allow_private: bool) -> bool {
    if allow_private {
        return false;
    }
    let host = host.trim_start_matches('[').trim_end_matches(']');
    host.parse::<IpAddr>().is_ok_and(is_non_public_ip)
}

/// The addresses a lookup may keep: every address when private issuers are allowed, otherwise
/// the public ones only.
pub fn permitted_addresses(
    addresses: impl IntoIterator<Item = SocketAddr>,
    allow_private: bool,
) -> Vec<SocketAddr> {
    addresses
        .into_iter()
        .filter(|address| allow_private || !is_non_public_ip(address.ip()))
        .collect()
}

/// The DNS resolver of the restricted client: it keeps only the public addresses of a name and
/// fails when none is left.
#[derive(Debug)]
pub struct RefusingResolver;

impl Resolve for RefusingResolver {
    fn resolve(&self, name: Name) -> Resolving {
        Box::pin(async move {
            let found = tokio::net::lookup_host((name.as_str(), 0)).await?;
            let kept = permitted_addresses(found, false);
            if kept.is_empty() {
                return Err("no permitted address".into());
            }
            Ok(Box::new(kept.into_iter()) as Addrs)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn address(value: &str) -> SocketAddr {
        value.parse().unwrap()
    }

    #[test]
    fn every_refused_range_is_refused() {
        for value in [
            "127.0.0.1:443",
            "10.1.2.3:443",
            "172.16.0.1:443",
            "192.168.1.1:443",
            "169.254.169.254:443",
            "100.64.0.1:443",
            "0.0.0.0:443",
            "224.0.0.1:443",
            "255.255.255.255:443",
            "[::1]:443",
            "[fd00::1]:443",
            "[fe80::1]:443",
            "[::]:443",
            "[ff02::1]:443",
            "[::ffff:127.0.0.1]:443",
            "[::ffff:10.0.0.1]:443",
            "198.18.0.1:443",
            "240.0.0.1:443",
            "192.0.2.1:443",
            "[::10.0.0.1]:443",
            "[64:ff9b::a00:1]:443",
            "[64:ff9b:1::a00:1]:443",
            "[fec0::1]:443",
            "[2001::1]:443",
            "[2001:db8::1]:443",
            "[2002:a00:1::1]:443",
            "[3fff::1]:443",
        ] {
            assert!(
                is_non_public_ip(address(value).ip()),
                "{value} must be refused"
            );
        }
        for value in [
            "93.184.216.34:443",
            "[2606:2800:220:1:248:1893:25c8:1946]:443",
            "[64:ff9b::5db8:d822]:443",
        ] {
            assert!(
                !is_non_public_ip(address(value).ip()),
                "{value} must be public"
            );
        }
    }

    #[test]
    fn a_mixed_lookup_keeps_only_the_public_address() {
        let kept = permitted_addresses(
            [
                address("127.0.0.1:80"),
                address("93.184.216.34:80"),
                address("[::1]:80"),
                address("[2606:2800:220:1:248:1893:25c8:1946]:80"),
            ],
            false,
        );
        assert_eq!(
            kept,
            vec![
                address("93.184.216.34:80"),
                address("[2606:2800:220:1:248:1893:25c8:1946]:80")
            ]
        );
    }

    #[test]
    fn an_all_refused_lookup_is_empty() {
        assert!(
            permitted_addresses([address("127.0.0.1:80"), address("[::1]:80")], false).is_empty()
        );
    }

    #[test]
    fn allowing_private_issuers_keeps_every_address() {
        let addresses = [address("127.0.0.1:80"), address("93.184.216.34:80")];
        assert_eq!(permitted_addresses(addresses, true), addresses.to_vec());
    }

    #[test]
    fn http_is_only_for_a_loopback_host_when_allowed() {
        assert!(scheme_allowed("http", Some("127.0.0.1"), true));
        assert!(scheme_allowed("http", Some("localhost"), true));
        assert!(!scheme_allowed("http", Some("127.0.0.1"), false));
        assert!(!scheme_allowed("http", Some("93.184.216.34"), true));
        assert!(scheme_allowed("https", Some("93.184.216.34"), false));
        assert!(!scheme_allowed("ftp", Some("93.184.216.34"), true));
    }

    #[test]
    fn an_ip_literal_is_refused_by_its_range() {
        assert!(literal_refused("127.0.0.1", false));
        assert!(literal_refused("[::ffff:127.0.0.1]", false));
        assert!(literal_refused("[64:ff9b::a9fe:a9fe]", false));
        assert!(literal_refused("[fec0::1]", false));
        assert!(!literal_refused("[64:ff9b::5db8:d822]", false));
        assert!(!literal_refused("93.184.216.34", false));
        assert!(!literal_refused("127.0.0.1", true));
        assert!(!literal_refused("identity.example.com", false));
    }
}
