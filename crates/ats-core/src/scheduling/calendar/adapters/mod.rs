//! The two providers. Each one is the data that sets its OAuth flow apart from the other's;
//! [`OAuthClient`](super::OAuthClient) runs the flow.

pub mod google;
pub mod microsoft;

use reqwest::Url;

use crate::config::{ConfigError, lookup_var, parse_base_url};
use crate::secret::Secret;

/// The base URL override in `variable` (ADR 0023 A1): `https`, or `http` on a loopback
/// address, so that a client secret never crosses a network in clear text.
fn base_url(
    lookup: &impl Fn(&str) -> Option<String>,
    variable: &'static str,
) -> Result<Option<String>, ConfigError> {
    let Some(raw) = lookup_var(lookup, variable) else {
        return Ok(None);
    };
    let base = parse_base_url(raw.trim(), variable)?;
    let url = Url::parse(&base).map_err(|_| ConfigError::Invalid { name: variable })?;
    if url.scheme() == "https" || is_loopback(&url) {
        Ok(Some(base))
    } else {
        Err(ConfigError::Invalid { name: variable })
    }
}

fn endpoint(url: String, variable: &'static str) -> Result<Url, ConfigError> {
    Url::parse(&url).map_err(|_| ConfigError::Invalid { name: variable })
}

pub(super) fn is_loopback(url: &Url) -> bool {
    url.host_str()
        .map(|host| host.trim_start_matches('[').trim_end_matches(']'))
        .is_some_and(|host| {
            host == "localhost"
                || host
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
        })
}

/// The client credentials in `id` and `secret`. A provider without both is not offered
/// (spec §7.3).
fn credentials(
    lookup: &impl Fn(&str) -> Option<String>,
    id: &'static str,
    secret: &'static str,
) -> Option<(String, Secret<String>)> {
    Some((
        lookup_var(lookup, id)?,
        Secret::new(lookup_var(lookup, secret)?),
    ))
}
