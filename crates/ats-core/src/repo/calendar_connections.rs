//! `calendar_connections` and `calendar_oauth_requests` (spec §5.2, ADR 0023 A2). Every query
//! filters on the transaction's organization (REL-01).

use jiff::Timestamp;
use sqlx::Row;
use uuid::Uuid;

use crate::db::DbError;
use crate::ids::{CalendarConnectionId, SessionId, UserId};
use crate::repo::{from_micros, micros, record_query, tenant_sql};
use crate::scheduling::calendar::{ProviderKind, ReconnectReason};
use crate::tenancy::{SystemTx, TenantTx};

const STANDING: &str = "\
SELECT status = 'needs_reconnect' AS needs_reconnect, revision
FROM calendar_connections
WHERE /*tenant*/organization_id = $1 AND user_id = $2";

const INSERT_REQUEST: &str = "\
INSERT INTO calendar_oauth_requests (
    id, organization_id, user_id, session_id, provider, lookup_key, code_verifier,
    connection_revision, created_at, expires_at
) VALUES ($2, $1, $3, $4, $5, $6, $7, $8,
          to_timestamp($9::float8 / 1000000), to_timestamp($10::float8 / 1000000))";

const LOCK_REQUEST: &str = "\
SELECT id, session_id, provider, code_verifier, connection_revision,
       used_at IS NOT NULL AS used,
       (extract(epoch FROM expires_at) * 1000000)::bigint AS expires_at
FROM calendar_oauth_requests
WHERE /*tenant*/organization_id = $1 AND lookup_key = $2 AND user_id = $3
FOR UPDATE";

const USE_REQUEST: &str = "\
UPDATE calendar_oauth_requests SET used_at = to_timestamp($3::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND id = $2";

const REQUEST_STANDS: &str = "\
SELECT EXISTS (SELECT 1 FROM calendar_oauth_requests
               WHERE /*tenant*/organization_id = $1 AND id = $2)";

const DELETE_REQUESTS: &str = "\
DELETE FROM calendar_oauth_requests
WHERE /*tenant*/organization_id = $1 AND user_id = $2";

/// By ascending ID, the order of every writer of several events (ADR 0023 A4).
const LOCK_EVENTS: &str = "\
SELECT id FROM scheduled_events
WHERE /*tenant*/organization_id = $1 AND connection_id = $2
ORDER BY id FOR UPDATE";

/// Every event that a grant writes: those of the connection it replaces and those that wait for
/// its account, as one set by ascending ID (ADR 0023 A4).
const LOCK_GRANT_EVENTS: &str = "\
SELECT id FROM scheduled_events
WHERE /*tenant*/organization_id = $1
  AND (connection_id = $2
       OR (interviewer_user_id = $3 AND provider = $4 AND provider_account_id = $5
           AND calendar_sync = 'failed' AND calendar_sync_reason = 'no_credential'))
ORDER BY id FOR UPDATE";

macro_rules! select_connection {
    ($rest:literal) => {
        concat!(
            "SELECT id, provider, provider_account_id, account_email, refresh_token, status,
       status_reason, revision, token_version,
       (extract(epoch FROM created_at) * 1000000)::bigint AS created_at
FROM calendar_connections
WHERE /*tenant*/organization_id = $1 AND user_id = $2",
            $rest
        )
    };
}

const GET: &str = select_connection!("");
const LOCK: &str = select_connection!(" FOR UPDATE");

const HELD_BY_ANOTHER: &str = "\
SELECT EXISTS (SELECT 1 FROM calendar_connections
               WHERE /*tenant*/organization_id = $1 AND user_id <> $2 AND provider = $3
                 AND provider_account_id = $4 AND status = 'active')";

const INSERT: &str = "\
INSERT INTO calendar_connections (
    id, organization_id, user_id, provider, provider_account_id, account_email, refresh_token,
    granted_scopes, status, revision, token_version, created_at, updated_at
) VALUES ($2, $1, $3, $4, $5, $6, $7, $8, 'active', 1, 1,
          to_timestamp($9::float8 / 1000000), to_timestamp($9::float8 / 1000000))";

