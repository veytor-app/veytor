//! `audit_logs`, the append-only compliance audit trail, appended and read through the caller's
//! own tenant transaction. Every query filters on the transaction's organization (REL-01). There
//! is no update and no delete: the table refuses both.

use serde_json::Value;
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, Row};
use uuid::Uuid;

use crate::db::DbError;
use crate::ids::{AuditLogId, BusinessUnitId, OrganizationId};
use crate::privacy::audit::{AuditCursor, AuditEntry, AuditFilter, NewAuditEntry};
use crate::repo::{from_micros, micros, record_query, tenant_sql};
use crate::tenancy::TenantTx;

const INSERT: &str = "\
INSERT INTO audit_logs (
    id, organization_id, business_unit_id, actor, action, subject, details, trace_id, occurred_at
) VALUES ($2, $1, $3, $4::jsonb, $5, $6::jsonb, $7::jsonb, $8, to_timestamp($9::float8 / 1000000))";

const INSERT_MANY: &str = "\
INSERT INTO audit_logs (
    id, organization_id, business_unit_id, actor, action, subject, details, trace_id, occurred_at
) SELECT e.id, $1, e.unit, e.actor::jsonb, e.action, e.subject::jsonb, e.details::jsonb, e.trace_id,
         to_timestamp(e.occurred_at::float8 / 1000000)
FROM unnest($2::uuid[], $3::uuid[], $4::text[], $5::text[], $6::text[], $7::text[], $8::text[],
            $9::bigint[])
     AS e(id, unit, actor, action, subject, details, trace_id, occurred_at)";

const LIST: &str = "\
SELECT id, business_unit_id, actor::text AS actor, action, subject::text AS subject,
       details::text AS details, trace_id,
       (extract(epoch FROM occurred_at) * 1000000)::bigint AS occurred_at
FROM audit_logs
WHERE /*tenant*/organization_id = $1
  AND ($2::text IS NULL OR subject ->> 'kind' = $2)
  AND ($3::text IS NULL OR subject ->> 'id' = $3)
  AND ($4::text IS NULL OR action = $4)
  AND ($5::bigint IS NULL
       OR (occurred_at, id) < (to_timestamp($5::float8 / 1000000), $6::uuid))
ORDER BY occurred_at DESC, id DESC
LIMIT $7";

/// The queries of this module, for the REL-01 test.
pub const QUERIES: [&str; 3] = [INSERT, INSERT_MANY, LIST];

/// Appends one row to the trail of the transaction's organization. Returns its ID.
pub async fn append(tx: &mut TenantTx, entry: &NewAuditEntry) -> Result<AuditLogId, DbError> {
    let organization_id = tx.organization_id();
    insert(tx.conn(), organization_id, entry).await
}

/// [`append`] for several rows, in one statement.
pub async fn append_all(tx: &mut TenantTx, entries: &[NewAuditEntry]) -> Result<(), DbError> {
    record_query(INSERT_MANY);
    sqlx::query(INSERT_MANY)
        .bind(tx.organization_id().as_uuid())
        .bind(
            entries
                .iter()
                .map(|_| AuditLogId::new().as_uuid())
                .collect::<Vec<_>>(),
        )
        .bind(
            entries
                .iter()
                .map(|e| e.business_unit_id.map(BusinessUnitId::as_uuid))
                .collect::<Vec<_>>(),
        )
        .bind(
            entries
                .iter()
                .map(|e| e.actor.to_json().to_string())
                .collect::<Vec<_>>(),
        )
        .bind(
            entries
                .iter()
                .map(|e| e.event.action().as_str())
                .collect::<Vec<_>>(),
        )
        .bind(
            entries
                .iter()
                .map(|e| e.subject.to_json().to_string())
                .collect::<Vec<_>>(),
        )
        .bind(
            entries
                .iter()
                .map(|e| e.event.details().to_string())
                .collect::<Vec<_>>(),
        )
        .bind(
            entries
                .iter()
                .map(|e| e.trace_id.as_ref().map(|id| id.as_str().to_owned()))
                .collect::<Vec<_>>(),
        )
        .bind(
            entries
                .iter()
                .map(|e| micros(e.occurred_at))
                .collect::<Vec<_>>(),
        )
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// [`append`] for a named system-scope function that already knows the organization.
pub(crate) async fn insert(
    conn: &mut PgConnection,
    organization_id: OrganizationId,
    entry: &NewAuditEntry,
) -> Result<AuditLogId, DbError> {
    let id = AuditLogId::new();
    record_query(INSERT);
    sqlx::query(INSERT)
        .bind(organization_id.as_uuid())
        .bind(id.as_uuid())
        .bind(entry.business_unit_id.map(BusinessUnitId::as_uuid))
        .bind(entry.actor.to_json().to_string())
        .bind(entry.event.action().as_str())
        .bind(entry.subject.to_json().to_string())
        .bind(entry.event.details().to_string())
        .bind(entry.trace_id.as_ref().map(|id| id.as_str().to_owned()))
        .bind(micros(entry.occurred_at))
        .execute(conn)
        .await?;
    Ok(id)
}

fn json(row: &PgRow, column: &'static str) -> Result<Value, DbError> {
    let text: String = row.try_get(column)?;
    serde_json::from_str(&text).map_err(|err| DbError::Query(Box::new(err)))
}

fn read(row: PgRow) -> Result<AuditEntry, DbError> {
    let unit: Option<Uuid> = row.try_get("business_unit_id")?;
    Ok(AuditEntry {
        id: AuditLogId::from_uuid(row.try_get("id")?),
        business_unit_id: unit.map(BusinessUnitId::from_uuid),
        actor: json(&row, "actor")?,
        action: row.try_get("action")?,
        subject: json(&row, "subject")?,
        details: json(&row, "details")?,
        trace_id: row.try_get("trace_id")?,
        occurred_at: from_micros(row.try_get("occurred_at")?),
    })
}

/// Up to `limit` rows of the transaction's organization that match `filter`, newest first,
/// starting after `after`.
pub async fn list(
    tx: &mut TenantTx,
    filter: &AuditFilter,
    after: Option<AuditCursor>,
    limit: u32,
) -> Result<Vec<AuditEntry>, DbError> {
    let organization_id = tx.organization_id();
    let rows = sqlx::query(&tenant_sql(LIST))
        .bind(organization_id.as_uuid())
        .bind(filter.subject_kind.as_deref())
        .bind(filter.subject_id.map(|id| id.to_string()))
        .bind(filter.action.map(|action| action.as_str()))
        .bind(after.map(|cursor| micros(cursor.occurred_at)))
        .bind(after.map(|cursor| cursor.id.as_uuid()))
        .bind(i64::from(limit))
        .fetch_all(tx.conn())
        .await?;
    rows.into_iter().map(read).collect()
}
