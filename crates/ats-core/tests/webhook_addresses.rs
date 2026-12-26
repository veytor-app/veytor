//! Which addresses and URLs a webhook accepts (MCP and webhooks spec §6.6), and the signature
//! and retry schedule (§6.5, §6.7).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;

use ats_core::webhooks::address::{AddressPolicy, Cidr, is_allowed};
use ats_core::webhooks::settings::{UrlRule, WebhookSettings};
use ats_core::webhooks::signing::{retry_delay, signature};
use proptest::prelude::*;

/// The blocked IPv4 ranges, restated from the spec and the IANA registry.
const BLOCKED_V4: [&str; 17] = [
    "0.0.0.0/8",
    "10.0.0.0/8",
    "100.64.0.0/10",
    "127.0.0.0/8",
    "169.254.0.0/16",
    "172.16.0.0/12",
    "192.0.0.0/24",
    "192.0.2.0/24",
    "192.31.196.0/24",
    "192.88.99.0/24",
    "192.168.0.0/16",
    "192.175.48.0/24",
    "198.18.0.0/15",
    "198.51.100.0/24",
    "203.0.113.0/24",
    "224.0.0.0/4",
    "240.0.0.0/4",
];

const BLOCKED_V6: [&str; 10] = [
    "::/128",
    "::1/128",
    "fc00::/7",
    "fe80::/10",
    "ff00::/8",
    "2001::/32",
    "2001:db8::/32",
    "2002::/16",
    "2001::/23",
    "3fff::/20",
];

fn cidr(text: &str) -> Cidr {
    text.parse().expect("a block")
}

/// An address inside `block`, with `host` filling the bits past the prefix.
fn inside(block: &str, host: u128) -> IpAddr {
    let (network, prefix) = block.split_once('/').expect("a prefix");
    let prefix: u32 = prefix.parse().expect("a number");
    match network.parse().expect("an address") {
        IpAddr::V4(network) => {
            let mask = u32::MAX.checked_shr(prefix).unwrap_or(0);
            Ipv4Addr::from(u32::from(network) | (host as u32 & mask)).into()
        }
        IpAddr::V6(network) => {
            let mask = u128::MAX.checked_shr(prefix).unwrap_or(0);
            Ipv6Addr::from(u128::from(network) | (host & mask)).into()
        }
    }
}

/// Every IPv6 form that carries `v4`.
fn carriers(v4: Ipv4Addr) -> [IpAddr; 4] {
    let bits = u128::from(u32::from(v4));
    [
        Ipv6Addr::from((0xffff_u128 << 32) | bits).into(),
        Ipv6Addr::from(bits).into(),
        Ipv6Addr::from((0x0064_ff9b_u128 << 96) | bits).into(),
        Ipv6Addr::from((0x2002_u128 << 112) | (bits << 80)).into(),
    ]
}

proptest! {
    #[test]
    fn every_blocked_range_is_refused_unless_the_operator_allows_it(
        block in prop::sample::select(BLOCKED_V4.to_vec()),
        host in any::<u128>(),
    ) {
        let address = inside(block, host);
        let IpAddr::V4(v4) = address else { unreachable!() };
        let none = AddressPolicy::default();
        let allowed = AddressPolicy { allowed: vec![cidr(block)], denied: Vec::new() };
        for form in std::iter::once(address).chain(carriers(v4)) {
            // `::` and `::1` are IPv6 addresses of their own, blocked either way.
            prop_assert!(!is_allowed(form, &none), "{form}");
            prop_assert!(is_allowed(form, &allowed), "{form}");
        }
    }

    #[test]
    fn every_blocked_ipv6_range_is_refused_unless_the_operator_allows_it(
        block in prop::sample::select(BLOCKED_V6.to_vec()),
        host in any::<u128>(),
    ) {
        let address = inside(block, host);
        prop_assert!(!is_allowed(address, &AddressPolicy::default()), "{address}");
        let allowed = AddressPolicy { allowed: vec![cidr(block)], denied: Vec::new() };
        prop_assert!(is_allowed(address, &allowed), "{address}");
    }

    #[test]
    fn the_denylist_wins_over_the_allowlist(address in any::<[u8; 4]>()) {
        let address = IpAddr::from(address);
        let everything = vec![cidr("0.0.0.0/0")];
        let policy = AddressPolicy { allowed: everything.clone(), denied: everything };
        prop_assert!(!is_allowed(address, &policy));
    }
}

#[test]
fn public_addresses_are_accepted() {
    for address in [
        "93.184.216.34",
        "8.8.8.8",
        "2606:4700::1111",
        "::ffff:8.8.8.8",
        "64:ff9b::808:808",
    ] {
        let address = address.parse().unwrap();
        assert!(is_allowed(address, &AddressPolicy::default()), "{address}");
    }
}

