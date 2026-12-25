//! The real provider adapters (spec §5.6): OpenAI-compatible, Anthropic, Gemini, and Ollama.
//!
//! Each adapter turns one [`ProviderRequest`](crate::ai::provider::ProviderRequest) into the
//! provider's native request, with its native structured-output feature, sends it through the
//! shared [`ProviderHttp`] client, and maps the answer:
//!
//! - a success becomes the answer text with the usage and the model the provider reported;
//! - a failure becomes an [`LlmError`] chosen by the HTTP status and the provider's
//!   machine-readable error type only. The provider's error message is never read into an
//!   error or a log line.
//!
//! The API key goes only in the provider's documented header, marked sensitive, and never in a
//! URL. Adapters never retry: the gateway does, on the injectable clock.

pub mod anthropic;
pub mod gemini;
pub mod ollama;
pub mod openai;

use crate::ai::provider::ProviderRequest;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use reqwest::header::{CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue, RETRY_AFTER};
use serde_json::Value;

pub use anthropic::AnthropicProvider;
pub use gemini::GeminiProvider;
pub use ollama::OllamaProvider;
pub use openai::OpenAiCompatibleProvider;

use crate::ai::clock::{self, Clock};
use crate::ai::credentials::ProviderConfig;
use crate::ai::provider::{LlmProvider, ProviderKind};
use crate::ai::{FakeProvider, LlmError, TokenUsage};

/// The largest response body an adapter reads. A larger answer fails as `ProviderUnavailable`.
pub const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;

/// How long opening a connection to a provider may take. The whole request is bounded by the
/// gateway's request timeout.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// The HTTP client cannot be built (for example, no usable TLS root certificate).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the HTTP client for the LLM providers cannot be built")]
pub struct HttpClientError;

/// The HTTP client shared by every adapter. Cheap to clone.
///
/// TLS is rustls with the operating system's root certificates. Redirects are never followed,
/// so a key header can never be replayed to another host.
#[derive(Clone)]
pub struct ProviderHttp {
    client: reqwest::Client,
    clock: Arc<dyn Clock>,
    private_http: reqwest::Client,
    egress: Option<Arc<Egress>>,
}

/// The egress policy for an endpoint an organization stored (`LLM_PRIVATE_ENDPOINTS=deny`).
///
/// The policy is decided by where the endpoint came from, never by comparing URLs: a request
/// for a stored `base_url` ([`ProviderConfig::has_stored_endpoint`]) connects directly, with no
/// proxy, through a resolver that drops every non-public address, and an IP-literal host gets
/// the same check before any connection. The operator's `LLM_BASE_URL` and a provider default
/// use the shared client.
struct Egress {
    restricted: reqwest::Client,
}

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

#[derive(Clone, Copy)]
enum AddressPolicy {
    Public,
    Private,
}

impl AddressPolicy {
    fn filter_answers(
        self,
        answers: impl IntoIterator<Item = std::net::SocketAddr>,
    ) -> Vec<std::net::SocketAddr> {
        answers
            .into_iter()
            .filter(|addr| self.permits(addr.ip()))
            .collect()
    }

    fn permits(self, ip: std::net::IpAddr) -> bool {
        if matches!(self, Self::Public) {
            return !is_non_public_ip(ip);
        }
        match ip.to_canonical() {
            std::net::IpAddr::V4(v) => {
                v.is_private()
                    || v.is_loopback()
                    || v.is_link_local()
                    || (v.octets()[0] == 100 && v.octets()[1] & 0xc0 == 64)
            }
            std::net::IpAddr::V6(v) => {
                v.is_loopback() || v.is_unique_local() || v.is_unicast_link_local()
            }
        }
    }
}

