//! Webhook endpoints, their test events, and their delivery log (MCP and webhooks spec §7.5).
//! Every operation needs `webhooks.manage`, which only owners and admins hold, never an API
//! key. The signing secret is returned by creation and rotation only, and is never logged.

use ats_core::auth::permissions::OrgPermission;
use ats_core::ids::{UserId, WebhookDeliveryId, WebhookEndpointId};
use ats_core::privacy::audit::TraceId;
use ats_core::repo::webhooks::{DeliveryRow, EndpointRow, timestamp};
use ats_core::secret::Secret;
use ats_core::webhooks::endpoints::{self, Context, EndpointChange, EndpointError, NewEndpoint};
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::AuthContext;
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use crate::request_id::RequestId;
use crate::routes::auth::trace_id;
use crate::routes::patch::present;
use crate::routes::team::database_error;

const PAGE: i64 = 50;

/// A webhook endpoint. Never its secret.
#[derive(Debug, Serialize, ToSchema)]
pub struct WebhookEndpoint {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub url: String,
    pub description: Option<String>,
    /// `job.approval_requested`, `shortlist.ready_for_review`, or `offer.approval_requested`.
    pub events: Vec<String>,
    pub enabled: bool,
    #[schema(format = "date-time")]
    pub secret_rotated_at: String,
    #[schema(format = "date-time")]
    pub created_at: String,
    #[schema(format = "date-time")]
    pub updated_at: String,
}

/// An endpoint with its new signing secret.
#[derive(Serialize, ToSchema)]
pub struct WebhookEndpointWithSecret {
    #[serde(flatten)]
    pub endpoint: WebhookEndpoint,
    /// The signing secret. It is not returned again.
    pub secret: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct WebhookEndpointList {
    pub items: Vec<WebhookEndpoint>,
}

#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateWebhookEndpoint {
    /// An absolute `https` URL of at most 2,048 characters.
    pub url: String,
    /// At most 200 characters.
    #[serde(default)]
    pub description: Option<String>,
    pub events: Vec<String>,
    /// Default `true`.
    #[serde(default)]
    pub enabled: Option<bool>,
}

