//! The owner-only OIDC provider configuration (ATS-001 §9.2.2).

pub mod callback;
pub mod start;

const FLOW_COOKIE: &str = "__Host-veytor_sso";
const OLD_FLOW_COOKIE: &str = "__Host-talvoro_sso";
const CLEARED_OLD_FLOW_COOKIE: &str =
    "__Host-talvoro_sso=; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age=0";

use ats_core::auth::permissions::OrgPermission;
use ats_core::auth::sso::{ConfigurationError, OidcConfiguration};
use ats_core::auth::{OrgRole, UserStatus};
use ats_core::config::ConfigError;
use ats_core::config_version;
use ats_core::extensions::sso::{DiscoveryError, DiscoveryMode, SsoProvider};
use ats_core::repo::{self, sso};
use ats_core::secret::Secret;
use ats_core::tenancy::TenantTx;
use axum::extract::{FromRequest, Request, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::{AuthContext, DeferredSession};
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use crate::request_id::RequestId;
use crate::routes::auth::trace_id;
use crate::routes::patch::{check_expected_version, present};
use crate::routes::team::credential_accepted;

/// An organization's OIDC provider configuration without its client secret.
#[derive(Debug, Serialize, ToSchema)]
pub struct SsoConfiguration {
    pub issuer: String,
    pub client_id: String,
    pub client_secret_set: bool,
    pub allowed_email_domains: Vec<String>,
    pub enabled: bool,
    pub redirect_uri: String,
    /// Opaque. Send it back as `expected_version` to save over this state only.
    pub version: String,
    #[schema(format = "date-time")]
    pub updated_at: String,
    #[schema(value_type = String, format = "uuid")]
    pub updated_by: Uuid,
}

/// A complete OIDC provider configuration. A secret is required on the first save or when the
/// issuer or client ID changes. Omit it to retain the secret for the same issuer and client ID.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PutSsoConfiguration {
    pub issuer: String,
    pub client_id: String,
    #[serde(default)]
    #[schema(write_only)]
    pub client_secret: Option<String>,
    pub allowed_email_domains: Vec<String>,
    pub enabled: bool,
    /// The `version` the caller read, or `null` when it saw no configuration. Leave it out to
    /// replace whatever is stored.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<String>)]
    pub expected_version: Option<Option<String>>,
}

fn configuration_body(saved: sso::StoredConfiguration, redirect_uri: String) -> SsoConfiguration {
    SsoConfiguration {
        version: saved.version(),
        issuer: saved.issuer,
        client_id: saved.client_id,
        client_secret_set: true,
        allowed_email_domains: saved.allowed_email_domains,
        enabled: saved.enabled,
        redirect_uri,
        updated_at: saved.updated_at.to_string(),
        updated_by: saved.updated_by.as_uuid(),
    }
}

fn callback_uri(state: &AppState) -> Result<String, ApiError> {
    let origin = state.auth.public_origin.as_deref().ok_or_else(|| {
        ApiError::internal(ConfigError::Missing {
            name: "PUBLIC_ORIGIN",
        })
    })?;
    Ok(format!("{origin}/v1/auth/sso/callback"))
}

/// The build's provider: `403 enterprise-feature` in the Community build.
fn provider(state: &AppState) -> Result<&dyn SsoProvider, ApiError> {
    if state.extensions.edition != ats_core::extensions::Edition::Enterprise {
        return Err(ApiError::EnterpriseFeature);
    }
    state
        .extensions
        .sso_provider
        .as_deref()
        .ok_or(ApiError::EnterpriseFeature)
}

fn owner_provider<'a>(
    state: &'a AppState,
    caller: &AuthContext,
) -> Result<&'a dyn SsoProvider, ApiError> {
    let provider = provider(state)?;
    if !provider.available(caller.organization_id, caller.license().at()) {
        return Err(ApiError::EnterpriseFeature);
    }
    caller.require(OrgPermission::SsoManage)?;
    Ok(provider)
}

/// Records the session's activity, or the key's use, for a success and for a refusal that came
/// after the credential was accepted (spec §7.1 step 4), once the handler's locks have ended
/// (ADR 0007 §1). The Community build's `403 enterprise-feature` writes nothing (§11).
async fn record_activity<T>(
    state: &AppState,
    caller: &DeferredSession,
    result: &Result<T, ApiError>,
) {
    if credential_accepted(result) && !matches!(result, Err(ApiError::EnterpriseFeature)) {
        caller.record_accepted(state).await;
    }
}

fn is_stale(expected: &Option<Option<String>>, stored: Option<&sso::StoredConfiguration>) -> bool {
    let current = stored.map(sso::StoredConfiguration::version);
    config_version::is_stale(expected.as_ref().map(Option::as_deref), current.as_deref())
}