impl reqwest::dns::Resolve for AddressPolicy {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let policy = *self;
        Box::pin(async move {
            let found = tokio::net::lookup_host((name.as_str(), 0)).await?;
            let kept = policy.filter_answers(found);
            if kept.is_empty() {
                return Err("no permitted address".into());
            }
            Ok(Box::new(kept.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

impl fmt::Debug for ProviderHttp {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderHttp").finish_non_exhaustive()
    }
}

impl ProviderHttp {
    /// The production client. It honours the standard proxy variables (`HTTPS_PROXY`,
    /// `NO_PROXY`, …), for deployments whose egress goes through a proxy.
    pub fn new(clock: Arc<dyn Clock>) -> Result<Self, HttpClientError> {
        Self::build(reqwest::Client::builder(), clock)
    }

    /// A client that ignores the proxy variables and connects directly. Tests use it, so a
    /// proxy set on the host can never route a test request off the loopback interface.
    pub fn direct(clock: Arc<dyn Clock>) -> Result<Self, HttpClientError> {
        Self::build(reqwest::Client::builder().no_proxy(), clock)
    }

    fn build(
        builder: reqwest::ClientBuilder,
        clock: Arc<dyn Clock>,
    ) -> Result<Self, HttpClientError> {
        let client = builder
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(CONNECT_TIMEOUT)
            .user_agent(concat!("veytor/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|_| HttpClientError)?;
        Ok(Self {
            client,
            clock,
            private_http: Self::restricted(AddressPolicy::Private)?,
            egress: None,
        })
    }

    /// Applies `LLM_PRIVATE_ENDPOINTS=deny` to stored endpoints.
    pub fn deny_private_endpoints(mut self) -> Result<Self, HttpClientError> {
        self.egress = Some(Arc::new(Egress {
            restricted: Self::restricted(AddressPolicy::Public)?,
        }));
        Ok(self)
    }

    fn restricted(policy: AddressPolicy) -> Result<reqwest::Client, HttpClientError> {
        reqwest::Client::builder()
            .no_proxy()
            .dns_resolver(Arc::new(policy))
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(CONNECT_TIMEOUT)
            .user_agent(concat!("veytor/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|_| HttpClientError)
    }

    /// The client for `url`; a refused endpoint fails before any connection. `stored` is
    /// whether an organization stored the endpoint.
    fn client_for(&self, url: &str, stored: bool) -> Result<&reqwest::Client, LlmError> {
        if !stored {
            return Ok(&self.client);
        };
        let parsed = reqwest::Url::parse(url).map_err(|_| LlmError::NotConfigured)?;
        let literal = parsed
            .host_str()
            .map(|host| host.trim_start_matches('[').trim_end_matches(']'))
            .and_then(|host| host.parse::<std::net::IpAddr>().ok());
        // Keep plaintext off proxies and filter the actual connection addresses, even
        // when the operator permits private endpoints and DNS changes between calls.
        if parsed.scheme() == "http" {
            if self.egress.is_some()
                || literal.is_some_and(|ip| !AddressPolicy::Private.permits(ip))
            {
                return Err(LlmError::ProviderUnavailable);
            }
            return Ok(&self.private_http);
        }
        let Some(egress) = &self.egress else {
            return Ok(&self.client);
        };
        if literal.is_some_and(is_non_public_ip) {
            return Err(LlmError::ProviderUnavailable);
        }
        Ok(&egress.restricted)
    }

    /// Posts `body` as JSON and reads the reply, at most [`MAX_RESPONSE_BYTES`].
    pub(crate) async fn post_json(
        &self,
        url: &str,
        stored: bool,
        mut headers: HeaderMap,
        body: &Value,
    ) -> Result<Reply, LlmError> {
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        let body =
            serde_json::to_vec(body).map_err(|_| LlmError::ProviderRejected { status: 0 })?;
        let mut response = self
            .client_for(url, stored)?
            .post(url)
            .headers(headers)
            .body(body)
            .send()
            .await
            .map_err(transport_error)?;
        let status = response.status().as_u16();
        let retry_after = response
            .headers()
            .get(RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| parse_retry_after(value, self.clock.now()));
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(transport_error)? {
            if bytes.len() + chunk.len() > MAX_RESPONSE_BYTES {
                return Err(LlmError::ProviderUnavailable);
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(Reply {
            status,
            retry_after,
            body: bytes,
        })
    }
}

/// A `reqwest` failure. Its text (which may contain the URL) is never kept.
fn transport_error(err: reqwest::Error) -> LlmError {
    if err.is_timeout() {
        LlmError::Timeout
    } else if err.is_builder() {
        // An unusable base URL: a configuration problem, not a provider failure.
        LlmError::NotConfigured
    } else {
        LlmError::ProviderUnavailable
    }
}

/// One HTTP answer from a provider.
pub(crate) struct Reply {
    pub status: u16,
    /// The `Retry-After` header, as a duration from now.
    pub retry_after: Option<Duration>,
    pub body: Vec<u8>,
}

impl Reply {
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// The body as JSON, or `ProviderUnavailable` when a success body is not JSON.
    pub fn json(&self) -> Result<Value, LlmError> {
        serde_json::from_slice(&self.body).map_err(|_| LlmError::ProviderUnavailable)
    }

    /// The body as JSON, or `Null` (error bodies are often HTML from a proxy).
    pub fn json_or_null(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
}

/// What a provider's error body says, by its machine-readable type only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ErrorHint {
    None,
    /// The provider says the key is missing, invalid, or not allowed.
    Authentication,
    /// The account is out of credit: retrying cannot help.
    QuotaExhausted,
}

/// Maps a failed HTTP answer to an [`LlmError`].
pub(crate) fn status_error(
    provider: ProviderKind,
    status: u16,
    retry_after: Option<Duration>,
    hint: ErrorHint,
) -> LlmError {
    tracing::warn!(
        provider = provider.as_str(),
        status,
        "llm provider answered with an error status"
    );
    match (status, hint) {
        (_, ErrorHint::Authentication) | (401 | 403, _) => LlmError::AuthenticationFailed,
        (429, ErrorHint::QuotaExhausted) => LlmError::ProviderRejected { status },
        (429, _) => LlmError::ProviderRateLimited { retry_after },
        (408, _) => LlmError::Timeout,
        (500..=599, _) => LlmError::ProviderUnavailable,
        _ => LlmError::ProviderRejected { status },
    }
}

/// Parses a `Retry-After` value: a number of seconds, or an HTTP date (RFC 9110 §10.2.3).
/// A date in the past gives zero.
pub fn parse_retry_after(value: &str, now: Timestamp) -> Option<Duration> {
    let value = value.trim();
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    let at = jiff::fmt::rfc2822::DateTimeParser::new()
        .parse_timestamp(value)
        .ok()?;
    Some(clock::until(now, at))
}

/// A header value holding a key, marked sensitive so `reqwest` and `http` never print it.
/// A key that is not a valid header value is a configuration error.
pub(crate) fn key_header(name: HeaderName, key: &str, prefix: &str) -> Result<HeaderMap, LlmError> {
    let mut value =
        HeaderValue::from_str(&format!("{prefix}{key}")).map_err(|_| LlmError::NotConfigured)?;
    value.set_sensitive(true);
    let mut headers = HeaderMap::new();
    headers.insert(name, value);
    Ok(headers)
}

/// The organization's base URL, or the provider's documented one, without a trailing slash.
pub(crate) fn base_url<'a>(config: &'a ProviderConfig, default: &'a str) -> &'a str {
    config
        .base_url
        .as_deref()
        .unwrap_or(default)
        .trim_end_matches('/')
}

/// Percent-encodes `segment` for use as one URL path segment (RFC 3986 unreserved characters
/// stay as they are), so a model name can never change the path or add a query.
pub(crate) fn path_segment(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// A token count reported by a provider. Anything that is not a non-negative number counts as
/// zero; a number too large for `u64` saturates (the gateway caps it before settling).
pub(crate) fn tokens(value: Option<&Value>) -> u64 {
    match value {
        Some(Value::Number(number)) => number.as_u64().unwrap_or_else(|| {
            // Negative integers and floats; `as` saturates and maps negatives to zero.
            number.as_f64().map_or(0, |f| f as u64)
        }),
        _ => 0,
    }
}

/// Usage from two token fields of a JSON body, by JSON pointer.
pub(crate) fn usage_at(body: &Value, input: &[&str], output: &[&str]) -> TokenUsage {
    let sum = |pointers: &[&str]| {
        pointers
            .iter()
            .map(|p| tokens(body.pointer(p)))
            .fold(0_u64, u64::saturating_add)
    };
    TokenUsage {
        input: sum(input),
        output: sum(output),
    }
}

/// One embedding vector from a JSON array of numbers; `None` when any value is not a number.
pub(crate) fn vector(value: &Value) -> Option<Vec<f32>> {
    value
        .as_array()?
        .iter()
        .map(|v| v.as_f64().map(|f| f as f32))
        .collect()
}

/// The adapter for `kind`. [`ProviderKind::Fake`] gets a fresh [`FakeProvider`].
pub fn adapter_for(kind: ProviderKind, http: &ProviderHttp) -> Arc<dyn LlmProvider> {
    match kind {
        ProviderKind::OpenAiCompatible => Arc::new(OpenAiCompatibleProvider::new(http.clone())),
        ProviderKind::Anthropic => Arc::new(AnthropicProvider::new(http.clone())),
        ProviderKind::Gemini => Arc::new(GeminiProvider::new(http.clone())),
        ProviderKind::Ollama => Arc::new(OllamaProvider::new(http.clone())),
        ProviderKind::Fake => Arc::new(FakeProvider::new()),
    }
}

/// The base URL each adapter uses when the configuration has none: the provider's documented
/// endpoint. Ollama runs next to Veytor, so its documented default is local plain HTTP.
pub fn default_base_url(kind: ProviderKind) -> Option<&'static str> {
    match kind {
        ProviderKind::OpenAiCompatible => Some(openai::DEFAULT_BASE_URL),
        ProviderKind::Anthropic => Some(anthropic::DEFAULT_BASE_URL),
        ProviderKind::Gemini => Some(gemini::DEFAULT_BASE_URL),
        ProviderKind::Ollama => Some(ollama::DEFAULT_BASE_URL),
        ProviderKind::Fake => None,
    }
}

/// The answer of an adapter without image input, given before any network call (spec §7.2).
pub(crate) fn refuse_image(request: &ProviderRequest) -> Result<(), LlmError> {
    if request.image.is_some() {
        return Err(LlmError::Unsupported {
            capability: "vision",
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn stored_plaintext_never_selects_a_public_transport() {
        let http = ProviderHttp::direct(Arc::new(crate::ai::SystemClock)).unwrap();
        for client in [http.clone(), http.deny_private_endpoints().unwrap()] {
            for url in [
                "http://192.0.2.1/v1",
                "http://[2001:db8::1]/",
                "http://[::ffff:192.0.2.1]/",
            ] {
                assert!(matches!(
                    client.client_for(url, true),
                    Err(LlmError::ProviderUnavailable)
                ));
                assert!(client.client_for(url, false).is_ok());
            }
        }
    }

    proptest::proptest! {
        #[test]
        fn stored_plaintext_rejects_public_literals_even_with_private_opt_in(
            suffix in proptest::prelude::any::<[u8; 3]>(),
            port in 1u16..=u16::MAX,
        ) {
            let http = ProviderHttp::direct(Arc::new(crate::ai::SystemClock)).unwrap();
            let [a,b,c] = suffix;
            let ip = format!("8.{a}.{b}.{c}");
            for host in [ip.clone(), format!("[::ffff:{ip}]")] {
                let url = format!("http://{host}:{port}/v1");
                proptest::prop_assert!(matches!(http.client_for(&url, true), Err(LlmError::ProviderUnavailable)));
            }
        }
    }

    #[test]
    fn public_dns_answers_exclude_private_and_mapped_private_addresses() {
        let public = "8.8.8.8:443".parse().unwrap();
        let private = "10.1.2.3:443".parse().unwrap();
        let mapped = "[::ffff:8.8.8.8]:443".parse().unwrap();
        let loopback = "[::ffff:127.0.0.1]:443".parse().unwrap();
        assert_eq!(
            AddressPolicy::Public.filter_answers([private, public, loopback, mapped]),
            [public, mapped]
        );
    }

    /// One address or more of every range an organization's endpoint must never reach.
    const NOT_GLOBAL_UNICAST: &[&str] = &[
        "0.0.0.1",
        "10.0.0.1",
        "100.64.0.1",
        "127.0.0.1",
        "169.254.169.254",
        "172.16.0.1",
        "192.0.0.8",
        "192.0.2.1",
        "192.31.196.1",
        "192.88.99.1",
        "192.168.1.1",
        "192.175.48.1",
        "198.18.0.1",
        "198.19.255.254",
        "198.51.100.1",
        "203.0.113.1",
        "224.0.0.1",
        "240.0.0.1",
        "255.255.255.255",
        // IPv4-compatible.
        "::",
        "::1",
        "::10.0.0.1",
        "::127.0.0.1",
        // IPv4-mapped.
        "::ffff:10.0.0.1",
        "::ffff:198.18.0.1",
        // NAT64, well-known and local-use.
        "64:ff9b::10.0.0.1",
        "64:ff9b::169.254.169.254",
        "64:ff9b::240.0.0.1",
        "64:ff9b:1::8.8.8.8",
        // IPv4-translated, discard, and segment routing.
        "::ffff:0:8.8.8.8",
        "100::1",
        "5f00::1",
        // Special-purpose blocks inside 2000::/3.
        "2001::1",
        "2001:2::1",
        "2001:1ff:ffff::1",
        "2001:db8::1",
        "2002:a00:1::1",
        "3fff::1",
        "3fff:fff:ffff::1",
        // Unique-local, link-local, site-local, multicast, and unassigned.
        "fc00::1",
        "fe80::1",
        "fec0::1",
        "feff::1",
        "ff02::1",
        "4000::1",
    ];

    const GLOBAL_UNICAST: &[&str] = &[
        "8.8.8.8",
        "93.184.216.34",
        "100.128.0.1",
        "198.17.255.255",
        "198.20.0.1",
        "223.255.255.254",
        "::8.8.8.8",
        "::ffff:8.8.8.8",
        "64:ff9b::8.8.8.8",
        "2001:200::1",
        "2001:4860:4860::8888",
        "2606:2800:220:1:248:1893:25c8:1946",
        "3fff:1000::1",
    ];

    fn stored_https(ip: std::net::IpAddr) -> String {
        format!("https://{}/v1", std::net::SocketAddr::new(ip, 443))
    }

    #[test]
    fn a_stored_literal_outside_global_unicast_selects_no_client() {
        let http = ProviderHttp::direct(Arc::new(crate::ai::SystemClock))
            .unwrap()
            .deny_private_endpoints()
            .unwrap();
        for value in NOT_GLOBAL_UNICAST {
            let url = stored_https(value.parse().unwrap());
            assert!(
                matches!(
                    http.client_for(&url, true),
                    Err(LlmError::ProviderUnavailable)
                ),
                "{value}"
            );
        }
        for value in GLOBAL_UNICAST {
            let url = stored_https(value.parse().unwrap());
            assert!(http.client_for(&url, true).is_ok(), "{value}");
        }
    }

    #[test]
    fn public_dns_answers_keep_global_unicast_only() {
        let answer = |value: &&str| std::net::SocketAddr::new(value.parse().unwrap(), 443);
        for value in NOT_GLOBAL_UNICAST {
            assert!(
                AddressPolicy::Public
                    .filter_answers([answer(value)])
                    .is_empty(),
                "{value}"
            );
        }
        let public: Vec<_> = GLOBAL_UNICAST.iter().map(answer).collect();
        assert_eq!(AddressPolicy::Public.filter_answers(public.clone()), public);
    }

    #[test]
    fn a_stored_default_provider_origin_is_refused_before_any_connection() {
        // Ollama's documented endpoint: stored by an organization, it is a stored endpoint
        // like any other. Nothing here depends on whether its port is in use.
        let http = ProviderHttp::direct(Arc::new(crate::ai::SystemClock))
            .unwrap()
            .deny_private_endpoints()
            .unwrap();
        let url = "http://localhost:11434";
        assert!(matches!(
            http.client_for(url, true),
            Err(LlmError::ProviderUnavailable)
        ));
        assert!(http.client_for(url, false).is_ok());
    }

    proptest::proptest! {
        #[test]
        fn an_embedded_ipv4_address_is_checked_as_ipv4(
            v4 in proptest::prelude::any::<std::net::Ipv4Addr>(),
        ) {
            let [a, b, c, d] = v4.octets();
            let high = u16::from_be_bytes([a, b]);
            let low = u16::from_be_bytes([c, d]);
            let expected = is_non_public_ip(v4.into());
            for embedded in [
                v4.to_ipv6_mapped(),
                std::net::Ipv6Addr::new(0, 0, 0, 0, 0, 0, high, low),
                std::net::Ipv6Addr::new(0x64, 0xff9b, 0, 0, 0, 0, high, low),
            ] {
                proptest::prop_assert_eq!(is_non_public_ip(embedded.into()), expected);
            }
        }

        #[test]
        fn ipv6_outside_the_global_unicast_block_needs_an_embedded_ipv4_form(
            segments in proptest::prelude::any::<[u16; 8]>(),
        ) {
            let ip = std::net::Ipv6Addr::from(segments);
            let embedded = matches!(
                segments,
                [0, 0, 0, 0, 0, 0 | 0xffff, _, _] | [0x64, 0xff9b, 0, 0, 0, 0, _, _]
            );
            if segments[0] & 0xe000 != 0x2000 && !embedded {
                proptest::prop_assert!(is_non_public_ip(ip.into()));
            }
        }
    }

    #[test]
    fn plaintext_dns_answers_never_include_a_public_fallback() {
        let public = "8.8.8.8:80".parse().unwrap();
        let private = "10.1.2.3:80".parse().unwrap();
        let mapped = "[::ffff:8.8.8.8]:80".parse().unwrap();
        let policy = AddressPolicy::Private;
        assert!(policy.filter_answers([public, mapped]).is_empty());
        assert_eq!(policy.filter_answers([public, private, mapped]), [private]);
    }

    fn at(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    #[test]
    fn retry_after_accepts_seconds_and_http_dates() {
        let now = at("2026-11-30T10:15:30Z");
        assert_eq!(parse_retry_after(" 7 ", now), Some(Duration::from_secs(7)));
        assert_eq!(
            parse_retry_after("Mon, 30 Nov 2026 10:15:42 GMT", now),
            Some(Duration::from_secs(12))
        );
        assert_eq!(
            parse_retry_after("Mon, 30 Nov 2026 10:00:00 GMT", now),
            Some(Duration::ZERO),
            "a date in the past means retry now"
        );
        assert_eq!(parse_retry_after("soon", now), None);
        assert_eq!(parse_retry_after("-3", now), None);
    }

    #[test]
    fn statuses_map_by_code_and_hint_only() {
        let kind = ProviderKind::OpenAiCompatible;
        let secs = Some(Duration::from_secs(3));
        assert!(matches!(
            status_error(kind, 401, None, ErrorHint::None),
            LlmError::AuthenticationFailed
        ));
        assert!(matches!(
            status_error(kind, 403, None, ErrorHint::None),
            LlmError::AuthenticationFailed
        ));
        assert!(matches!(
            status_error(kind, 400, None, ErrorHint::Authentication),
            LlmError::AuthenticationFailed
        ));
        assert!(matches!(
            status_error(kind, 429, secs, ErrorHint::None),
            LlmError::ProviderRateLimited { retry_after } if retry_after == secs
        ));
        assert!(matches!(
            status_error(kind, 429, secs, ErrorHint::QuotaExhausted),
            LlmError::ProviderRejected { status: 429 }
        ));
        assert!(matches!(
            status_error(kind, 408, None, ErrorHint::None),
            LlmError::Timeout
        ));
        for status in [500, 502, 503, 529] {
            assert!(matches!(
                status_error(kind, status, None, ErrorHint::None),
                LlmError::ProviderUnavailable
            ));
        }
        assert!(matches!(
            status_error(kind, 404, None, ErrorHint::None),
            LlmError::ProviderRejected { status: 404 }
        ));
    }

    #[test]
    fn path_segments_cannot_escape_the_path() {
        assert_eq!(path_segment("gemini-2.0-flash"), "gemini-2.0-flash");
        assert_eq!(path_segment("a/../b?key=x#f"), "a%2F..%2Fb%3Fkey%3Dx%23f");
    }

    #[test]
    fn token_counts_are_lenient_and_saturate() {
        assert_eq!(tokens(Some(&json!(12))), 12);
        assert_eq!(tokens(Some(&json!(-5))), 0);
        assert_eq!(tokens(Some(&json!(1e300))), u64::MAX);
        assert_eq!(tokens(Some(&json!("12"))), 0);
        assert_eq!(tokens(None), 0);
        let body = json!({"u": {"a": u64::MAX, "b": 1, "c": 2}});
        assert_eq!(
            usage_at(&body, &["/u/a", "/u/b"], &["/u/c", "/u/missing"]),
            TokenUsage {
                input: u64::MAX,
                output: 2
            }
        );
    }

    #[test]
    fn production_defaults_are_the_documented_endpoints() {
        for kind in ProviderKind::ALL {
            let Some(url) = default_base_url(kind) else {
                assert_eq!(kind, ProviderKind::Fake);
                continue;
            };
            if kind == ProviderKind::Ollama {
                assert_eq!(url, "http://localhost:11434");
            } else {
                assert!(url.starts_with("https://"), "{kind}: {url}");
            }
        }
    }

    #[test]
    fn key_headers_are_sensitive_and_reject_invalid_keys() {
        let headers = key_header(HeaderName::from_static("x-api-key"), "k-1", "").unwrap();
        let value = headers.get("x-api-key").unwrap();
        assert!(value.is_sensitive());
        assert!(!format!("{headers:?}").contains("k-1"));
        assert!(matches!(
            key_header(HeaderName::from_static("x-api-key"), "bad\nkey", ""),
            Err(LlmError::NotConfigured)
        ));
    }
}