/// Any of the members; an absent one stays as it is.
#[derive(Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateWebhookEndpoint {
    #[serde(default)]
    pub url: Option<String>,
    /// `null` clears it.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<String>)]
    pub description: Option<Option<String>>,
    #[serde(default)]
    pub events: Option<Vec<String>>,
    #[serde(default)]
    pub enabled: Option<bool>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct WebhookDeliveryAccepted {
    #[schema(value_type = String, format = "uuid")]
    pub delivery_id: Uuid,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct WebhookDeliveryEvent {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub r#type: String,
    #[schema(format = "date-time")]
    pub created_at: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct WebhookDelivery {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub event: WebhookDeliveryEvent,
    /// `pending`, `succeeded`, `failed`, or `cancelled`.
    pub status: String,
    pub attempts: i32,
    pub last_status_code: Option<i32>,
    /// `timeout`, `connect`, `dns`, `blocked_address`, `tls`, `redirect`, or `http_status`.
    pub last_error: Option<String>,
    #[schema(format = "date-time")]
    pub next_attempt_at: Option<String>,
    #[schema(format = "date-time")]
    pub last_attempt_at: Option<String>,
    #[schema(format = "date-time")]
    pub succeeded_at: Option<String>,
    #[schema(value_type = Option<String>, format = "uuid")]
    pub redelivery_of: Option<Uuid>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct WebhookDeliveryList {
    pub items: Vec<WebhookDelivery>,
    /// Pass it as `cursor` for the next page; `null` on the last page.
    pub next_cursor: Option<String>,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct DeliveryQuery {
    /// Only deliveries of this status.
    pub status: Option<String>,
    /// The `next_cursor` of the previous page.
    pub cursor: Option<String>,
}

fn time(value: i64) -> String {
    timestamp(value).to_string()
}

fn body(row: EndpointRow) -> WebhookEndpoint {
    WebhookEndpoint {
        id: row.id,
        url: row.url,
        description: row.description,
        events: row.events,
        enabled: row.enabled,
        secret_rotated_at: time(row.secret_rotated_at),
        created_at: time(row.created_at),
        updated_at: time(row.updated_at),
    }
}

fn with_secret((row, secret): (EndpointRow, Secret<String>)) -> WebhookEndpointWithSecret {
    WebhookEndpointWithSecret {
        endpoint: body(row),
        secret: secret.expose().clone(),
    }
}

fn delivery_body(row: DeliveryRow) -> WebhookDelivery {
    WebhookDelivery {
        id: row.id,
        event: WebhookDeliveryEvent {
            id: row.event_id,
            r#type: row.event_type,
            created_at: time(row.event_created_at),
        },
        status: row.status,
        attempts: row.attempts,
        last_status_code: row.last_status_code,
        last_error: row.last_error,
        next_attempt_at: row.next_attempt_at.map(time),
        last_attempt_at: row.last_attempt_at.map(time),
        succeeded_at: row.succeeded_at.map(time),
        redelivery_of: row.redelivery_of,
    }
}

fn endpoint_id(raw: &str) -> Result<WebhookEndpointId, ApiError> {
    Uuid::parse_str(raw)
        .map(WebhookEndpointId::from_uuid)
        .map_err(|_| ApiError::NotFound)
}

/// The signed-in person, holding `webhooks.manage`.
fn manager(ctx: &AuthContext) -> Result<UserId, ApiError> {
    ctx.require(OrgPermission::WebhooksManage)?;
    ctx.user_id().ok_or(ApiError::Forbidden)
}

fn context(state: &AppState, request_id: &Option<Extension<RequestId>>, by: UserId) -> Context {
    Context {
        by,
        trace_id: TraceId::parse(trace_id(request_id)),
        now: state.clock.now(),
    }
}

fn failed(state: &AppState, error: EndpointError) -> ApiError {
    match error {
        EndpointError::NotFound => ApiError::NotFound,
        EndpointError::Limit => ApiError::WebhookLimit,
        EndpointError::Invalid(issues) => {
            ApiError::Validation(issues.into_iter().map(FieldError::from).collect())
        }
        EndpointError::Url(rule) => ApiError::WebhookUrlRejected { rule },
        EndpointError::EncryptionNotConfigured => ApiError::EncryptionNotConfigured,
        EndpointError::StillPending => ApiError::Conflict {
            detail: "The delivery is still pending.",
        },
        EndpointError::Disabled => ApiError::WebhookEndpointDisabled,
        EndpointError::Encrypt(err) => ApiError::internal(err),
        EndpointError::Db(err) => database_error(err, state.lock_timeout),
    }
}

/// Create a webhook endpoint.
#[utoipa::path(
    post, path = "/v1/webhook-endpoints", tag = "webhooks", operation_id = "createWebhookEndpoint",
    request_body = CreateWebhookEndpoint,
    responses(
        (status = 201, description = "The endpoint and its signing secret, shown only here.", body = WebhookEndpointWithSecret),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the principal lacks `webhooks.manage`; or CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Conflict: 10 endpoints exist (`code` `webhooks.limit`).", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed, or Webhook URL Rejected with the rule in `code`.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Encryption Not Configured (nothing was stored), or a lock timeout.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn create_webhook_endpoint(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    ctx: AuthContext,
    ApiJson(request): ApiJson<CreateWebhookEndpoint>,
) -> Result<(StatusCode, Json<WebhookEndpointWithSecret>), ApiError> {
    let by = manager(&ctx)?;
    let mut tx = ctx.guarded_tx(state.lock_timeout).await?;
    let created = endpoints::create(
        &mut tx,
        &context(&state, &request_id, by),
        state.secrets.as_deref(),
        &state.webhooks,
        NewEndpoint {
            url: request.url,
            description: request.description,
            events: request.events,
            enabled: request.enabled.unwrap_or(true),
        },
    )
    .await
    .map_err(|err| failed(&state, err))?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(with_secret(created))))
}

/// List the webhook endpoints.
#[utoipa::path(
    get, path = "/v1/webhook-endpoints", tag = "webhooks", operation_id = "listWebhookEndpoints",
    responses(
        (status = 200, description = "Every endpoint of the organization, oldest first.", body = WebhookEndpointList),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn list_webhook_endpoints(
    ctx: AuthContext,
) -> Result<Json<WebhookEndpointList>, ApiError> {
    manager(&ctx)?;
    let mut tx = ctx.tenant_tx().await?;
    let rows = endpoints::list(&mut tx).await?;
    tx.commit().await?;
    Ok(Json(WebhookEndpointList {
        items: rows.into_iter().map(body).collect(),
    }))
}

/// Read a webhook endpoint.
#[utoipa::path(
    get, path = "/v1/webhook-endpoints/{endpoint_id}", tag = "webhooks", operation_id = "getWebhookEndpoint",
    params(("endpoint_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "The endpoint.", body = WebhookEndpoint),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_webhook_endpoint(
    State(state): State<AppState>,
    ctx: AuthContext,
    Path(raw): Path<String>,
) -> Result<Json<WebhookEndpoint>, ApiError> {
    manager(&ctx)?;
    let id = endpoint_id(&raw)?;
    let mut tx = ctx.tenant_tx().await?;
    let row = endpoints::get(&mut tx, id)
        .await
        .map_err(|err| failed(&state, err))?;
    tx.commit().await?;
    Ok(Json(body(row)))
}

/// Change a webhook endpoint.
#[utoipa::path(
    patch, path = "/v1/webhook-endpoints/{endpoint_id}", tag = "webhooks", operation_id = "updateWebhookEndpoint",
    description = "Disabling cancels the pending deliveries; enabling again does not resume them.",
    params(("endpoint_id" = String, Path, format = "uuid")),
    request_body = UpdateWebhookEndpoint,
    responses(
        (status = 200, description = "The endpoint after the change.", body = WebhookEndpoint),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden, or CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed, or Webhook URL Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable lock timeout.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn update_webhook_endpoint(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    ctx: AuthContext,
    Path(raw): Path<String>,
    ApiJson(request): ApiJson<UpdateWebhookEndpoint>,
) -> Result<Json<WebhookEndpoint>, ApiError> {
    let by = manager(&ctx)?;
    let id = endpoint_id(&raw)?;
    let mut tx = ctx.guarded_tx(state.lock_timeout).await?;
    let row = endpoints::update(
        &mut tx,
        &context(&state, &request_id, by),
        &state.webhooks,
        id,
        EndpointChange {
            url: request.url,
            description: request.description,
            events: request.events,
            enabled: request.enabled,
        },
    )
    .await
    .map_err(|err| failed(&state, err))?;
    tx.commit().await?;
    Ok(Json(body(row)))
}

/// Delete a webhook endpoint.
#[utoipa::path(
    delete, path = "/v1/webhook-endpoints/{endpoint_id}", tag = "webhooks", operation_id = "deleteWebhookEndpoint",
    params(("endpoint_id" = String, Path, format = "uuid")),
    responses(
        (status = 204, description = "Deleted with its deliveries; none is attempted again."),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden, or CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable lock timeout.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn delete_webhook_endpoint(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    ctx: AuthContext,
    Path(raw): Path<String>,
) -> Result<StatusCode, ApiError> {
    let by = manager(&ctx)?;
    let id = endpoint_id(&raw)?;
    let mut tx = ctx.guarded_tx(state.lock_timeout).await?;
    endpoints::delete(&mut tx, &context(&state, &request_id, by), id)
        .await
        .map_err(|err| failed(&state, err))?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Replace a webhook signing secret.
#[utoipa::path(
    post, path = "/v1/webhook-endpoints/{endpoint_id}/rotate-secret", tag = "webhooks", operation_id = "rotateWebhookSecret",
    params(("endpoint_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "The endpoint and its new secret, shown only here.", body = WebhookEndpointWithSecret),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden, or CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Encryption Not Configured, or a lock timeout.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn rotate_webhook_secret(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    ctx: AuthContext,
    Path(raw): Path<String>,
) -> Result<Json<WebhookEndpointWithSecret>, ApiError> {
    let by = manager(&ctx)?;
    let id = endpoint_id(&raw)?;
    let mut tx = ctx.guarded_tx(state.lock_timeout).await?;
    let rotated = endpoints::rotate_secret(
        &mut tx,
        &context(&state, &request_id, by),
        state.secrets.as_deref(),
        id,
    )
    .await
    .map_err(|err| failed(&state, err))?;
    tx.commit().await?;
    Ok(Json(with_secret(rotated)))
}

/// Send a test event.
#[utoipa::path(
    post, path = "/v1/webhook-endpoints/{endpoint_id}/test", tag = "webhooks", operation_id = "testWebhookEndpoint",
    params(("endpoint_id" = String, Path, format = "uuid")),
    responses(
        (status = 202, description = "A `webhook.test` delivery is queued, also for a disabled endpoint.", body = WebhookDeliveryAccepted),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden, or CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable lock timeout.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn test_webhook_endpoint(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    ctx: AuthContext,
    Path(raw): Path<String>,
) -> Result<(StatusCode, Json<WebhookDeliveryAccepted>), ApiError> {
    let by = manager(&ctx)?;
    let id = endpoint_id(&raw)?;
    let queue = state.webhook_queue().await?;
    let mut tx = ctx.guarded_tx(state.lock_timeout).await?;
    let delivery = endpoints::send_test(&mut tx, &context(&state, &request_id, by), queue, id)
        .await
        .map_err(|err| failed(&state, err))?;
    tx.commit().await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(WebhookDeliveryAccepted {
            delivery_id: delivery.as_uuid(),
        }),
    ))
}

/// Send one delivery again.
#[utoipa::path(
    post, path = "/v1/webhook-endpoints/{endpoint_id}/deliveries/{delivery_id}/redeliver", tag = "webhooks", operation_id = "redeliverWebhook",
    params(("endpoint_id" = String, Path, format = "uuid"), ("delivery_id" = String, Path, format = "uuid")),
    responses(
        (status = 202, description = "A new delivery of the same event is queued.", body = WebhookDeliveryAccepted),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden, or CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Conflict: the original is still pending, or the endpoint is disabled and the delivery is not a test (`code` `webhooks.endpoint_disabled`).", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Retryable lock timeout.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn redeliver_webhook(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    ctx: AuthContext,
    Path((raw, raw_delivery)): Path<(String, String)>,
) -> Result<(StatusCode, Json<WebhookDeliveryAccepted>), ApiError> {
    let by = manager(&ctx)?;
    let id = endpoint_id(&raw)?;
    let original = Uuid::parse_str(&raw_delivery)
        .map(WebhookDeliveryId::from_uuid)
        .map_err(|_| ApiError::NotFound)?;
    let queue = state.webhook_queue().await?;
    let mut tx = ctx.guarded_tx(state.lock_timeout).await?;
    let delivery = endpoints::redeliver(
        &mut tx,
        &context(&state, &request_id, by),
        queue,
        id,
        original,
    )
    .await
    .map_err(|err| failed(&state, err))?;
    tx.commit().await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(WebhookDeliveryAccepted {
            delivery_id: delivery.as_uuid(),
        }),
    ))
}

fn encode_cursor(row: &DeliveryRow) -> String {
    format!("{}.{}", row.created_at, row.id.simple())
}

fn decode_cursor(text: &str) -> Option<(Timestamp, Uuid)> {
    let (at, id) = text.split_once('.')?;
    Some((
        Timestamp::from_microsecond(at.parse().ok()?).ok()?,
        Uuid::parse_str(id).ok()?,
    ))
}

/// The delivery log of an endpoint.
#[utoipa::path(
    get, path = "/v1/webhook-endpoints/{endpoint_id}/deliveries", tag = "webhooks", operation_id = "listWebhookDeliveries",
    params(("endpoint_id" = String, Path, format = "uuid"), DeliveryQuery),
    responses(
        (status = 200, description = "A page, newest first. Deliveries are kept 30 days.", body = WebhookDeliveryList),
        (status = 400, description = "Malformed Request: an unknown `status` or `cursor`.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn list_webhook_deliveries(
    State(state): State<AppState>,
    ctx: AuthContext,
    Path(raw): Path<String>,
    query: Result<Query<DeliveryQuery>, QueryRejection>,
) -> Result<Json<WebhookDeliveryList>, ApiError> {
    manager(&ctx)?;
    let id = endpoint_id(&raw)?;
    let Query(query) = query.map_err(|_| ApiError::MalformedRequest)?;
    let status = query.status.as_deref();
    if status
        .is_some_and(|status| !["pending", "succeeded", "failed", "cancelled"].contains(&status))
    {
        return Err(ApiError::MalformedRequest);
    }
    let before = query
        .cursor
        .as_deref()
        .map(|text| decode_cursor(text).ok_or(ApiError::MalformedRequest))
        .transpose()?;
    let mut tx = ctx.tenant_tx().await?;
    let mut rows = endpoints::deliveries(&mut tx, id, status, before, PAGE + 1)
        .await
        .map_err(|err| failed(&state, err))?;
    tx.commit().await?;
    let more = rows.len() > PAGE as usize;
    rows.truncate(PAGE as usize);
    let next_cursor = rows.last().filter(|_| more).map(encode_cursor);
    Ok(Json(WebhookDeliveryList {
        items: rows.into_iter().map(delivery_body).collect(),
        next_cursor,
    }))
}
