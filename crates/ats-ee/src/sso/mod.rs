//! The Enterprise OIDC identity-provider operations (spec §9.2.5, §9.2.6).
//!
//! The API owns the routes, the configuration storage, the session creation, and the error
//! mapping; this module only talks to the identity provider, through the API's own
//! [`reqwest::Client`]: redirects are never followed, a proxy from the environment is never
//! used, every response body is bounded, and the host of every request must be a public
//! address unless `SSO_ALLOW_PRIVATE_ISSUERS=true`.
//!
//! Discovery documents and key sets are cached per issuer for an hour on the API's injectable
//! clock. An ID token whose key is not in the cached set triggers one refresh, at most once per
//! minute per issuer, whether or not it succeeds; a sign-in that arrives while it runs waits for
//! its result.

pub mod address;

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ats_core::ai::BoxFuture;
use ats_core::config::{ConfigError, env_lookup, parse_var};
use ats_core::extensions::sso::{
    AuthorizationEndpoint, CodeExchange, DiscoveryError, DiscoveryMode, ExchangeError, SsoProvider,
    VerifiedIdentity,
};
use ats_core::ids::OrganizationId;
use jiff::Timestamp;
use openidconnect::core::{
    CoreClientAuthMethod, CoreIdTokenVerifier, CoreJsonWebKeySet, CoreJwsSigningAlgorithm,
    CoreProviderMetadata, CoreTokenResponse,
};
use openidconnect::{
    ClientId, IssuerUrl, Nonce, NonceVerifier, OAuth2TokenResponse, TokenResponse,
};
use reqwest::Url;
use tokio::sync::watch;

/// The largest body the API reads from any identity-provider call (spec §9.2.5).
const MAX_BODY_BYTES: usize = 1024 * 1024;
/// How long opening a connection to the identity provider may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// How long one whole identity-provider request may take.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a discovery document or key set is cached per issuer.
const CACHE_SECONDS: i64 = 3600;
/// The shortest interval between two key-set refreshes for an unknown key ID.
const KEY_REFRESH_SECONDS: i64 = 60;
/// The clock leeway allowed on the ID token's expiry and issue time (spec §9.2.4).
const CLOCK_LEEWAY_SECONDS: i64 = 60;

/// The SSO settings of the Enterprise binary, read from the environment.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SsoSettings {
    /// `SSO_ALLOW_PRIVATE_ISSUERS`, default `false`: whether an issuer may name a private
    /// address, and `http` is allowed for a loopback host (P15). Only for local development.
    pub allow_private_issuers: bool,
}

impl SsoSettings {
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(env_lookup)
    }

    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        Ok(Self {
            allow_private_issuers: parse_var(&lookup, "SSO_ALLOW_PRIVATE_ISSUERS", false)?,
        })
    }
}

/// The Enterprise SSO setup cannot run.
#[derive(Debug, thiserror::Error)]
pub enum SsoSetupError {
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error("the HTTP client for OpenID Connect cannot be built")]
    HttpClient,
}

/// The UserInfo fields the callback uses, from a plain JSON response.
#[derive(serde::Deserialize)]
struct UserInfoBody {
    sub: String,
    email: Option<String>,
    email_verified: Option<bool>,
}

/// One issuer's cached discovery document and key set.
#[derive(Clone)]
struct CachedIssuer {
    metadata: CoreProviderMetadata,
    fetched_at: Timestamp,
    jwks: Option<CoreJsonWebKeySet>,
    jwks_fetched_at: Option<Timestamp>,
    unknown_kid_refresh: Option<KeyRefresh>,
}

/// The latest key-set refresh for an unknown key ID, running or finished.
#[derive(Clone)]
struct KeyRefresh {
    started_at: Timestamp,
    /// `None` while the request runs, then the fetched set, or `Some(None)` when it failed.
    result: watch::Receiver<Option<Option<CoreJsonWebKeySet>>>,
}

/// Why a URL may not be fetched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UrlRefusal {
    /// Not `https`, or `http` outside the loopback exception.
    Scheme,
    /// The host is, or resolves to, a refused address.
    Address,
}

/// Why a fetch failed; never carries the URL or the body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FetchError {
    Unreachable,
    TooLarge,
}

/// The OIDC provider of the Enterprise build, using `openidconnect` with the API's own client.
/// A clone shares the client and the cache.
#[derive(Clone)]
pub struct OidcProvider {
    settings: SsoSettings,
    http: reqwest::Client,
    cache: Arc<Mutex<HashMap<String, CachedIssuer>>>,
}

