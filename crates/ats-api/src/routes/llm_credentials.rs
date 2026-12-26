//! The organization's LLM provider configuration, bring-your-own-key (spec §7.9).
//!
//! The key is write-only: it is encrypted for the organization before it is stored (ADR 0003
//! §6), and no response or log line ever carries it. Every operation needs
//! `llm_credentials.manage`, which only owners and admins hold.

use ats_core::ai::EmbeddingSupport;
use ats_core::ai::ProviderKind;
use ats_core::auth::permissions::OrgPermission;
use ats_core::calibration::configuration::request_rescore;
use ats_core::llm_credentials::{self, CredentialsInput, SaveError, Saved};
use ats_core::queue::ResumeQueue;
use ats_core::repo;
use ats_core::repo::llm_credentials::StoredLlmCredentials;
use ats_core::secret::Secret;
use ats_core::talent::EmbeddingConfiguration;
use ats_core::tenancy::TenantTx;
use axum::extract::State;
use axum::http::StatusCode;
use axum::{Extension, Json};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::AuthContext;
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use crate::request_id::RequestId;
use crate::routes::auth::trace_id;
use crate::routes::patch::{check_expected_version, present};

/// An LLM provider an organization can use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "kebab-case")]
pub enum LlmProviderName {
    /// OpenAI and every API that follows its chat-completions shape.
    OpenaiCompatible,
    Anthropic,
    Gemini,
    /// Needs no key.
    Ollama,
}

impl LlmProviderName {
    fn kind(self) -> ProviderKind {
        match self {
            Self::OpenaiCompatible => ProviderKind::OpenAiCompatible,
            Self::Anthropic => ProviderKind::Anthropic,
            Self::Gemini => ProviderKind::Gemini,
            Self::Ollama => ProviderKind::Ollama,
        }
    }