/// AS112 and every 6to4 address are refused like for AI and SSO endpoints, also a 6to4 address
/// that carries a public IPv4 address. The operator's lists still decide.
#[test]
fn special_purpose_ranges_need_the_allowlist() {
    for (address, block) in [
        ("192.31.196.1", "192.31.196.0/24"),
        ("192.175.48.1", "192.175.48.0/24"),
        ("2002:808:808::1", "2002::/16"),
    ] {
        let address: IpAddr = address.parse().unwrap();
        assert!(!is_allowed(address, &AddressPolicy::default()), "{address}");
        let allowed = AddressPolicy {
            allowed: vec![cidr(block)],
            denied: Vec::new(),
        };
        assert!(is_allowed(address, &allowed), "{address}");
    }
    let policy = AddressPolicy {
        allowed: vec![cidr("2002::/16")],
        denied: vec![cidr("8.8.8.0/24")],
    };
    assert!(!is_allowed("2002:808:808::1".parse().unwrap(), &policy));
}

fn settings(variables: &[(&str, &str)]) -> WebhookSettings {
    WebhookSettings::from_lookup(|name| {
        variables
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| (*value).to_owned())
    })
    .expect("valid settings")
}

#[test]
fn urls_are_accepted_or_refused_by_rule() {
    let strict = settings(&[("PUBLIC_ORIGIN", "https://ats.example.com")]);
    let long = format!("https://hooks.example.com/{}", "a".repeat(2048));
    for (url, expected) in [
        ("https://hooks.example.com/path?q=1", None),
        ("https://93.184.216.34:8443/", None),
        ("https://ats.example.com:8443/", None),
        ("http://hooks.example.com/", Some(UrlRule::Scheme)),
        ("/relative", Some(UrlRule::Scheme)),
        ("https://u@hooks.example.com/", Some(UrlRule::Userinfo)),
        (long.as_str(), Some(UrlRule::Length)),
        ("https://10.1.2.3/", Some(UrlRule::BlockedAddress)),
        ("https://[fd00::1]/", Some(UrlRule::BlockedAddress)),
        ("https://ATS.example.com/hook", Some(UrlRule::OwnOrigin)),
        ("https://ats.example.com.:443/", Some(UrlRule::OwnOrigin)),
    ] {
        assert_eq!(strict.check(url).err(), expected, "{url}");
    }
    let open = settings(&[
        ("WEBHOOK_ALLOW_HTTP", "true"),
        ("WEBHOOK_ALLOWED_CIDRS", "127.0.0.0/8, 10.0.0.0/8"),
        ("WEBHOOK_DENIED_CIDRS", "10.9.0.0/16"),
    ]);
    assert!(open.check("http://127.0.0.1:9000/").is_ok());
    assert_eq!(
        open.check("http://10.9.0.1/").err(),
        Some(UrlRule::BlockedAddress)
    );
}

#[test]
fn an_unreadable_setting_refuses_to_start() {
    for (name, value) in [
        ("WEBHOOK_ALLOW_HTTP", "yes"),
        ("WEBHOOK_ALLOWED_CIDRS", "10.0.0.0/33"),
        ("WEBHOOK_DENIED_CIDRS", "intranet"),
    ] {
        let result = WebhookSettings::from_lookup(|key| (key == name).then(|| value.to_owned()));
        assert!(result.is_err(), "{name}={value}");
    }
}

#[test]
fn the_signature_covers_the_time_and_the_exact_bytes() {
    // Computed with `printf '1700000000.{"a":1}' | openssl dgst -sha256 -hmac whsec_test`.
    assert_eq!(
        signature(b"whsec_test", 1_700_000_000, br#"{"a":1}"#),
        "t=1700000000,v1=38877139021993b830af32feea6e18a8da83eb2f6e49ee50bd9e4cf4ca4d3789"
    );
}

proptest! {
    #[test]
    fn the_retry_delay_stays_inside_the_jitter_bounds(attempt in 1i32..8, jitter in any::<u16>()) {
        let minutes = [1u64, 4, 16, 64, 256, 360, 360][attempt as usize - 1];
        let base = Duration::from_secs(minutes * 60);
        let delay = retry_delay(attempt, jitter, None);
        prop_assert!(delay >= base && delay <= base + base / 5);
        let longer = retry_delay(attempt, jitter, Some(Duration::from_secs(1_000_000)));
        prop_assert!(longer >= Duration::from_secs(21_600));
        prop_assert!(longer <= Duration::from_secs(25_920));
    }
}