impl fmt::Debug for OidcProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OidcProvider")
            .field(
                "allow_private_issuers",
                &self.settings.allow_private_issuers,
            )
            .finish_non_exhaustive()
    }
}

impl OidcProvider {
    pub fn from_env() -> Result<Self, SsoSetupError> {
        Self::new(SsoSettings::from_env()?)
    }

    pub fn new(settings: SsoSettings) -> Result<Self, SsoSetupError> {
        let mut builder = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .user_agent(concat!("veytor/", env!("CARGO_PKG_VERSION")));
        if !settings.allow_private_issuers {
            builder = builder.dns_resolver(Arc::new(address::RefusingResolver));
        }
        let http = builder.build().map_err(|_| SsoSetupError::HttpClient)?;
        Ok(Self {
            settings,
            http,
            cache: Arc::default(),
        })
    }

    fn lock_cache(&self) -> std::sync::MutexGuard<'_, HashMap<String, CachedIssuer>> {
        self.cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The cached document of `issuer`, when it is still fresh.
    fn cached_metadata(&self, issuer: &str, now: Timestamp) -> Option<CoreProviderMetadata> {
        let cache = self.lock_cache();
        cache
            .get(issuer)
            .filter(|entry| fresh(entry.fetched_at, now))
            .map(|entry| entry.metadata.clone())
    }

    fn store_metadata(&self, issuer: &str, metadata: CoreProviderMetadata, now: Timestamp) {
        let mut cache = self.lock_cache();
        let entry = cache
            .entry(issuer.to_owned())
            .or_insert_with(|| CachedIssuer {
                metadata: metadata.clone(),
                fetched_at: now,
                jwks: None,
                jwks_fetched_at: None,
                unknown_kid_refresh: None,
            });
        entry.metadata = metadata;
        entry.fetched_at = now;
    }

    /// The discovery document of `issuer`, from the cache when allowed and fresh, else fetched.
    async fn metadata(
        &self,
        issuer: &str,
        mode: DiscoveryMode,
        now: Timestamp,
    ) -> Result<CoreProviderMetadata, DiscoveryError> {
        if mode == DiscoveryMode::Cached
            && let Some(metadata) = self.cached_metadata(issuer, now)
        {
            return Ok(metadata);
        }
        let metadata = self.fetch_metadata(issuer).await?;
        self.store_metadata(issuer, metadata.clone(), now);
        Ok(metadata)
    }

    async fn fetch_metadata(&self, issuer: &str) -> Result<CoreProviderMetadata, DiscoveryError> {
        let issuer_url =
            IssuerUrl::new(issuer.to_owned()).map_err(|_| DiscoveryError::InvalidDiscovery)?;
        let discovery_url = issuer_url
            .join(".well-known/openid-configuration")
            .map_err(|_| DiscoveryError::InvalidDiscovery)?;
        match self.check_url(&discovery_url).await {
            Ok(()) => {}
            Err(UrlRefusal::Address) => return Err(DiscoveryError::PrivateAddress),
            Err(UrlRefusal::Scheme) => return Err(DiscoveryError::InvalidDiscovery),
        }
        let body = self
            .get(&discovery_url)
            .await
            .map_err(|_| DiscoveryError::Unreachable)?;
        let document: serde_json::Value =
            serde_json::from_slice(&body).map_err(|_| DiscoveryError::InvalidDiscovery)?;
        let metadata: CoreProviderMetadata = serde_json::from_value(document.clone())
            .map_err(|_| DiscoveryError::InvalidDiscovery)?;
        self.validate_metadata(issuer, &metadata).await?;
        if let Some(methods) = document.get("code_challenge_methods_supported") {
            let methods = methods.as_array().ok_or(DiscoveryError::InvalidDiscovery)?;
            if !methods.iter().any(|method| method.as_str() == Some("S256")) {
                return Err(DiscoveryError::InvalidDiscovery);
            }
        }
        Ok(metadata)
    }

