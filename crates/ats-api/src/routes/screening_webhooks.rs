//! The WhatsApp Cloud API webhooks (async screening spec §7.6, ADR 0018 A2). Public routes: the
//! request is authenticated by the account's secrets alone. The signature is checked over the raw
//! body before anything reads it, and every authentication failure is the same `401`.

use ats_core::ids::ChannelAccountId;
use ats_core::messaging::adapters::{whatsapp_signature, whatsapp_webhook};
use ats_core::messaging::inbound::Services;
use ats_core::messaging::ingress::{self, Ingest, WebhookAccount};
use ats_core::resumes::hooks::Hooks;
use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::IntoResponse;
use serde::Deserialize;
use utoipa::IntoParams;
use uuid::Uuid;

use crate::app::AppState;
use crate::error::{ApiError, ProblemDetails};

/// The largest webhook body (ADR 0018 A2).
pub const MAX_WHATSAPP_BODY_BYTES: usize = 1024 * 1024;

const SIGNATURE_HEADER: &str = "x-hub-signature-256";

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct Handshake {
    #[serde(rename = "hub.mode")]
    mode: Option<String>,
    #[serde(rename = "hub.verify_token")]
    verify_token: Option<String>,
    #[serde(rename = "hub.challenge")]
    challenge: Option<String>,
}

async fn account(state: &AppState, raw: &str) -> Result<WebhookAccount, ApiError> {
    let id = Uuid::parse_str(raw).map_err(|_| ApiError::WebhookSignatureInvalid)?;
    WebhookAccount::load(&state.pool, ChannelAccountId::from_uuid(id))
        .await?
        .ok_or(ApiError::WebhookSignatureInvalid)
}

/// Answer Meta's subscription handshake.
#[utoipa::path(
    get,
    path = "/v1/webhooks/messaging/whatsapp_cloud/{account_id}",
    tag = "screening",
    operation_id = "verifyWhatsappWebhook",
    params(("account_id" = String, Path, format = "uuid"), Handshake),
    responses(
        (status = 200, description = "The challenge.", body = String, content_type = "text/plain"),
        (status = 401, description = "`webhook-signature-invalid`: the token is wrong, or the account is unknown or disabled.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn verify_whatsapp_webhook(
    State(state): State<AppState>,
    Path(raw): Path<String>,
    Query(handshake): Query<Handshake>,
) -> Result<impl IntoResponse, ApiError> {
    let account = account(&state, &raw).await?;
    let stored = account
        .verify_token(state.secrets.as_deref())
        .map_err(ApiError::service_unavailable)?
        .ok_or(ApiError::WebhookSignatureInvalid)?;
    let matches = handshake
        .verify_token
        .is_some_and(|token| whatsapp_signature::verify_token_matches(&stored, &token));
    match (handshake.mode.as_deref(), handshake.challenge) {
        (Some("subscribe"), Some(challenge)) if matches => Ok((
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            challenge,
        )),
        _ => Err(ApiError::WebhookSignatureInvalid),
    }
}

/// Receive WhatsApp messages and delivery receipts.
#[utoipa::path(
    post,
    path = "/v1/webhooks/messaging/whatsapp_cloud/{account_id}",
    tag = "screening",
    operation_id = "receiveWhatsappWebhook",
    params(
        ("account_id" = String, Path, format = "uuid"),
        ("X-Hub-Signature-256" = String, Header, description = "`sha256=` and the HMAC-SHA256 of the raw body under the app secret."),
    ),
    request_body(content = Object, content_type = "application/json"),
    responses(
        (status = 200, description = "Accepted."),
        (status = 401, description = "`webhook-signature-invalid`: the signature is missing or wrong, or the account is unknown or disabled.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 413, description = "Payload Too Large.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable. Deliver again later.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn receive_whatsapp_webhook(
    State(state): State<AppState>,
    Path(raw): Path<String>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<StatusCode, ApiError> {
    let body = body.map_err(|rejection| {
        if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
            ApiError::PayloadTooLarge
        } else {
            ApiError::service_unavailable(rejection)
        }
    })?;
    let account = account(&state, &raw).await?;
    let secret = account
        .app_secret(state.secrets.as_deref())
        .map_err(ApiError::service_unavailable)?
        .ok_or(ApiError::WebhookSignatureInvalid)?;
    let signature = headers.get(SIGNATURE_HEADER).map(|value| value.as_bytes());
    if !whatsapp_signature::verify_signature(&secret, &body, signature) {
        return Err(ApiError::WebhookSignatureInvalid);
    }

    let (Some(hash_key), Some(config)) = (&state.screening_hash_key, &state.screening) else {
        return Err(ApiError::service_unavailable(
            "screening messaging is not configured",
        ));
    };
    let events = whatsapp_webhook::parse(&body, account.provider_account_id(), account.sender_id());
    let queues = state.screening_queues().await?;
    let resumes = state.resume_queue().await?;
    let services = Services {
        secret_keys: state.secrets.as_deref(),
        resumes: Hooks {
            keys: &state.digest_keys,
            queue: resumes,
        },
        hash_key,
        delivery: queues,
        turns: queues,
        page_key: &config.page_key,
    };
    let applied = ingress::ingest(&state.pool, &services, state.lock_timeout, &account, events)
        .await
        .map_err(|error| match error {
            ats_core::db::DbError::LockTimeout => ApiError::lock_timeout(state.lock_timeout),
            error => ApiError::service_unavailable(error),
        })?;
    match applied {
        Ingest::Accepted => Ok(StatusCode::OK),
        Ingest::ResultPending => Err(ApiError::service_unavailable(
            "a receipt arrived before the result of its send",
        )),
        Ingest::Fenced => Err(ApiError::WebhookSignatureInvalid),
    }
}
