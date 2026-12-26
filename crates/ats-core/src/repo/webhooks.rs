//! `webhook_endpoints`, `webhook_events`, and `webhook_deliveries`, through the caller's own
//! tenant transaction. The secret is stored and returned only as ciphertext. Every time comes
//! from the caller's clock, never from the database's.

use jiff::Timestamp;
use serde_json::Value;
use uuid::Uuid;

use crate::db::DbError;
use crate::ids::{BusinessUnitId, UserId, WebhookDeliveryId, WebhookEndpointId, WebhookEventId};
use crate::repo::{from_micros, micros, tenant_sql};
use crate::tenancy::TenantTx;

/// An endpoint as stored.
#[derive(Clone, sqlx::FromRow)]
pub struct EndpointRow {
    pub id: Uuid,
    pub url: String,
    pub description: Option<String>,
    pub events: Vec<String>,
    pub enabled: bool,
    pub secret_ciphertext: Vec<u8>,
    pub secret_rotated_at: i64,
    pub created_at: i64,
    pub updated_at: i64,
}

/// An event as stored.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct EventRow {
    pub id: Uuid,
    pub business_unit_id: Option<Uuid>,
    pub r#type: String,
    pub data: Value,
    pub created_at: i64,
}

/// A delivery with the event it carries, as the delivery log shows it.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct DeliveryRow {
    pub id: Uuid,
    pub endpoint_id: Uuid,
    pub event_id: Uuid,
    pub event_type: String,
    pub event_created_at: i64,
    pub status: String,
    pub attempts: i32,
    pub next_attempt_at: Option<i64>,
    pub last_status_code: Option<i32>,
    pub last_error: Option<String>,
    pub redelivery_of: Option<Uuid>,
    pub claim_token: Option<Uuid>,
    pub claimed_until: Option<i64>,
    pub created_at: i64,
    pub last_attempt_at: Option<i64>,
    pub succeeded_at: Option<i64>,
}

macro_rules! endpoint_columns {
    () => {
        "id, url, description, events, enabled, secret_ciphertext,
    (extract(epoch FROM secret_rotated_at) * 1000000)::bigint AS secret_rotated_at,
    (extract(epoch FROM created_at) * 1000000)::bigint AS created_at,
    (extract(epoch FROM updated_at) * 1000000)::bigint AS updated_at"
    };
}

macro_rules! delivery_select {
    () => {
        "SELECT d.id, d.endpoint_id, d.event_id, e.type AS event_type,
    (extract(epoch FROM e.created_at) * 1000000)::bigint AS event_created_at,
    d.status, d.attempts,
    (extract(epoch FROM d.next_attempt_at) * 1000000)::bigint AS next_attempt_at,
    d.last_status_code, d.last_error, d.redelivery_of, d.claim_token,
    (extract(epoch FROM d.claimed_until) * 1000000)::bigint AS claimed_until,
    (extract(epoch FROM d.created_at) * 1000000)::bigint AS created_at,
    (extract(epoch FROM d.last_attempt_at) * 1000000)::bigint AS last_attempt_at,
    (extract(epoch FROM d.succeeded_at) * 1000000)::bigint AS succeeded_at
FROM webhook_deliveries d
JOIN webhook_events e ON e.organization_id = d.organization_id AND e.id = d.event_id
"
    };
}

const COUNT_ENDPOINTS: &str =
    "SELECT count(*) FROM webhook_endpoints WHERE /*tenant*/organization_id = $1";

const INSERT_ENDPOINT: &str = concat!(
    "INSERT INTO webhook_endpoints
    (organization_id, id, url, description, events, enabled, secret_ciphertext,
     secret_rotated_at, created_by, created_at, updated_by, updated_at)
VALUES ($1, $2, $3, $4, $5, $6, $7, to_timestamp($8::float8 / 1000000), $9,
    to_timestamp($8::float8 / 1000000), $9, to_timestamp($8::float8 / 1000000))
RETURNING ",
    endpoint_columns!()
);

const LIST_ENDPOINTS: &str = concat!(
    "SELECT ",
    endpoint_columns!(),
    " FROM webhook_endpoints WHERE /*tenant*/organization_id = $1 ORDER BY webhook_endpoints.created_at, id"
);

const GET_ENDPOINT: &str = concat!(
    "SELECT ",
    endpoint_columns!(),
    " FROM webhook_endpoints WHERE /*tenant*/organization_id = $1 AND id = $2"
);