    /// The requirements of spec §9.2.2 step 6 on a fetched discovery document.
    async fn validate_metadata(
        &self,
        issuer: &str,
        metadata: &CoreProviderMetadata,
    ) -> Result<(), DiscoveryError> {
        if metadata.issuer().to_string() != issuer {
            return Err(DiscoveryError::InvalidDiscovery);
        }
        let token_endpoint = metadata
            .token_endpoint()
            .ok_or(DiscoveryError::InvalidDiscovery)?;
        for endpoint in [
            metadata.authorization_endpoint().url(),
            token_endpoint.url(),
            metadata.jwks_uri().url(),
        ] {
            self.check_url(endpoint)
                .await
                .map_err(|_| DiscoveryError::InvalidDiscovery)?;
        }

        let has_code = metadata
            .response_types_supported()
            .iter()
            .any(|supported| supported.iter().any(|response| response.as_ref() == "code"));
        if !has_code {
            return Err(DiscoveryError::InvalidDiscovery);
        }
        if let Some(methods) = metadata.token_endpoint_auth_methods_supported() {
            let supported = methods.iter().any(|method| {
                matches!(
                    method,
                    CoreClientAuthMethod::ClientSecretBasic
                        | CoreClientAuthMethod::ClientSecretPost
                )
            });
            if !supported {
                return Err(DiscoveryError::InvalidDiscovery);
            }
        }
        Ok(())
    }

    /// Whether a URL may be fetched under the address policy of spec §9.2.5.
    async fn check_url(&self, url: &Url) -> Result<(), UrlRefusal> {
        let allow_private = self.settings.allow_private_issuers;
        let host = url.host_str();
        if !address::scheme_allowed(url.scheme(), host, allow_private) {
            return Err(UrlRefusal::Scheme);
        }
        let Some(host) = host else {
            return Err(UrlRefusal::Scheme);
        };
        if address::literal_refused(host, allow_private) {
            return Err(UrlRefusal::Address);
        }
        if allow_private {
            return Ok(());
        }
        let host = host.trim_start_matches('[').trim_end_matches(']');
        if host.parse::<std::net::IpAddr>().is_ok() {
            return Ok(());
        }
        match tokio::net::lookup_host((host, 0)).await {
            Ok(found) => {
                let public = found
                    .into_iter()
                    .any(|address| !ats_core::ip::is_non_public_ip(address.ip()));
                if public {
                    Ok(())
                } else {
                    Err(UrlRefusal::Address)
                }
            }
            Err(_) => Ok(()),
        }
    }

    /// Reads one URL with the bounded client.
    async fn get(&self, url: &Url) -> Result<Vec<u8>, FetchError> {
        let response = self
            .http
            .get(url.clone())
            .send()
            .await
            .map_err(|_| FetchError::Unreachable)?;
        bounded_body(response).await
    }

    /// Posts one form, optionally with HTTP Basic client authentication.
    async fn post_form(
        &self,
        url: &Url,
        form: &[(&str, String)],
        basic: Option<(&str, &str)>,
    ) -> Result<Vec<u8>, FetchError> {
        let mut request = self.http.post(url.clone()).form(form);
        if let Some((client_id, client_secret)) = basic {
            // RFC 6749 §2.3.1: each value is form-encoded before Basic authentication.
            request = request.basic_auth(form_encode(client_id), Some(form_encode(client_secret)));
        }
        let response = request.send().await.map_err(|_| FetchError::Unreachable)?;
        bounded_body(response).await
    }

    /// The key set of `issuer`, from the cache when fresh, else fetched.
    async fn jwks(
        &self,
        issuer: &str,
        metadata: &CoreProviderMetadata,
        now: Timestamp,
    ) -> Result<CoreJsonWebKeySet, ()> {
        {
            let cache = self.lock_cache();
            if let Some(entry) = cache.get(issuer)
                && let Some(jwks) = &entry.jwks
                && entry.jwks_fetched_at.is_some_and(|at| fresh(at, now))
            {
                return Ok(jwks.clone());
            }
        }
        let jwks = self
            .fetch_jwks(issuer, metadata.jwks_uri().url(), now)
            .await?;
        Ok(jwks)
    }

    async fn fetch_jwks(
        &self,
        issuer: &str,
        url: &Url,
        now: Timestamp,
    ) -> Result<CoreJsonWebKeySet, ()> {
        self.check_url(url).await.map_err(|_| ())?;
        let body = self.get(url).await.map_err(|_| ())?;
        let jwks: CoreJsonWebKeySet = serde_json::from_slice(&body).map_err(|_| ())?;
        {
            let mut cache = self.lock_cache();
            if let Some(entry) = cache.get_mut(issuer) {
                entry.jwks = Some(jwks.clone());
                entry.jwks_fetched_at = Some(now);
            }
        }
        Ok(jwks)
    }