    fn of(kind: ProviderKind) -> Result<Self, ApiError> {
        match kind {
            ProviderKind::OpenAiCompatible => Ok(Self::OpenaiCompatible),
            ProviderKind::Anthropic => Ok(Self::Anthropic),
            ProviderKind::Gemini => Ok(Self::Gemini),
            ProviderKind::Ollama => Ok(Self::Ollama),
            ProviderKind::Fake => Err(ApiError::internal(UnexpectedProvider)),
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("a stored LLM configuration names the test provider")]
struct UnexpectedProvider;

/// The organization's LLM provider configuration. Never the key.
#[derive(Debug, Serialize, ToSchema)]
pub struct LlmCredentials {
    pub provider: LlmProviderName,
    /// `null` for the provider's default endpoint.
    pub base_url: Option<String>,
    pub model: String,
    /// `null` when the organization has no embedding model.
    pub embedding_model: Option<String>,
    /// Whether a key is stored. The key itself is never returned.
    pub api_key_set: bool,
    /// Opaque. Send it back as `expected_version` to save over this state only.
    pub version: String,
    #[schema(format = "date-time")]
    pub updated_at: String,
    /// The user who saved it.
    #[schema(value_type = String, format = "uuid")]
    pub updated_by: Uuid,
}

/// A complete LLM provider configuration.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PutLlmCredentials {
    pub provider: LlmProviderName,
    /// An `http` or `https` URL without credentials, a query, or a fragment; `null` or absent
    /// for the provider's default endpoint.
    #[serde(default)]
    pub base_url: Option<String>,
    /// 1 to 200 characters.
    pub model: String,
    /// 1 to 200 characters; `null` or absent for none.
    #[serde(default)]
    pub embedding_model: Option<String>,
    /// The provider key, 1 to 4096 characters. Write-only: omit it (or send `null`) to keep the
    /// stored key while `provider` and `base_url` stay the same. When either changes, a provider
    /// that needs a key needs it again, and for `ollama` the stored key is removed. Storing one
    /// needs `SECRETS_ENCRYPTION_KEYS` on the server.
    #[serde(default)]
    #[schema(write_only)]
    pub api_key: Option<String>,
    /// The `version` the caller read, or `null` when it saw no configuration. Leave it out to
    /// replace whatever is stored.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<String>)]
    pub expected_version: Option<Option<String>>,
}

fn body(stored: StoredLlmCredentials) -> Result<LlmCredentials, ApiError> {
    Ok(LlmCredentials {
        version: stored.version(),
        provider: LlmProviderName::of(stored.provider)?,
        base_url: stored.base_url,
        model: stored.model,
        embedding_model: stored.embedding_model,
        api_key_set: stored.api_key_ciphertext.is_some(),
        updated_at: stored.updated_at.to_string(),
        updated_by: stored.updated_by.as_uuid(),
    })
}

/// The LLM provider configuration.
///
/// The organization's bring-your-own-key provider, model, and whether a key is stored. Needs
/// `llm_credentials.manage`.
#[utoipa::path(
    get,
    path = "/v1/llm-credentials",
    tag = "llm-credentials",
    operation_id = "getLlmCredentials",
    responses(
        (status = 200, description = "The configuration, without the key.", body = LlmCredentials),
        (status = 401, description = "Unauthenticated: no session, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the role lacks `llm_credentials.manage`.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: the organization has no LLM configuration.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_llm_credentials(ctx: AuthContext) -> Result<Json<LlmCredentials>, ApiError> {
    ctx.require(OrgPermission::LlmCredentialsManage)?;
    let mut tx = ctx.tenant_tx().await?;
    let stored = repo::llm_credentials::get(&mut tx)
        .await?
        .ok_or(ApiError::NotFound)?;
    tx.commit().await?;
    Ok(Json(body(stored)?))
}

/// Save the LLM provider configuration.
///
/// Replaces the whole configuration. `api_key` is encrypted for this organization before it is
/// stored. A stored key is only ever sent to the endpoint it was saved for: omit `api_key` to
/// keep the stored key only when `provider` and `base_url` both stay the same (`base_url` is
/// compared after trimming spaces and a trailing slash; adding, removing, or changing it counts as
/// a change). When either changes and `api_key` is omitted, a provider that needs a key fails with
/// `422 validation-failed` (pointer `/api_key`, code `api_key.required`) and nothing is stored,
/// and `ollama`, which needs no key, is saved with the stored key removed. Without
/// `SECRETS_ENCRYPTION_KEYS` on the server, a request with a key fails with
/// `503 encryption-not-configured` and stores nothing. With `expected_version`, a save over
/// another state fails with `409 llm-credentials-changed` and stores nothing, unless the request
/// has no `api_key` and every member equals the stored one. Needs `llm_credentials.manage`.
#[utoipa::path(
    put,
    path = "/v1/llm-credentials",
    tag = "llm-credentials",
    operation_id = "putLlmCredentials",
    request_body = PutLlmCredentials,
    responses(
        (status = 200, description = "The configuration after the change, without the key.", body = LlmCredentials),
        (status = 401, description = "Unauthenticated: no session, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the role lacks `llm_credentials.manage`; or CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "LLM Credentials Changed: the stored configuration is not the `expected_version`. Nothing was stored.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed. Codes: `expected_version.invalid`, `base_url.invalid`, `model.invalid_length`, `api_key.invalid_length`, `api_key.required` (the provider needs a key and none is submitted, and none is stored for the same `provider` and `base_url`); or a field is missing, unknown, or of the wrong type.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Encryption Not Configured: a key was submitted and the server has no `SECRETS_ENCRYPTION_KEYS`. Nothing was stored.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn put_llm_credentials(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    ctx: AuthContext,
    ApiJson(request): ApiJson<PutLlmCredentials>,
) -> Result<Json<LlmCredentials>, ApiError> {
    ctx.require(OrgPermission::LlmCredentialsManage)?;
    check_expected_version(&request.expected_version)?;
    let key_submitted = request.api_key.is_some();
    let valid = llm_credentials::validate(CredentialsInput {
        provider: request.provider.kind().as_str().to_owned(),
        base_url: request.base_url,
        model: request.model,
        embedding_model: request.embedding_model,
        api_key: request.api_key.map(Secret::new),
    })
    .map_err(|issues| ApiError::Validation(issues.into_iter().map(FieldError::from).collect()))?;
    // The permission above is users-only, so a key never reaches this line.
    let user_id = ctx.user_id().ok_or(ApiError::Forbidden)?;
    // Built on first use from the pool, so before the transaction holds a connection.
    let queue = state.resume_queue().await?;
    let mut tx = ctx.tenant_tx().await?;
    let before = embedding_configuration(&state, &mut tx).await?;
    let saved = llm_credentials::save_expecting(
        &mut tx,
        state.secrets.as_deref(),
        valid,
        user_id,
        state.clock.now(),
        request.expected_version.as_ref().map(Option::as_deref),
    )
    .await
    .map_err(|err| match err {
        SaveError::Changed => ApiError::LlmCredentialsChanged,
        SaveError::EncryptionNotConfigured => ApiError::EncryptionNotConfigured,
        SaveError::Invalid(issues) => {
            ApiError::Validation(issues.into_iter().map(FieldError::from).collect())
        }
        SaveError::Encrypt(err) => ApiError::internal(err),
        SaveError::Db(err) => err.into(),
    })?;
    let saved = match saved {
        Saved::Written(saved) => saved,
        Saved::Unchanged(stored) => return Ok(Json(body(stored)?)),
    };
    rescore_on_change(&state, queue, &mut tx, before).await?;
    tx.commit().await?;
    tracing::info!(
        event = "llm_credentials.saved",
        outcome = "success",
        organization_id = %ctx.organization_id,
        user_id = %user_id,
        provider = saved.provider.as_str(),
        key_replaced = key_submitted,
        trace_id = trace_id(&request_id),
        "security event"
    );
    Ok(Json(body(saved)?))
}

/// The configuration that vectors are stored under now, read under the organization lock so a
/// concurrent save cannot move it.
async fn embedding_configuration(
    state: &AppState,
    tx: &mut TenantTx,
) -> Result<Option<EmbeddingConfiguration>, ApiError> {
    let Some(gateway) = &state.llm_gateway else {
        return Ok(None);
    };
    repo::organizations::lock(tx).await?;
    Ok(
        match gateway
            .embedding_support(tx, false)
            .await
            .map_err(ApiError::internal)?
        {
            EmbeddingSupport::Configured(configuration)
            | EmbeddingSupport::Unusable(configuration) => Some(configuration),
            EmbeddingSupport::Unsupported | EmbeddingSupport::NotConfigured => None,
        },
    )
}

/// Enqueues the organization's one scan in the transaction that changed the configuration
/// (ADR 0016 A4).
async fn rescore_on_change(
    state: &AppState,
    queue: &dyn ResumeQueue,
    tx: &mut TenantTx,
    before: Option<EmbeddingConfiguration>,
) -> Result<(), ApiError> {
    let after = embedding_configuration(state, tx).await?;
    match after {
        Some(after) if before.as_ref() != Some(&after) => {
            Ok(request_rescore(queue, tx, &after).await?)
        }
        _ => Ok(()),
    }
}

/// Remove the LLM provider configuration.
///
/// Deletes the configuration and its key; the organization's next LLM call fails as not
/// configured. Idempotent. Needs `llm_credentials.manage`.
#[utoipa::path(
    delete,
    path = "/v1/llm-credentials",
    tag = "llm-credentials",
    operation_id = "deleteLlmCredentials",
    responses(
        (status = 204, description = "No configuration is stored any more."),
        (status = 401, description = "Unauthenticated: no session, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the role lacks `llm_credentials.manage`; or CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn delete_llm_credentials(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    ctx: AuthContext,
) -> Result<StatusCode, ApiError> {
    ctx.require(OrgPermission::LlmCredentialsManage)?;
    // The permission above is users-only, so a key never reaches this line.
    let user_id = ctx.user_id().ok_or(ApiError::Forbidden)?;
    // Built on first use from the pool, so before the transaction holds a connection.
    let queue = state.resume_queue().await?;
    let mut tx = ctx.tenant_tx().await?;
    // Behind a save that compares versions, also without a gateway to read the fence.
    repo::organizations::lock(&mut tx).await?;
    let before = embedding_configuration(&state, &mut tx).await?;
    let removed = repo::llm_credentials::delete(&mut tx).await?;
    rescore_on_change(&state, queue, &mut tx, before).await?;
    tx.commit().await?;
    if removed {
        tracing::info!(
            event = "llm_credentials.deleted",
            outcome = "success",
            organization_id = %ctx.organization_id,
            user_id = %user_id,
            trace_id = trace_id(&request_id),
            "security event"
        );
    }
    Ok(StatusCode::NO_CONTENT)
}
