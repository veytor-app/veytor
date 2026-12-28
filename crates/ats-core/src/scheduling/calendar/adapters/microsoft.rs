//! The Microsoft identity platform v2.0, `organizations` authority: work or school accounts
//! only, because Graph has no `getSchedule` for personal accounts.

use crate::config::ConfigError;

use super::super::id_token::{Claims, IssuerRule};
use super::super::oauth::{Dialect, Identity};
use super::super::{ProviderKind, ProviderSettings};
use super::{base_url, credentials, endpoint};

/// The tenant that holds every personal Microsoft account.
const PERSONAL_TENANT: &str = "9188040d-6c67-4c5b-b112-36a304b66dad";

pub(crate) static DIALECT: Dialect = Dialect {
    kind: ProviderKind::Microsoft,
    // `profile` is what makes Microsoft return the `oid` claim.
    scopes: "openid email profile offline_access Calendars.ReadWrite",
    required_scopes: &["Calendars.ReadWrite"],
    authorization_parameters: &[("prompt", "select_account")],
    // Microsoft may name a granted Graph scope with or without its resource.
    scope_prefix: "https://graph.microsoft.com/",
    identity,
};

/// The Microsoft settings, or `None` when the deployment has no Microsoft client.
/// `MICROSOFT_LOGIN_BASE_URL` replaces the login host, issuer included.
pub fn settings(
    lookup: impl Fn(&str) -> Option<String>,
) -> Result<Option<ProviderSettings>, ConfigError> {
    let base = base_url(&lookup, "MICROSOFT_LOGIN_BASE_URL")?
        .unwrap_or_else(|| "https://login.microsoftonline.com".to_owned());
    let Some((client_id, client_secret)) = credentials(
        &lookup,
        "MICROSOFT_OAUTH_CLIENT_ID",
        "MICROSOFT_OAUTH_CLIENT_SECRET",
    ) else {
        return Ok(None);
    };
    Ok(Some(ProviderSettings {
        dialect: &DIALECT,
        client_id,
        client_secret,
        authorization_url: endpoint(
            format!("{base}/organizations/oauth2/v2.0/authorize"),
            "MICROSOFT_LOGIN_BASE_URL",
        )?,
        token_url: format!("{base}/organizations/oauth2/v2.0/token"),
        keys_url: format!("{base}/organizations/discovery/v2.0/keys"),
        revocation_url: None,
        issuer: IssuerRule::Tenant {
            base,
            refused: PERSONAL_TENANT,
        },
    }))
}

fn identity(claims: &Claims) -> Option<Identity> {
    let part = |name| claims.text(name).filter(|value| !value.contains(':'));
    Some(Identity {
        provider_account_id: format!("{}:{}", part("tid")?, part("oid")?),
        account_email: claims
            .text("email")
            .or_else(|| claims.text("preferred_username"))
            .map(str::to_owned),
    })
}