    /// The key set after an unknown key ID. At most one request per minute per issuer is made;
    /// every other caller within that minute gets its result.
    async fn refresh_after_unknown_kid(
        &self,
        issuer: &str,
        metadata: &CoreProviderMetadata,
        now: Timestamp,
    ) -> Option<CoreJsonWebKeySet> {
        let mut result = {
            let mut cache = self.lock_cache();
            let entry = cache.get_mut(issuer)?;
            match &entry.unknown_kid_refresh {
                Some(refresh) if !elapsed(refresh.started_at, now, KEY_REFRESH_SECONDS) => {
                    refresh.result.clone()
                }
                _ => {
                    let (sender, result) = watch::channel(None);
                    entry.unknown_kid_refresh = Some(KeyRefresh {
                        started_at: now,
                        result: result.clone(),
                    });
                    // A task of its own: the attempt is already counted, so it must finish for
                    // the others even when the sign-in that started it is abandoned.
                    let provider = self.clone();
                    let issuer = issuer.to_owned();
                    let url = metadata.jwks_uri().url().clone();
                    tokio::spawn(async move {
                        let jwks = provider.fetch_jwks(&issuer, &url, now).await.ok();
                        // Nobody left to tell is not an error.
                        let _ = sender.send(Some(jwks));
                    });
                    result
                }
            }
        };
        result.wait_for(Option::is_some).await.ok()?.clone()?
    }

    async fn exchange_flow(
        &self,
        request: CodeExchange<'_>,
    ) -> Result<VerifiedIdentity, ExchangeError> {
        let now = request.now;
        let metadata = self
            .metadata(request.issuer, DiscoveryMode::Cached, now)
            .await
            .map_err(|_| ExchangeError::TokenExchangeFailed)?;
        let token_endpoint = metadata
            .token_endpoint()
            .ok_or(ExchangeError::TokenExchangeFailed)?
            .url()
            .clone();
        self.check_url(&token_endpoint)
            .await
            .map_err(|_| ExchangeError::TokenExchangeFailed)?;

        let methods = metadata.token_endpoint_auth_methods_supported();
        let basic = match methods {
            Some(methods)
                if !methods.contains(&CoreClientAuthMethod::ClientSecretBasic)
                    && methods.contains(&CoreClientAuthMethod::ClientSecretPost) =>
            {
                None
            }
            _ => Some((request.client_id, request.client_secret)),
        };
        let mut form: Vec<(&str, String)> = vec![
            ("grant_type", "authorization_code".to_owned()),
            ("code", request.code.to_owned()),
            ("redirect_uri", request.redirect_uri.to_owned()),
            ("code_verifier", request.flow_cookie.pkce_verifier()),
        ];
        if basic.is_none() {
            form.push(("client_id", request.client_id.to_owned()));
            form.push(("client_secret", request.client_secret.to_owned()));
        }
        let body = self
            .post_form(&token_endpoint, &form, basic)
            .await
            .map_err(|_| ExchangeError::TokenExchangeFailed)?;
        let token: CoreTokenResponse =
            serde_json::from_slice(&body).map_err(|_| ExchangeError::TokenExchangeFailed)?;
        let id_token = token.id_token().ok_or(ExchangeError::IdTokenInvalid)?;
        let jwks = self
            .jwks(request.issuer, &metadata, now)
            .await
            .map_err(|_| ExchangeError::IdTokenInvalid)?;

        let verifier = token_verifier(request.client_id, request.issuer, jwks.clone(), now)?;
        let claims = match id_token.claims(&verifier, nonce_check(request.flow_cookie)) {
            Ok(claims) => claims,
            Err(error) if is_unknown_key(&error) => {
                let refreshed = self
                    .refresh_after_unknown_kid(request.issuer, &metadata, now)
                    .await
                    .ok_or(ExchangeError::IdTokenInvalid)?;
                let verifier = token_verifier(request.client_id, request.issuer, refreshed, now)?;
                id_token
                    .claims(&verifier, nonce_check(request.flow_cookie))
                    .map_err(map_claims_error)?
            }
            Err(error) => return Err(map_claims_error(error)),
        };
        let client_id = ClientId::new(request.client_id.to_owned());
        if claims.audiences().len() > 1 && claims.authorized_party() != Some(&client_id) {
            return Err(ExchangeError::IdTokenInvalid);
        }

        let mut email = claims.email().map(|email| email.as_str().to_owned());
        let mut email_verified = claims.email_verified();
        if email.is_none() {
            let userinfo_endpoint = metadata
                .userinfo_endpoint()
                .ok_or(ExchangeError::IdTokenInvalid)?
                .url()
                .clone();
            self.check_url(&userinfo_endpoint)
                .await
                .map_err(|_| ExchangeError::IdTokenInvalid)?;
            let access_token = token.access_token().secret();
            let response = self
                .http
                .get(userinfo_endpoint)
                .bearer_auth(access_token)
                .send()
                .await
                .map_err(|_| ExchangeError::IdTokenInvalid)?;
            let body = bounded_body(response)
                .await
                .map_err(|_| ExchangeError::IdTokenInvalid)?;
            let userinfo: UserInfoBody =
                serde_json::from_slice(&body).map_err(|_| ExchangeError::IdTokenInvalid)?;
            if userinfo.sub != *claims.subject().as_str() {
                return Err(ExchangeError::IdTokenInvalid);
            }
            email = userinfo.email;
            email_verified = userinfo.email_verified;
        }
        Ok(VerifiedIdentity {
            email,
            email_verified,
        })
    }
}