async fn check_owner_under_lock(
    tx: &mut TenantTx,
    state: &AppState,
    caller: &AuthContext,
) -> Result<Timestamp, ApiError> {
    let caller = caller.session().ok_or(ApiError::Forbidden)?;
    let standing = repo::users::share_standing(tx, caller.user_id())
        .await?
        .filter(|row| row.status == Some(UserStatus::Active))
        .ok_or(ApiError::Unauthenticated)?;
    let session = repo::sessions::share_times(tx, caller.session_id())
        .await?
        .ok_or(ApiError::Unauthenticated)?;
    let now = state.clock.now();
    if session.user_id != caller.user_id() || session.revoked_or_expired(now) {
        return Err(ApiError::Unauthenticated);
    }
    if standing.org_role != Some(OrgRole::Owner) {
        return Err(ApiError::Forbidden);
    }
    Ok(now)
}

fn invalid_configuration(error: ConfigurationError) -> ApiError {
    let (pointer, code) = match error {
        ConfigurationError::IssuerInvalidUrl => ("/issuer", "issuer.invalid_url"),
        ConfigurationError::ClientIdInvalid => ("/client_id", "client_id.invalid"),
        ConfigurationError::ClientSecretInvalid => ("/client_secret", "client_secret.invalid"),
        ConfigurationError::ClientSecretRequired => ("/client_secret", "client_secret.required"),
        ConfigurationError::DomainsRequired => {
            ("/allowed_email_domains", "allowed_email_domains.required")
        }
        ConfigurationError::DomainsTooMany => {
            ("/allowed_email_domains", "allowed_email_domains.too_many")
        }
        ConfigurationError::DomainInvalid(index) => {
            return ApiError::Validation(vec![FieldError::with_code(
                format!("/allowed_email_domains/{index}"),
                "allowed_email_domains.invalid",
                error.to_string(),
            )]);
        }
    };
    ApiError::Validation(vec![FieldError::with_code(
        pointer,
        code,
        error.to_string(),
    )])
}

fn invalid_discovery(error: DiscoveryError) -> ApiError {
    let (code, message) = match error {
        DiscoveryError::PrivateAddress => (
            "issuer.private_address",
            "Enter an issuer whose host resolves to an allowed address.",
        ),
        DiscoveryError::Unreachable => (
            "issuer.unreachable",
            "The server could not fetch the issuer discovery document.",
        ),
        DiscoveryError::InvalidDiscovery => (
            "issuer.invalid_discovery",
            "The issuer discovery document does not support the required OIDC flow.",
        ),
    };
    ApiError::Validation(vec![FieldError::with_code("/issuer", code, message)])
}

fn save_error(error: sso::SaveError) -> ApiError {
    match error {
        sso::SaveError::EncryptionNotConfigured => ApiError::EncryptionNotConfigured,
        sso::SaveError::SecretRequired => {
            invalid_configuration(ConfigurationError::ClientSecretRequired)
        }
        sso::SaveError::Encryption(err) => ApiError::internal(err),
        sso::SaveError::Database(err) => err.into(),
    }
}

/// Read the organization's OIDC configuration. Requires the Enterprise edition and an owner.
#[utoipa::path(
    get,
    path = "/v1/sso/oidc",
    extensions(("x-enterprise-module" = json!("sso_saml"))),
    tag = "auth",
    operation_id = "getSsoConfiguration",
    responses(
        (status = 200, description = "The OIDC configuration without the client secret.", body = SsoConfiguration),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden or Enterprise Feature.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "No configuration exists for this organization.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_configuration(
    State(state): State<AppState>,
    caller: DeferredSession,
) -> Result<Json<SsoConfiguration>, ApiError> {
    let result = read(&state, &caller.0).await;
    record_activity(&state, &caller, &result).await;
    result
}

async fn read(state: &AppState, caller: &AuthContext) -> Result<Json<SsoConfiguration>, ApiError> {
    owner_provider(state, caller)?;
    let redirect_uri = callback_uri(state)?;
    let mut tx = caller.tenant_tx().await?;
    let saved = sso::get(&mut tx).await?;
    tx.commit().await?;
    Ok(Json(configuration_body(
        saved.ok_or(ApiError::NotFound)?,
        redirect_uri,
    )))
}

/// Save the organization's OIDC configuration. A new issuer or client ID requires a client
/// secret, even when a secret is already stored for the previous provider identity. With
/// `expected_version`, a save over another state fails with `409 sso-configuration-changed` and
/// stores nothing, unless the request has no `client_secret` and every member equals the stored
/// one.
#[utoipa::path(
    put,
    path = "/v1/sso/oidc",
    extensions(("x-enterprise-module" = json!("sso_saml"))),
    tag = "auth",
    operation_id = "putSsoConfiguration",
    request_body = PutSsoConfiguration,
    responses(
        (status = 200, description = "The saved configuration without the client secret.", body = SsoConfiguration),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden, CSRF Rejected, or Enterprise Feature.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "SSO Configuration Changed: the stored configuration is not the `expected_version`. Nothing was stored.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "The configuration or the issuer's discovery document is invalid.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Encryption Not Configured.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn put_configuration(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    caller: DeferredSession,
    request: Request,
) -> Result<Json<SsoConfiguration>, ApiError> {
    let result = save(&state, &caller.0, request, trace_id(&request_id)).await;
    record_activity(&state, &caller, &result).await;
    result
}