const RECONNECT: &str = "\
UPDATE calendar_connections
SET account_email = $3, refresh_token = $4, granted_scopes = $5, status = 'active',
    status_reason = NULL, revision = revision + 1, token_version = token_version + 1,
    updated_at = to_timestamp($6::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND id = $2";

const DELETE: &str = "\
DELETE FROM calendar_connections
WHERE /*tenant*/organization_id = $1 AND id = $2";

const NEEDS_RECONNECT: &str = "\
UPDATE calendar_connections
SET status = 'needs_reconnect', status_reason = $5, revision = revision + 1,
    updated_at = to_timestamp($6::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND id = $2 AND revision = $3 AND token_version = $4
  AND status = 'active'";

const ROTATE_TOKEN: &str = "\
UPDATE calendar_connections
SET refresh_token = $5, token_version = token_version + 1,
    updated_at = to_timestamp($6::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND id = $2 AND revision = $3 AND token_version = $4";

/// The queries of this module, for the REL-01 test.
pub const QUERIES: [&str; 15] = [
    STANDING,
    INSERT_REQUEST,
    LOCK_REQUEST,
    USE_REQUEST,
    REQUEST_STANDS,
    DELETE_REQUESTS,
    GET,
    LOCK,
    HELD_BY_ANOTHER,
    RECONNECT,
    DELETE,
    NEEDS_RECONNECT,
    ROTATE_TOKEN,
    LOCK_EVENTS,
    LOCK_GRANT_EVENTS,
];

/// What the connect flow needs to know about a user's connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Standing {
    pub needs_reconnect: bool,
    pub revision: i64,
}

/// One authorization request to store.
pub struct NewRequest {
    pub id: Uuid,
    pub user_id: UserId,
    pub session_id: SessionId,
    pub provider: ProviderKind,
    pub lookup_key: [u8; 32],
    /// Encrypted.
    pub code_verifier: Vec<u8>,
    pub connection_revision: Option<i64>,
    pub created_at: Timestamp,
    pub expires_at: Timestamp,
}

pub async fn standing(tx: &mut TenantTx, user_id: UserId) -> Result<Option<Standing>, DbError> {
    let organization_id = tx.organization_id();
    let row = sqlx::query(&tenant_sql(STANDING))
        .bind(organization_id.as_uuid())
        .bind(user_id.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    row.map(|row| {
        Ok(Standing {
            needs_reconnect: row.try_get("needs_reconnect")?,
            revision: row.try_get("revision")?,
        })
    })
    .transpose()
    .map_err(|error: sqlx::Error| error.into())
}

pub async fn insert_request(tx: &mut TenantTx, request: &NewRequest) -> Result<(), DbError> {
    let organization_id = tx.organization_id();
    record_query(INSERT_REQUEST);
    sqlx::query(INSERT_REQUEST)
        .bind(organization_id.as_uuid())
        .bind(request.id)
        .bind(request.user_id.as_uuid())
        .bind(request.session_id.as_uuid())
        .bind(request.provider.as_str())
        .bind(request.lookup_key.as_slice())
        .bind(&request.code_verifier)
        .bind(request.connection_revision)
        .bind(micros(request.created_at))
        .bind(micros(request.expires_at))
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// One stored authorization request.
pub struct StoredRequest {
    pub id: Uuid,
    pub session_id: SessionId,
    pub provider: ProviderKind,
    /// Encrypted.
    pub code_verifier: Vec<u8>,
    pub connection_revision: Option<i64>,
    pub used: bool,
    pub expires_at: Timestamp,
}

/// One user's stored connection.
pub struct StoredConnection {
    pub id: CalendarConnectionId,
    pub provider: ProviderKind,
    pub provider_account_id: String,
    pub account_email: Option<String>,
    /// Encrypted.
    pub refresh_token: Vec<u8>,
    pub needs_reconnect: Option<ReconnectReason>,
    pub revision: i64,
    pub token_version: i64,
    pub created_at: Timestamp,
}

/// What a connect or a reconnect writes.
pub struct GrantRow<'a> {
    pub account_email: Option<&'a str>,
    /// Encrypted.
    pub refresh_token: &'a [u8],
    pub granted_scopes: &'a [String],
}

fn provider_of(value: &str) -> Result<ProviderKind, DbError> {
    ProviderKind::parse(value).ok_or_else(|| decode_error("an unknown calendar provider"))
}

fn decode_error(message: &'static str) -> DbError {
    sqlx::Error::Decode(message.into()).into()
}

/// The request of this cookie, if the user started it, locked until the transaction ends.
pub async fn lock_request(
    tx: &mut TenantTx,
    lookup_key: &[u8; 32],
    user_id: UserId,
) -> Result<Option<StoredRequest>, DbError> {
    let organization_id = tx.organization_id();
    let row = sqlx::query(&tenant_sql(LOCK_REQUEST))
        .bind(organization_id.as_uuid())
        .bind(lookup_key.as_slice())
        .bind(user_id.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    Ok(Some(StoredRequest {
        id: row.try_get("id")?,
        session_id: SessionId::from_uuid(row.try_get("session_id")?),
        provider: provider_of(row.try_get("provider")?)?,
        code_verifier: row.try_get("code_verifier")?,
        connection_revision: row.try_get("connection_revision")?,
        used: row.try_get("used")?,
        expires_at: from_micros(row.try_get("expires_at")?),
    }))
}

pub async fn use_request(tx: &mut TenantTx, id: Uuid, now: Timestamp) -> Result<(), DbError> {
    let organization_id = tx.organization_id();
    sqlx::query(&tenant_sql(USE_REQUEST))
        .bind(organization_id.as_uuid())
        .bind(id)
        .bind(micros(now))
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// Whether no disconnect and no sign-out has removed the request.
pub async fn request_stands(tx: &mut TenantTx, id: Uuid) -> Result<bool, DbError> {
    let organization_id = tx.organization_id();
    Ok(sqlx::query_scalar(&tenant_sql(REQUEST_STANDS))
        .bind(organization_id.as_uuid())
        .bind(id)
        .fetch_one(tx.conn())
        .await?)
}

pub async fn delete_requests(tx: &mut TenantTx, user_id: UserId) -> Result<(), DbError> {
    let organization_id = tx.organization_id();
    sqlx::query(&tenant_sql(DELETE_REQUESTS))
        .bind(organization_id.as_uuid())
        .bind(user_id.as_uuid())
        .execute(tx.conn())
        .await?;
    Ok(())
}

pub async fn get(tx: &mut TenantTx, user_id: UserId) -> Result<Option<StoredConnection>, DbError> {
    fetch(tx, GET, user_id).await
}

/// [`get`] with the row locked. The caller holds the user's interviewer lock.
pub async fn lock(tx: &mut TenantTx, user_id: UserId) -> Result<Option<StoredConnection>, DbError> {
    fetch(tx, LOCK, user_id).await
}

async fn fetch(
    tx: &mut TenantTx,
    query: &'static str,
    user_id: UserId,
) -> Result<Option<StoredConnection>, DbError> {
    let organization_id = tx.organization_id();
    let row = sqlx::query(&tenant_sql(query))
        .bind(organization_id.as_uuid())
        .bind(user_id.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let needs_reconnect = match row.try_get::<Option<&str>, _>("status_reason")? {
        None => None,
        Some("token_revoked") => Some(ReconnectReason::TokenRevoked),
        Some("scope_missing") => Some(ReconnectReason::ScopeMissing),
        Some(_) => return Err(decode_error("an unknown reconnect reason")),
    };
    Ok(Some(StoredConnection {
        id: CalendarConnectionId::from_uuid(row.try_get("id")?),
        provider: provider_of(row.try_get("provider")?)?,
        provider_account_id: row.try_get("provider_account_id")?,
        account_email: row.try_get("account_email")?,
        refresh_token: row.try_get("refresh_token")?,
        needs_reconnect,
        revision: row.try_get("revision")?,
        token_version: row.try_get("token_version")?,
        created_at: from_micros(row.try_get("created_at")?),
    }))
}

/// Whether another user of the organization has this account `active`.
pub async fn held_by_another(
    tx: &mut TenantTx,
    user_id: UserId,
    provider: ProviderKind,
    provider_account_id: &str,
) -> Result<bool, DbError> {
    let organization_id = tx.organization_id();
    Ok(sqlx::query_scalar(&tenant_sql(HELD_BY_ANOTHER))
        .bind(organization_id.as_uuid())
        .bind(user_id.as_uuid())
        .bind(provider.as_str())
        .bind(provider_account_id)
        .fetch_one(tx.conn())
        .await?)
}

/// Inserts a new connection. `false` when another user took the account meanwhile, after which
/// the transaction can only be rolled back.
pub async fn insert(
    tx: &mut TenantTx,
    id: CalendarConnectionId,
    user_id: UserId,
    provider: ProviderKind,
    provider_account_id: &str,
    grant: &GrantRow<'_>,
    now: Timestamp,
) -> Result<bool, DbError> {
    let organization_id = tx.organization_id();
    record_query(INSERT);
    let inserted = sqlx::query(INSERT)
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .bind(user_id.as_uuid())
        .bind(provider.as_str())
        .bind(provider_account_id)
        .bind(grant.account_email)
        .bind(grant.refresh_token)
        .bind(grant.granted_scopes)
        .bind(micros(now))
        .execute(tx.conn())
        .await;
    unless_account_taken(inserted)
}

/// Writes a new grant of the same account over a connection. `false` as for [`insert`].
pub async fn reconnect(
    tx: &mut TenantTx,
    id: CalendarConnectionId,
    grant: &GrantRow<'_>,
    now: Timestamp,
) -> Result<bool, DbError> {
    let organization_id = tx.organization_id();
    let updated = sqlx::query(&tenant_sql(RECONNECT))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .bind(grant.account_email)
        .bind(grant.refresh_token)
        .bind(grant.granted_scopes)
        .bind(micros(now))
        .execute(tx.conn())
        .await;
    unless_account_taken(updated)
}

fn unless_account_taken(
    result: Result<sqlx::postgres::PgQueryResult, sqlx::Error>,
) -> Result<bool, DbError> {
    match result {
        Ok(_) => Ok(true),
        Err(sqlx::Error::Database(error))
            if error.constraint() == Some("calendar_connections_active_account_idx") =>
        {
            Ok(false)
        }
        Err(error) => Err(error.into()),
    }
}

pub async fn delete(tx: &mut TenantTx, id: CalendarConnectionId) -> Result<(), DbError> {
    let organization_id = tx.organization_id();
    // The delete sets their `connection_id` to null in no fixed order.
    sqlx::query(&tenant_sql(LOCK_EVENTS))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .execute(tx.conn())
        .await?;
    sqlx::query(&tenant_sql(DELETE))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// Locks the events that storing a grant of an account writes. Call it before the first write:
/// `replaced` is the connection that the grant removes. The caller holds the user's exclusive
/// interviewer lock, so no other event starts to wait for the account meanwhile.
pub async fn lock_grant_events(
    tx: &mut TenantTx,
    replaced: Option<CalendarConnectionId>,
    user_id: UserId,
    provider: ProviderKind,
    provider_account_id: &str,
) -> Result<(), DbError> {
    let organization_id = tx.organization_id();
    sqlx::query(&tenant_sql(LOCK_GRANT_EVENTS))
        .bind(organization_id.as_uuid())
        .bind(replaced.map(CalendarConnectionId::as_uuid))
        .bind(user_id.as_uuid())
        .bind(provider.as_str())
        .bind(provider_account_id)
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// Sets `needs_reconnect`, only while the row still holds the token that was refused.
pub async fn set_needs_reconnect(
    tx: &mut TenantTx,
    id: CalendarConnectionId,
    revision: i64,
    token_version: i64,
    reason: ReconnectReason,
    now: Timestamp,
) -> Result<bool, DbError> {
    let organization_id = tx.organization_id();
    Ok(sqlx::query(&tenant_sql(NEEDS_RECONNECT))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .bind(revision)
        .bind(token_version)
        .bind(reason.as_str())
        .bind(micros(now))
        .execute(tx.conn())
        .await?
        .rows_affected()
        == 1)
}

/// Stores a rotated token, only while the row still holds the token that was used. Says whether it did.
pub async fn rotate_token(
    tx: &mut TenantTx,
    id: CalendarConnectionId,
    revision: i64,
    token_version: i64,
    refresh_token: &[u8],
    now: Timestamp,
) -> Result<bool, DbError> {
    let organization_id = tx.organization_id();
    let done = sqlx::query(&tenant_sql(ROTATE_TOKEN))
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .bind(revision)
        .bind(token_version)
        .bind(refresh_token)
        .bind(micros(now))
        .execute(tx.conn())
        .await?;
    Ok(done.rows_affected() > 0)
}

/// Whether any organization holds a connection to the account. A revocation at Google ends every
/// grant of the account for this deployment's client (ADR 0023 A1).
pub(crate) async fn account_in_use(
    tx: &mut SystemTx,
    provider: ProviderKind,
    provider_account_id: &str,
) -> Result<bool, DbError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM calendar_connections
                        WHERE provider = $1 AND provider_account_id = $2)",
    )
    .bind(provider.as_str())
    .bind(provider_account_id)
    .fetch_one(tx.conn())
    .await?)
}