/// The `application/x-www-form-urlencoded` encoding of `value` (RFC 6749 §2.3.1): letters,
/// digits, `*`, `-`, `.` and `_` stay as they are, a space is `+`, and every other byte is
/// `%XX`.
fn form_encode(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => {
                encoded.push(byte as char);
            }
            b' ' => encoded.push('+'),
            _ => {
                encoded.push('%');
                encoded.push(HEX[usize::from(byte >> 4)] as char);
                encoded.push(HEX[usize::from(byte & 0x0f)] as char);
            }
        }
    }
    encoded
}

/// Reads a response, refusing a non-success status and a body over the limit.
async fn bounded_body(response: reqwest::Response) -> Result<Vec<u8>, FetchError> {
    if !response.status().is_success() {
        return Err(FetchError::Unreachable);
    }
    if response
        .content_length()
        .is_some_and(|length| length > MAX_BODY_BYTES as u64)
    {
        return Err(FetchError::TooLarge);
    }
    let mut response = response;
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| FetchError::Unreachable)?
    {
        if body.len() + chunk.len() > MAX_BODY_BYTES {
            return Err(FetchError::TooLarge);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// Whether a cached value fetched at `at` is still fresh at `now`.
fn fresh(at: Timestamp, now: Timestamp) -> bool {
    !elapsed(at, now, CACHE_SECONDS)
}

/// Whether at least `seconds` have passed between `at` and `now`.
fn elapsed(at: Timestamp, now: Timestamp, seconds: i64) -> bool {
    now.as_second().saturating_sub(at.as_second()) >= seconds
}

/// The asymmetric algorithms an ID token may be signed with; `none` and every `HS*` are absent.
fn asymmetric_algorithms() -> Vec<CoreJwsSigningAlgorithm> {
    use CoreJwsSigningAlgorithm::*;
    vec![
        RsaSsaPkcs1V15Sha256,
        RsaSsaPkcs1V15Sha384,
        RsaSsaPkcs1V15Sha512,
        EcdsaP256Sha256,
        EcdsaP384Sha384,
        EcdsaP521Sha512,
        RsaSsaPssSha256,
        RsaSsaPssSha384,
        RsaSsaPssSha512,
        EdDsa,
    ]
}

fn token_verifier(
    client_id: &str,
    issuer: &str,
    jwks: CoreJsonWebKeySet,
    now: Timestamp,
) -> Result<CoreIdTokenVerifier<'static>, ExchangeError> {
    let issuer = IssuerUrl::new(issuer.to_owned()).map_err(|_| ExchangeError::IdTokenInvalid)?;
    let now = now.as_second();
    Ok(
        CoreIdTokenVerifier::new_public_client(ClientId::new(client_id.to_owned()), issuer, jwks)
            .set_allowed_algs(asymmetric_algorithms())
            .set_other_audience_verifier_fn(|_| true)
            .set_time_fn(move || chrono_time(now - CLOCK_LEEWAY_SECONDS))
            .set_issue_time_verifier_fn(move |issued| {
                if issued.timestamp() <= now + CLOCK_LEEWAY_SECONDS {
                    Ok(())
                } else {
                    Err("issued in the future".to_owned())
                }
            }),
    )
}

/// The nonce check: the token's nonce equals the one derived from the flow cookie, in constant
/// time.
fn nonce_check<'a>(cookie: &'a ats_core::auth::sso::FlowCookie) -> impl NonceVerifier + 'a {
    let expected = cookie.nonce();
    move |nonce: Option<&Nonce>| match nonce {
        Some(actual) if constant_time_eq(actual.secret().as_bytes(), expected.as_bytes()) => Ok(()),
        Some(_) => Err("nonce mismatch".to_owned()),
        None => Err("missing nonce".to_owned()),
    }
}