async fn save(
    state: &AppState,
    caller: &AuthContext,
    request: Request,
    trace_id: &str,
) -> Result<Json<SsoConfiguration>, ApiError> {
    let provider = owner_provider(state, caller)?;
    let ApiJson(input) = ApiJson::<PutSsoConfiguration>::from_request(request, state).await?;
    let user_id = caller.user_id().ok_or(ApiError::Forbidden)?;
    let redirect_uri = callback_uri(state)?;

    check_expected_version(&input.expected_version)?;
    let expected = input.expected_version;

    let mut tx = caller.tenant_tx().await?;
    let stored = sso::get(&mut tx).await?;
    tx.commit().await?;
    let validated = OidcConfiguration {
        issuer: input.issuer,
        client_id: input.client_id,
        client_secret: input.client_secret.map(Secret::new),
        allowed_email_domains: input.allowed_email_domains,
        enabled: input.enabled,
    }
    .validate(
        stored
            .as_ref()
            .map(|row| (row.issuer.as_str(), row.client_id.as_str())),
        provider.allows_private_issuers(),
    );
    // Before the validation result: an outdated page must not be told to enter a secret.
    if is_stale(&expected, stored.as_ref()) {
        return match (stored, validated) {
            (Some(stored), Ok(input)) if stored.is_unchanged_by(&input) => {
                Ok(Json(configuration_body(stored, redirect_uri)))
            }
            _ => Err(ApiError::SsoConfigurationChanged),
        };
    }
    let input = validated.map_err(invalid_configuration)?;
    provider
        .discover(&input.issuer, DiscoveryMode::Refresh, state.clock.now())
        .await
        .map_err(invalid_discovery)?;

    let mut tx = caller.guarded_tx(state.lock_timeout).await?;
    // Serializes the saves and the removal of one organization, so the compared row holds.
    repo::organizations::lock(&mut tx).await?;
    let now = check_owner_under_lock(&mut tx, state, caller).await?;
    let stored = sso::get(&mut tx).await?;
    if is_stale(&expected, stored.as_ref()) {
        // Nothing was written.
        tx.commit().await?;
        return match stored {
            Some(stored) if stored.is_unchanged_by(&input) => {
                Ok(Json(configuration_body(stored, redirect_uri)))
            }
            _ => Err(ApiError::SsoConfigurationChanged),
        };
    }
    let saved = sso::save(&mut tx, &input, user_id, now, state.secrets.as_deref())
        .await
        .map_err(save_error)?;
    tx.commit().await?;
    tracing::info!(
        event = "sso.configuration.saved",
        outcome = "success",
        organization_id = %caller.organization_id,
        user_id = %user_id,
        trace_id = trace_id,
        "security event"
    );
    Ok(Json(configuration_body(saved, redirect_uri)))
}

/// Remove the organization's OIDC configuration. Requires the Enterprise edition and an owner.
#[utoipa::path(
    delete,
    path = "/v1/sso/oidc",
    extensions(("x-enterprise-module" = json!("sso_saml"))),
    tag = "auth",
    operation_id = "deleteSsoConfiguration",
    responses(
        (status = 204, description = "The organization has no OIDC configuration."),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden, CSRF Rejected, or Enterprise Feature.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn delete_configuration(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    caller: DeferredSession,
) -> Result<StatusCode, ApiError> {
    let result = remove(&state, &caller.0, trace_id(&request_id)).await;
    record_activity(&state, &caller, &result).await;
    result
}

async fn remove(
    state: &AppState,
    caller: &AuthContext,
    trace_id: &str,
) -> Result<StatusCode, ApiError> {
    owner_provider(state, caller)?;
    let user_id = caller.user_id().ok_or(ApiError::Forbidden)?;
    let mut tx = caller.guarded_tx(state.lock_timeout).await?;
    repo::organizations::lock(&mut tx).await?;
    check_owner_under_lock(&mut tx, state, caller).await?;
    sso::delete(&mut tx).await?;
    tx.commit().await?;
    tracing::info!(
        event = "sso.configuration.deleted",
        outcome = "success",
        organization_id = %caller.organization_id,
        user_id = %user_id,
        trace_id = trace_id,
        "security event"
    );
    Ok(StatusCode::NO_CONTENT)
}
