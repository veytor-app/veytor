//! The operator's webhook settings, and the URL rules of MCP and webhooks spec §6.6.

use std::net::IpAddr;

use reqwest::Url;

use super::address::{AddressPolicy, Cidr, is_allowed};
use crate::config::{ConfigError, lookup_var, parse_origin};

pub const ALLOW_HTTP_VARIABLE: &str = "WEBHOOK_ALLOW_HTTP";
pub const ALLOWED_CIDRS_VARIABLE: &str = "WEBHOOK_ALLOWED_CIDRS";
pub const DENIED_CIDRS_VARIABLE: &str = "WEBHOOK_DENIED_CIDRS";

/// The longest endpoint URL, in characters.
pub const MAX_URL_CHARS: usize = 2048;

/// What endpoints this deployment accepts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WebhookSettings {
    pub allow_http: bool,
    pub addresses: AddressPolicy,
    /// `PUBLIC_ORIGIN`: an endpoint on its host and port is refused.
    pub own_origin: Option<String>,
}

/// The rule a URL fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UrlRule {
    Scheme,
    Userinfo,
    Length,
    BlockedAddress,
    OwnOrigin,
}

impl UrlRule {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Scheme => "scheme",
            Self::Userinfo => "userinfo",
            Self::Length => "length",
            Self::BlockedAddress => "blocked_address",
            Self::OwnOrigin => "own_origin",
        }
    }
}

/// An accepted endpoint URL, normalized.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    url: Url,
}

impl Target {
    pub fn as_str(&self) -> &str {
        self.url.as_str()
    }

    pub fn https(&self) -> bool {
        self.url.scheme() == "https"
    }

    /// The host without the brackets of an IPv6 literal.
    pub fn host(&self) -> &str {
        host_of(&self.url)
    }

    pub fn port(&self) -> u16 {
        self.url.port_or_known_default().unwrap_or(443)
    }

    /// The `Host` header value.
    pub fn authority(&self) -> String {
        let host = self.url.host_str().unwrap_or_default();
        match self.url.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.to_owned(),
        }
    }

    /// The path and query of the request line.
    pub fn path_and_query(&self) -> String {
        match self.url.query() {
            Some(query) => format!("{}?{query}", self.url.path()),
            None => self.url.path().to_owned(),
        }
    }
}

fn host_of(url: &Url) -> &str {
    let host = url.host_str().unwrap_or_default();
    host.trim_start_matches('[').trim_end_matches(']')
}

impl WebhookSettings {
    /// Reads the three variables. An unparsable value refuses to start.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let allow_http = match lookup_var(&lookup, ALLOW_HTTP_VARIABLE)
            .as_deref()
            .map(str::trim)
        {
            None | Some("false") => false,
            Some("true") => true,
            Some(_) => {
                return Err(ConfigError::Invalid {
                    name: ALLOW_HTTP_VARIABLE,
                });
            }
        };
        let blocks = |name: &'static str| {
            lookup_var(&lookup, name)
                .unwrap_or_default()
                .split(',')
                .map(str::trim)
                .filter(|entry| !entry.is_empty())
                .map(|entry| {
                    entry
                        .parse::<Cidr>()
                        .map_err(|_| ConfigError::Invalid { name })
                })
                .collect::<Result<Vec<_>, _>>()
        };
        let own_origin = lookup_var(&lookup, "PUBLIC_ORIGIN")
            .map(|raw| parse_origin(&raw, "PUBLIC_ORIGIN"))
            .transpose()?;
        Ok(Self {
            allow_http,
            addresses: AddressPolicy {
                allowed: blocks(ALLOWED_CIDRS_VARIABLE)?,
                denied: blocks(DENIED_CIDRS_VARIABLE)?,
            },
            own_origin,
        })
    }

    /// The rules that need no name resolution. They run at save and before every attempt.
    pub fn check(&self, raw: &str) -> Result<Target, UrlRule> {
        if raw.chars().count() > MAX_URL_CHARS {
            return Err(UrlRule::Length);
        }
        let url = Url::parse(raw).map_err(|_| UrlRule::Scheme)?;
        let scheme_accepted =
            url.scheme() == "https" || (self.allow_http && url.scheme() == "http");
        if !scheme_accepted || host_of(&url).is_empty() {
            return Err(UrlRule::Scheme);
        }
        if !url.username().is_empty() || url.password().is_some() {
            return Err(UrlRule::Userinfo);
        }
        if url.as_str().chars().count() > MAX_URL_CHARS {
            return Err(UrlRule::Length);
        }
        let own = self
            .own_origin
            .as_deref()
            .and_then(|origin| Url::parse(origin).ok());
        if own.is_some_and(|own| {
            host_of(&own).trim_end_matches('.') == host_of(&url).trim_end_matches('.')
                && own.port_or_known_default() == url.port_or_known_default()
        }) {
            return Err(UrlRule::OwnOrigin);
        }
        if let Ok(address) = host_of(&url).parse::<IpAddr>()
            && !is_allowed(address, &self.addresses)
        {
            return Err(UrlRule::BlockedAddress);
        }
        Ok(Target { url })
    }
}