/// Compares two byte strings without an early exit on the first difference.
fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    left.iter()
        .zip(right)
        .fold(0u8, |difference, (a, b)| difference | (a ^ b))
        == 0
}

fn is_unknown_key(error: &openidconnect::ClaimsVerificationError) -> bool {
    matches!(
        error,
        openidconnect::ClaimsVerificationError::SignatureVerification(
            openidconnect::SignatureVerificationError::NoMatchingKey
        )
    )
}

fn map_claims_error(error: openidconnect::ClaimsVerificationError) -> ExchangeError {
    match error {
        openidconnect::ClaimsVerificationError::InvalidNonce(_) => ExchangeError::NonceMismatch,
        _ => ExchangeError::IdTokenInvalid,
    }
}

/// A `chrono` time for the verifier's clock hooks, converted from epoch seconds.
fn chrono_time(seconds: i64) -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::from_timestamp(seconds, 0).unwrap_or_else(|| {
        chrono::DateTime::from_timestamp(0, 0).expect("the Unix epoch is a valid timestamp")
    })
}

impl SsoProvider for OidcProvider {
    fn allows_private_issuers(&self) -> bool {
        self.settings.allow_private_issuers
    }

    fn log_startup_warnings(&self) {
        if self.settings.allow_private_issuers {
            tracing::warn!(
                "SSO_ALLOW_PRIVATE_ISSUERS is enabled: SSO issuers may name private addresses. Use it only for local development."
            );
        }
    }

    fn available(&self, _organization: OrganizationId, _now: Timestamp) -> bool {
        true
    }

    fn discover<'a>(
        &'a self,
        issuer: &'a str,
        mode: DiscoveryMode,
        now: Timestamp,
    ) -> BoxFuture<'a, Result<AuthorizationEndpoint, DiscoveryError>> {
        Box::pin(async move {
            let metadata = self.metadata(issuer, mode, now).await?;
            Ok(metadata.authorization_endpoint().url().clone())
        })
    }

    fn exchange<'a>(
        &'a self,
        request: CodeExchange<'a>,
    ) -> BoxFuture<'a, Result<VerifiedIdentity, ExchangeError>> {
        Box::pin(self.exchange_flow(request))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn discovery_rejects_non_public_https_jwks_and_token_hosts() {
        let provider = OidcProvider::new(SsoSettings::default()).unwrap();
        let issuer = "https://8.8.8.8/issuer";
        let document = serde_json::json!({
            "issuer": issuer,
            "authorization_endpoint": "https://8.8.8.8/authorize",
            "token_endpoint": "https://8.8.8.8/token",
            "jwks_uri": "https://8.8.8.8/jwks",
            "response_types_supported": ["code"],
            "subject_types_supported": ["public"],
            "id_token_signing_alg_values_supported": ["RS256"]
        });
        let control = serde_json::from_value(document.clone()).unwrap();
        provider.validate_metadata(issuer, &control).await.unwrap();

        for host in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "0.1.2.3",
            "[::]",
            "[ff02::1]",
            "224.0.0.1",
            "255.255.255.255",
            "[::1]",
            "[fd00::1]",
            "[fe80::1]",
            "[::ffff:127.0.0.1]",
        ] {
            for (field, path) in [("jwks_uri", "jwks"), ("token_endpoint", "token")] {
                let mut candidate = document.clone();
                candidate[field] = format!("https://{host}/{path}").into();
                let metadata = serde_json::from_value(candidate).unwrap();
                assert_eq!(
                    provider.validate_metadata(issuer, &metadata).await,
                    Err(DiscoveryError::InvalidDiscovery),
                    "{field} with host {host}"
                );
            }
        }
    }
}