const LOCK_ENDPOINT: &str = concat!(
    "SELECT ",
    endpoint_columns!(),
    " FROM webhook_endpoints WHERE /*tenant*/organization_id = $1 AND id = $2 FOR UPDATE"
);

/// `enabled` is re-evaluated on a row that changed while this waited, at `READ COMMITTED`.
const LOCK_SUBSCRIBERS: &str = "\
SELECT id FROM webhook_endpoints
WHERE /*tenant*/organization_id = $1 AND enabled AND $2 = ANY (events)
ORDER BY id FOR SHARE";

const UPDATE_ENDPOINT: &str = concat!(
    "UPDATE webhook_endpoints SET url = $3, description = $4, events = $5, enabled = $6,
    updated_by = $7, updated_at = to_timestamp($8::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND id = $2
RETURNING ",
    endpoint_columns!()
);

const ROTATE_SECRET: &str = concat!(
    "UPDATE webhook_endpoints SET secret_ciphertext = $3,
    secret_rotated_at = to_timestamp($5::float8 / 1000000), updated_by = $4,
    updated_at = to_timestamp($5::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND id = $2
RETURNING ",
    endpoint_columns!()
);

const DELETE_ENDPOINT: &str =
    "DELETE FROM webhook_endpoints WHERE /*tenant*/organization_id = $1 AND id = $2";

const CANCEL_PENDING: &str = "\
UPDATE webhook_deliveries SET status = 'cancelled', next_attempt_at = NULL,
    claim_token = NULL, claimed_until = NULL
WHERE /*tenant*/organization_id = $1 AND endpoint_id = $2 AND status = 'pending'";

const INSERT_EVENT: &str = "\
INSERT INTO webhook_events (organization_id, id, business_unit_id, type, data, created_at)
VALUES ($1, $2, $3, $4, $5, to_timestamp($6::float8 / 1000000))";

const GET_EVENT: &str = "\
SELECT id, business_unit_id, type, data,
    (extract(epoch FROM created_at) * 1000000)::bigint AS created_at
FROM webhook_events WHERE /*tenant*/organization_id = $1 AND id = $2";

const INSERT_DELIVERY: &str = "\
INSERT INTO webhook_deliveries
    (organization_id, id, endpoint_id, event_id, status, next_attempt_at, redelivery_of, created_at)
VALUES ($1, $2, $3, $4, 'pending', to_timestamp($6::float8 / 1000000), $5,
    to_timestamp($6::float8 / 1000000))";

const GET_DELIVERY: &str = concat!(
    delivery_select!(),
    "WHERE /*tenant*/d.organization_id = $1 AND d.id = $2"
);

/// A delivery another worker holds is skipped, never waited for.
const LOCK_DELIVERY: &str = concat!(
    delivery_select!(),
    "WHERE /*tenant*/d.organization_id = $1 AND d.id = $2 FOR UPDATE OF d SKIP LOCKED"
);

const LIST_DELIVERIES: &str = concat!(
    delivery_select!(),
    "WHERE /*tenant*/d.organization_id = $1 AND d.endpoint_id = $2
    AND ($3::text IS NULL OR d.status = $3)
    AND ($4::bigint IS NULL
        OR (d.created_at, d.id) < (to_timestamp($4::float8 / 1000000), $5::uuid))
ORDER BY d.created_at DESC, d.id DESC LIMIT $6"
);

const CLAIM: &str = "\
UPDATE webhook_deliveries SET attempts = attempts + 1, claim_token = $3,
    claimed_until = to_timestamp($4::float8 / 1000000),
    last_attempt_at = to_timestamp($5::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND id = $2
RETURNING attempts";

const EXHAUST: &str = "\
UPDATE webhook_deliveries SET status = 'failed', next_attempt_at = NULL,
    claim_token = NULL, claimed_until = NULL
WHERE /*tenant*/organization_id = $1 AND id = $2";

const POSTPONE: &str = "\
UPDATE webhook_deliveries SET next_attempt_at = to_timestamp($3::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND id = $2";

/// The fenced result write: a delivery cancelled or claimed again is left as it is.
const WRITE_RESULT: &str = "\
UPDATE webhook_deliveries SET status = $4,
    next_attempt_at = to_timestamp($5::float8 / 1000000),
    last_status_code = $6, last_error = $7,
    succeeded_at = to_timestamp($8::float8 / 1000000),
    claim_token = NULL, claimed_until = NULL
WHERE /*tenant*/organization_id = $1 AND id = $2 AND status = 'pending' AND claim_token = $3";

/// Pending deliveries overdue since `$2` that no worker holds at `$3`.
const OVERDUE: &str = "\
SELECT id FROM webhook_deliveries
WHERE /*tenant*/organization_id = $1 AND status = 'pending'
    AND next_attempt_at < to_timestamp($2::float8 / 1000000)
    AND (claimed_until IS NULL OR claimed_until <= to_timestamp($3::float8 / 1000000))
ORDER BY next_attempt_at, id LIMIT $4";

const PURGE_EVENTS: &str = "\
DELETE FROM webhook_events
WHERE /*tenant*/organization_id = $1 AND id IN (
    SELECT id FROM webhook_events
    WHERE /*tenant*/organization_id = $1 AND created_at < to_timestamp($2::float8 / 1000000)
    LIMIT $3)";

pub async fn count_endpoints(tx: &mut TenantTx) -> Result<i64, DbError> {
    let organization = tx.organization_id().as_uuid();
    Ok(sqlx::query_scalar(&tenant_sql(COUNT_ENDPOINTS))
        .bind(organization)
        .fetch_one(tx.conn())
        .await?)
}

/// What an endpoint row holds that a person chooses.
pub struct EndpointFields<'a> {
    pub url: &'a str,
    pub description: Option<&'a str>,
    pub events: &'a [String],
    pub enabled: bool,
}

pub async fn insert_endpoint(
    tx: &mut TenantTx,
    id: WebhookEndpointId,
    fields: EndpointFields<'_>,
    secret_ciphertext: &[u8],
    by: UserId,
    now: Timestamp,
) -> Result<EndpointRow, DbError> {
    let organization = tx.organization_id().as_uuid();
    Ok(sqlx::query_as(INSERT_ENDPOINT)
        .bind(organization)
        .bind(id.as_uuid())
        .bind(fields.url)
        .bind(fields.description)
        .bind(fields.events)
        .bind(fields.enabled)
        .bind(secret_ciphertext)
        .bind(micros(now))
        .bind(by.as_uuid())
        .fetch_one(tx.conn())
        .await?)
}

pub async fn list_endpoints(tx: &mut TenantTx) -> Result<Vec<EndpointRow>, DbError> {
    let organization = tx.organization_id().as_uuid();
    Ok(sqlx::query_as(&tenant_sql(LIST_ENDPOINTS))
        .bind(organization)
        .fetch_all(tx.conn())
        .await?)
}

pub async fn get_endpoint(
    tx: &mut TenantTx,
    id: WebhookEndpointId,
) -> Result<Option<EndpointRow>, DbError> {
    let organization = tx.organization_id().as_uuid();
    Ok(sqlx::query_as(&tenant_sql(GET_ENDPOINT))
        .bind(organization)
        .bind(id.as_uuid())
        .fetch_optional(tx.conn())
        .await?)
}

pub async fn lock_endpoint(
    tx: &mut TenantTx,
    id: WebhookEndpointId,
) -> Result<Option<EndpointRow>, DbError> {
    let organization = tx.organization_id().as_uuid();
    Ok(sqlx::query_as(&tenant_sql(LOCK_ENDPOINT))
        .bind(organization)
        .bind(id.as_uuid())
        .fetch_optional(tx.conn())
        .await?)
}

/// The enabled endpoints subscribed to `event_type`, locked `FOR SHARE` in ID order.
pub async fn lock_subscribers(
    tx: &mut TenantTx,
    event_type: &str,
) -> Result<Vec<WebhookEndpointId>, DbError> {
    let organization = tx.organization_id().as_uuid();
    let ids: Vec<Uuid> = sqlx::query_scalar(&tenant_sql(LOCK_SUBSCRIBERS))
        .bind(organization)
        .bind(event_type)
        .fetch_all(tx.conn())
        .await?;
    Ok(ids.into_iter().map(WebhookEndpointId::from_uuid).collect())
}

pub async fn update_endpoint(
    tx: &mut TenantTx,
    id: WebhookEndpointId,
    fields: EndpointFields<'_>,
    by: UserId,
    now: Timestamp,
) -> Result<EndpointRow, DbError> {
    let organization = tx.organization_id().as_uuid();
    Ok(sqlx::query_as(&tenant_sql(UPDATE_ENDPOINT))
        .bind(organization)
        .bind(id.as_uuid())
        .bind(fields.url)
        .bind(fields.description)
        .bind(fields.events)
        .bind(fields.enabled)
        .bind(by.as_uuid())
        .bind(micros(now))
        .fetch_one(tx.conn())
        .await?)
}

pub async fn rotate_secret(
    tx: &mut TenantTx,
    id: WebhookEndpointId,
    secret_ciphertext: &[u8],
    by: UserId,
    now: Timestamp,
) -> Result<Option<EndpointRow>, DbError> {
    let organization = tx.organization_id().as_uuid();
    Ok(sqlx::query_as(&tenant_sql(ROTATE_SECRET))
        .bind(organization)
        .bind(id.as_uuid())
        .bind(secret_ciphertext)
        .bind(by.as_uuid())
        .bind(micros(now))
        .fetch_optional(tx.conn())
        .await?)
}

/// Deletes the endpoint and, by foreign key, its deliveries.
pub async fn delete_endpoint(tx: &mut TenantTx, id: WebhookEndpointId) -> Result<bool, DbError> {
    let organization = tx.organization_id().as_uuid();
    let done = sqlx::query(&tenant_sql(DELETE_ENDPOINT))
        .bind(organization)
        .bind(id.as_uuid())
        .execute(tx.conn())
        .await?;
    Ok(done.rows_affected() > 0)
}

pub async fn cancel_pending(tx: &mut TenantTx, id: WebhookEndpointId) -> Result<u64, DbError> {
    let organization = tx.organization_id().as_uuid();
    let done = sqlx::query(&tenant_sql(CANCEL_PENDING))
        .bind(organization)
        .bind(id.as_uuid())
        .execute(tx.conn())
        .await?;
    Ok(done.rows_affected())
}

pub async fn insert_event(
    tx: &mut TenantTx,
    id: WebhookEventId,
    business_unit_id: Option<BusinessUnitId>,
    event_type: &str,
    data: &Value,
    now: Timestamp,
) -> Result<(), DbError> {
    let organization = tx.organization_id().as_uuid();
    sqlx::query(INSERT_EVENT)
        .bind(organization)
        .bind(id.as_uuid())
        .bind(business_unit_id.map(BusinessUnitId::as_uuid))
        .bind(event_type)
        .bind(data)
        .bind(micros(now))
        .execute(tx.conn())
        .await?;
    Ok(())
}

pub async fn get_event(tx: &mut TenantTx, id: Uuid) -> Result<Option<EventRow>, DbError> {
    let organization = tx.organization_id().as_uuid();
    Ok(sqlx::query_as(&tenant_sql(GET_EVENT))
        .bind(organization)
        .bind(id)
        .fetch_optional(tx.conn())
        .await?)
}

/// A pending delivery, due at `now`.
pub async fn insert_delivery(
    tx: &mut TenantTx,
    id: WebhookDeliveryId,
    endpoint: WebhookEndpointId,
    event: Uuid,
    redelivery_of: Option<WebhookDeliveryId>,
    now: Timestamp,
) -> Result<(), DbError> {
    let organization = tx.organization_id().as_uuid();
    sqlx::query(INSERT_DELIVERY)
        .bind(organization)
        .bind(id.as_uuid())
        .bind(endpoint.as_uuid())
        .bind(event)
        .bind(redelivery_of.map(WebhookDeliveryId::as_uuid))
        .bind(micros(now))
        .execute(tx.conn())
        .await?;
    Ok(())
}

pub async fn get_delivery(
    tx: &mut TenantTx,
    id: WebhookDeliveryId,
) -> Result<Option<DeliveryRow>, DbError> {
    let organization = tx.organization_id().as_uuid();
    Ok(sqlx::query_as(&tenant_sql(GET_DELIVERY))
        .bind(organization)
        .bind(id.as_uuid())
        .fetch_optional(tx.conn())
        .await?)
}

pub async fn lock_delivery(
    tx: &mut TenantTx,
    id: WebhookDeliveryId,
) -> Result<Option<DeliveryRow>, DbError> {
    let organization = tx.organization_id().as_uuid();
    Ok(sqlx::query_as(&tenant_sql(LOCK_DELIVERY))
        .bind(organization)
        .bind(id.as_uuid())
        .fetch_optional(tx.conn())
        .await?)
}

/// The endpoint's deliveries, newest first, after the `(created_at, id)` of `before`.
pub async fn list_deliveries(
    tx: &mut TenantTx,
    endpoint: WebhookEndpointId,
    status: Option<&str>,
    before: Option<(Timestamp, Uuid)>,
    limit: i64,
) -> Result<Vec<DeliveryRow>, DbError> {
    let organization = tx.organization_id().as_uuid();
    Ok(sqlx::query_as(&tenant_sql(LIST_DELIVERIES))
        .bind(organization)
        .bind(endpoint.as_uuid())
        .bind(status)
        .bind(before.map(|(at, _)| micros(at)))
        .bind(before.map(|(_, id)| id))
        .bind(limit)
        .fetch_all(tx.conn())
        .await?)
}

/// Counts one attempt and takes its claim; returns the attempt number.
pub async fn claim(
    tx: &mut TenantTx,
    id: WebhookDeliveryId,
    token: Uuid,
    until: Timestamp,
    now: Timestamp,
) -> Result<i32, DbError> {
    let organization = tx.organization_id().as_uuid();
    Ok(sqlx::query_scalar(&tenant_sql(CLAIM))
        .bind(organization)
        .bind(id.as_uuid())
        .bind(token)
        .bind(micros(until))
        .bind(micros(now))
        .fetch_one(tx.conn())
        .await?)
}

/// Ends a delivery that has no attempt left.
pub async fn exhaust(tx: &mut TenantTx, id: WebhookDeliveryId) -> Result<(), DbError> {
    let organization = tx.organization_id().as_uuid();
    sqlx::query(&tenant_sql(EXHAUST))
        .bind(organization)
        .bind(id.as_uuid())
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// Moves the time a waiting delivery is due, and changes nothing else.
pub async fn postpone(
    tx: &mut TenantTx,
    id: WebhookDeliveryId,
    until: Timestamp,
) -> Result<(), DbError> {
    let organization = tx.organization_id().as_uuid();
    sqlx::query(&tenant_sql(POSTPONE))
        .bind(organization)
        .bind(id.as_uuid())
        .bind(micros(until))
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// How an attempt left its delivery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AttemptResult {
    pub status: &'static str,
    pub next_attempt_at: Option<Timestamp>,
    pub last_status_code: Option<i32>,
    pub last_error: Option<&'static str>,
    pub succeeded_at: Option<Timestamp>,
}

/// Whether the claim still held and the result was written.
pub async fn write_result(
    tx: &mut TenantTx,
    id: WebhookDeliveryId,
    token: Uuid,
    result: AttemptResult,
) -> Result<bool, DbError> {
    let organization = tx.organization_id().as_uuid();
    let done = sqlx::query(&tenant_sql(WRITE_RESULT))
        .bind(organization)
        .bind(id.as_uuid())
        .bind(token)
        .bind(result.status)
        .bind(result.next_attempt_at.map(micros))
        .bind(result.last_status_code)
        .bind(result.last_error)
        .bind(result.succeeded_at.map(micros))
        .execute(tx.conn())
        .await?;
    Ok(done.rows_affected() > 0)
}

pub async fn overdue(
    tx: &mut TenantTx,
    due_before: Timestamp,
    now: Timestamp,
    limit: i64,
) -> Result<Vec<WebhookDeliveryId>, DbError> {
    let organization = tx.organization_id().as_uuid();
    let ids: Vec<Uuid> = sqlx::query_scalar(&tenant_sql(OVERDUE))
        .bind(organization)
        .bind(micros(due_before))
        .bind(micros(now))
        .bind(limit)
        .fetch_all(tx.conn())
        .await?;
    Ok(ids.into_iter().map(WebhookDeliveryId::from_uuid).collect())
}

/// Deletes up to `limit` events created before `before`, with their deliveries.
pub async fn purge_events(
    tx: &mut TenantTx,
    before: Timestamp,
    limit: i64,
) -> Result<u64, DbError> {
    let organization = tx.organization_id().as_uuid();
    let done = sqlx::query(&tenant_sql(PURGE_EVENTS))
        .bind(organization)
        .bind(micros(before))
        .bind(limit)
        .execute(tx.conn())
        .await?;
    Ok(done.rows_affected())
}

/// A timestamp read from one of this module's rows.
pub fn timestamp(value: i64) -> Timestamp {
    from_micros(value)
}
