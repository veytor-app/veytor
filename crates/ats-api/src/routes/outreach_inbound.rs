//! The signed relay is the sole authority for this public endpoint.
use crate::{
    app::AppState,
    error::{ApiError, ProblemDetails},
};
use ats_core::outreach::inbound_email::{InboundEmailEvent, InboundEmailSource, SIGNATURE};
use axum::{
    body::Bytes,
    extract::{Path, State, rejection::BytesRejection},
    http::{HeaderMap, StatusCode},
};

#[utoipa::path(
    post,
    path = "/v1/webhooks/email/inbound/{adapter}",
    tag = "outreach",
    operation_id = "receiveOutreachEmail",
    params(("adapter" = String, Path, description = "generic_json"),
        ("X-Veytor-Signature" = String, Header, description = "sha256= followed by the hex HMAC-SHA256 of the raw body.")),
    request_body(content = InboundEmailEvent, content_type = "application/json"),
    responses(
        (status = 200, description = "Accepted."),
        (status = 401, description = "webhook-signature-invalid", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 413, description = "Payload Too Large.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Deliver again later.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn receive(
    State(state): State<AppState>,
    Path(adapter): Path<String>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<StatusCode, ApiError> {
    let body = body.map_err(|error| {
        if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
            ApiError::PayloadTooLarge
        } else {
            ApiError::service_unavailable(error)
        }
    })?;
    let mut signatures = headers.get_all(SIGNATURE).iter();
    let signature = signatures.next().map(|s| s.as_bytes());
    if adapter != "generic_json"
        || signatures.next().is_some()
        || !state.outreach_inbound.verify(signature, &body)
    {
        return Err(ApiError::WebhookSignatureInvalid);
    }
    let Ok(events) = state.outreach_inbound.parse(&body) else {
        return Ok(StatusCode::OK);
    };
    if let (Some(keys), Some(hash)) = (&state.outreach_keys, &state.screening_hash_key) {
        for event in events {
            if let InboundEmailEvent::Bounce {
                original_message_id,
                recipient,
                permanent: true,
            } = event
            {
                ats_core::repo::outreach::notice::bounce_at(
                    &state.pool,
                    keys,
                    hash,
                    &original_message_id,
                    &recipient,
                    state.clock.now(),
                )
                .await
                .map_err(ApiError::service_unavailable)?;
            }
        }
    }
    Ok(StatusCode::OK)
}
