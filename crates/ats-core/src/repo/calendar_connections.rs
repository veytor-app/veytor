//! `calendar_connections` and `calendar_oauth_requests` (spec §5.2, ADR 0023 A2). Every query
//! filters on the transaction's organization (REL-01).

use jiff::Timestamp;
use sqlx::Row;
use uuid::Uuid;

use crate::db::DbError;
use crate::ids::{SessionId, UserId};
use crate::repo::{micros, record_query, tenant_sql};
use crate::scheduling::calendar::ProviderKind;
use crate::tenancy::TenantTx;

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

/// The queries of this module, for the REL-01 test.
pub const QUERIES: [&str; 2] = [STANDING, INSERT_REQUEST];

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
