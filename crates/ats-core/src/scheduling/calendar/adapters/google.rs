//! Google's OAuth 2.0 endpoints and OpenID Connect claims.

use crate::config::ConfigError;

use super::super::id_token::{Claims, IssuerRule};
use super::super::oauth::{Dialect, Identity};
use super::super::{ProviderKind, ProviderSettings};
use super::{base_url, credentials, endpoint};

const SCOPES: &str = "openid email https://www.googleapis.com/auth/calendar.events \
                      https://www.googleapis.com/auth/calendar.freebusy";

pub(crate) static DIALECT: Dialect = Dialect {
    kind: ProviderKind::Google,
    scopes: SCOPES,
    required_scopes: &[
        "https://www.googleapis.com/auth/calendar.events",
        "https://www.googleapis.com/auth/calendar.freebusy",
    ],
    // Google returns a refresh token only the first time without both.
    authorization_parameters: &[("access_type", "offline"), ("prompt", "consent")],
    scope_prefix: "",
    identity,
};

/// The Google settings, or `None` when the deployment has no Google client.
/// `GOOGLE_OAUTH_BASE_URL` replaces all of Google's OAuth hosts, with the same paths.
pub fn settings(
    lookup: impl Fn(&str) -> Option<String>,
) -> Result<Option<ProviderSettings>, ConfigError> {
    let base = base_url(&lookup, "GOOGLE_OAUTH_BASE_URL")?;
    let url =
        |real_host: &str, path: &str| format!("{}{path}", base.as_deref().unwrap_or(real_host));
    let Some((client_id, client_secret)) = credentials(
        &lookup,
        "GOOGLE_OAUTH_CLIENT_ID",
        "GOOGLE_OAUTH_CLIENT_SECRET",
    ) else {
        return Ok(None);
    };
    Ok(Some(ProviderSettings {
        dialect: &DIALECT,
        client_id,
        client_secret,
        authorization_url: endpoint(
            url("https://accounts.google.com", "/o/oauth2/v2/auth"),
            "GOOGLE_OAUTH_BASE_URL",
        )?,
        token_url: url("https://oauth2.googleapis.com", "/token"),
        keys_url: url("https://www.googleapis.com", "/oauth2/v3/certs"),
        revocation_url: Some(url("https://oauth2.googleapis.com", "/revoke")),
        issuer: IssuerRule::OneOf(&["https://accounts.google.com", "accounts.google.com"]),
    }))
}

fn identity(claims: &Claims) -> Option<Identity> {
    Some(Identity {
        provider_account_id: claims.text("sub")?.to_owned(),
        account_email: claims.text("email").map(str::to_owned),
    })
}
