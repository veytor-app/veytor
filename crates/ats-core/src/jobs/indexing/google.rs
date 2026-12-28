//! The client of Google's Indexing API, signed in as a service account.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use ring::rand::SystemRandom;
use ring::signature::{RSA_PKCS1_SHA256, RsaKeyPair};
use serde::Deserialize;

use super::IndexingAction;
use crate::ai::Clock;
use crate::config::{ConfigError, lookup_var};
use crate::secret::Secret;

pub const ENABLED_VARIABLE: &str = "GOOGLE_INDEXING_ENABLED";
pub const CREDENTIAL_VARIABLE: &str = "GOOGLE_INDEXING_SERVICE_ACCOUNT_JSON";

const TOKEN_ENDPOINT: &str = "https://oauth2.googleapis.com/token";
const PUBLISH_ENDPOINT: &str = "https://indexing.googleapis.com/v3/urlNotifications:publish";
const SCOPE: &str = "https://www.googleapis.com/auth/indexing";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Why Google did not take a notification. Neither variant carries what Google answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum IndexingError {
    /// An exhausted quota, an outage, or no connection: worth another try later.
    #[error("the Indexing API cannot take the notification now")]
    Retry,
    /// Refused, for example a wrong credential or a page outside the verified site: the same
    /// request would be refused again.
    #[error("the Indexing API refused the notification")]
    Refused,
}

pub type Published<'a> = Pin<Box<dyn Future<Output = Result<(), IndexingError>> + Send + 'a>>;

/// Sends one notification.
pub trait IndexingClient: Send + Sync {
    fn publish<'a>(&'a self, url: &'a str, action: IndexingAction) -> Published<'a>;
}

/// The key of a service account. Its `Debug` shows no part of it.
pub struct ServiceAccount {
    client_email: Secret<String>,
    key: Arc<RsaKeyPair>,
}

impl std::fmt::Debug for ServiceAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ServiceAccount([REDACTED])")
    }
}

#[derive(Deserialize)]
struct KeyFile {
    client_email: String,
    private_key: String,
}

impl ServiceAccount {
    /// Reads the JSON key file of a service account. The error says nothing about the content.
    pub fn parse(json: &str) -> Option<Self> {
        let file: KeyFile = serde_json::from_str(json).ok()?;
        let body = file
            .private_key
            .trim()
            .strip_prefix("-----BEGIN PRIVATE KEY-----")?
            .strip_suffix("-----END PRIVATE KEY-----")?;
        let der = STANDARD
            .decode(body.split_whitespace().collect::<String>())
            .ok()?;
        let key = RsaKeyPair::from_pkcs8(&der).ok()?;
        (!file.client_email.trim().is_empty()).then(|| Self {
            client_email: Secret::new(file.client_email),
            key: Arc::new(key),
        })
    }

    /// The signed JWT that asks for an access token (RFC 7523), valid for one hour.
    fn assertion(&self, now_seconds: i64) -> Result<String, IndexingError> {
        let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"RS256","typ":"JWT"}"#);
        let claims = serde_json::json!({
            "iss": self.client_email.expose(),
            "scope": SCOPE,
            "aud": TOKEN_ENDPOINT,
            "iat": now_seconds,
            "exp": now_seconds + 3600,
        });
        let signed = format!("{header}.{}", URL_SAFE_NO_PAD.encode(claims.to_string()));
        let mut signature = vec![0; self.key.public().modulus_len()];
        self.key
            .sign(
                &RSA_PKCS1_SHA256,
                &SystemRandom::new(),
                signed.as_bytes(),
                &mut signature,
            )
            .map_err(|_| IndexingError::Refused)?;
        Ok(format!("{signed}.{}", URL_SAFE_NO_PAD.encode(signature)))
    }
}

/// The operator's two settings. Off unless `GOOGLE_INDEXING_ENABLED` is `true`; then the
/// credential must be there, and it is not read otherwise.
#[derive(Debug, Clone, Default)]
pub struct GoogleIndexingSettings {
    account: Option<Arc<ServiceAccount>>,
}

impl GoogleIndexingSettings {
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        match lookup_var(&lookup, ENABLED_VARIABLE)
            .as_deref()
            .map(str::trim)
        {
            None | Some("false") => return Ok(Self::default()),
            Some("true") => {}
            Some(_) => {
                return Err(ConfigError::Invalid {
                    name: ENABLED_VARIABLE,
                });
            }
        }
        let json = lookup_var(&lookup, CREDENTIAL_VARIABLE).ok_or(ConfigError::Invalid {
            name: CREDENTIAL_VARIABLE,
        })?;
        let account = ServiceAccount::parse(&json).ok_or(ConfigError::Invalid {
            name: CREDENTIAL_VARIABLE,
        })?;
        Ok(Self {
            account: Some(Arc::new(account)),
        })
    }

    pub fn is_enabled(&self) -> bool {
        self.account.is_some()
    }

    /// The client of an enabled deployment; `None` when the setting is off.
    pub fn client(
        &self,
        clock: Arc<dyn Clock>,
    ) -> Result<Option<Arc<dyn IndexingClient>>, reqwest::Error> {
        let Some(account) = self.account.clone() else {
            return Ok(None);
        };
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(REQUEST_TIMEOUT)
            .user_agent(concat!("veytor/", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Some(Arc::new(GoogleClient {
            account,
            http,
            clock,
        })))
    }
}

struct GoogleClient {
    account: Arc<ServiceAccount>,
    http: reqwest::Client,
    clock: Arc<dyn Clock>,
}

#[derive(Deserialize)]
struct Token {
    access_token: String,
}

/// What a status that is not a success means. Google also reports some quotas as `403`.
fn failure(status: u16, body: &str) -> IndexingError {
    let quota = status == 403 && (body.contains("rateLimit") || body.contains("quota"));
    if quota || matches!(status, 408 | 429 | 500..=599) {
        IndexingError::Retry
    } else {
        IndexingError::Refused
    }
}

async fn succeeded(
    sent: Result<reqwest::Response, reqwest::Error>,
) -> Result<reqwest::Response, IndexingError> {
    let response = sent.map_err(|_| IndexingError::Retry)?;
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let body = response.text().await.unwrap_or_default();
    Err(failure(status.as_u16(), &body))
}

impl IndexingClient for GoogleClient {
    fn publish<'a>(&'a self, url: &'a str, action: IndexingAction) -> Published<'a> {
        Box::pin(async move {
            let assertion = self.account.assertion(self.clock.now().as_second())?;
            // A JWT is made of URL-safe characters, so it needs no encoding.
            let form = format!(
                "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Ajwt-bearer&assertion={assertion}"
            );
            let token: Token = succeeded(
                self.http
                    .post(TOKEN_ENDPOINT)
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(form)
                    .send()
                    .await,
            )
            .await?
            .bytes()
            .await
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .ok_or(IndexingError::Retry)?;
            succeeded(
                self.http
                    .post(PUBLISH_ENDPOINT)
                    .bearer_auth(token.access_token)
                    .header("content-type", "application/json")
                    .body(serde_json::json!({ "url": url, "type": action }).to_string())
                    .send()
                    .await,
            )
            .await?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use ring::signature::{KeyPair as _, RSA_PKCS1_2048_8192_SHA256, UnparsedPublicKey};

    use super::*;

    const KEY: &str = include_str!("../../../../ats-calendar-mock/keys/test-only.key.pem");

    fn key_file() -> String {
        serde_json::json!({ "client_email": "indexer@example.test", "private_key": KEY })
            .to_string()
    }

    fn settings(vars: &[(&str, &str)]) -> Result<GoogleIndexingSettings, ConfigError> {
        GoogleIndexingSettings::from_lookup(|name| {
            vars.iter()
                .find(|(var, _)| *var == name)
                .map(|(_, value)| (*value).to_owned())
        })
    }

    #[test]
    fn it_is_off_by_default_and_then_reads_no_credential() {
        assert!(!settings(&[]).unwrap().is_enabled());
        let off = settings(&[
            (ENABLED_VARIABLE, "false"),
            (CREDENTIAL_VARIABLE, "garbage"),
        ]);
        assert!(!off.unwrap().is_enabled());
    }

    #[test]
    fn enabled_needs_a_usable_credential() {
        let json = key_file();
        let on = settings(&[(ENABLED_VARIABLE, "true"), (CREDENTIAL_VARIABLE, &json)]);
        assert!(on.unwrap().is_enabled());
        assert!(settings(&[(ENABLED_VARIABLE, "true")]).is_err());
        assert!(settings(&[(ENABLED_VARIABLE, "yes")]).is_err());
    }

    #[test]
    fn the_credential_never_shows_in_debug_output_or_errors() {
        let json = key_file();
        let on = settings(&[(ENABLED_VARIABLE, "true"), (CREDENTIAL_VARIABLE, &json)]).unwrap();
        let shown = format!("{on:?}");
        assert!(shown.contains("[REDACTED]"));
        assert!(!shown.contains("indexer@example.test") && !shown.contains("PRIVATE KEY"));

        let broken = r#"{"client_email":"indexer@example.test","private_key":"hunter2"}"#;
        let error =
            settings(&[(ENABLED_VARIABLE, "true"), (CREDENTIAL_VARIABLE, broken)]).unwrap_err();
        let shown = format!("{error} {error:?}");
        assert!(!shown.contains("hunter2") && !shown.contains("indexer@example.test"));
    }

    #[test]
    fn the_assertion_is_signed_by_the_service_account() {
        let account = ServiceAccount::parse(&key_file()).unwrap();
        let assertion = account.assertion(1_000).unwrap();
        let (signed, signature) = assertion.rsplit_once('.').unwrap();
        UnparsedPublicKey::new(
            &RSA_PKCS1_2048_8192_SHA256,
            account.key.public_key().as_ref(),
        )
        .verify(
            signed.as_bytes(),
            &URL_SAFE_NO_PAD.decode(signature).unwrap(),
        )
        .unwrap();
        let claims = URL_SAFE_NO_PAD
            .decode(signed.split('.').nth(1).unwrap())
            .unwrap();
        let claims: serde_json::Value = serde_json::from_slice(&claims).unwrap();
        assert_eq!(claims["iss"], "indexer@example.test");
        assert_eq!(claims["scope"], SCOPE);
        assert_eq!(claims["aud"], TOKEN_ENDPOINT);
        assert_eq!(claims["exp"], 4_600);
    }

    #[test]
    fn quotas_and_outages_retry_and_refusals_do_not() {
        for status in [408, 429, 500, 503] {
            assert_eq!(failure(status, ""), IndexingError::Retry, "{status}");
        }
        assert_eq!(failure(403, "rateLimitExceeded"), IndexingError::Retry);
        for status in [400, 401, 403, 404] {
            assert_eq!(failure(status, ""), IndexingError::Refused, "{status}");
        }
    }
}
