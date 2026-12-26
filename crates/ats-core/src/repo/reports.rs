//! The read queries of the compliance reports (consent and privacy spec §7.9; ADR 0004 §8).
//!
//! Every query filters on the transaction's organization and, when the report is about one
//! business unit, on that unit (REL-01). The period is half-open: `from` is included, `to` is
//! not. Nothing here writes, and nothing here reads personal data: candidates are only IDs.

use std::borrow::Cow;

use futures_util::{Stream, stream};
use jiff::Timestamp;
use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use crate::db::DbError;
use crate::ids::BusinessUnitId;
use crate::privacy::ai_audit::AiAuditEntry;
use crate::repo::ai_audit::{criterion_names, read_row};
use crate::repo::{from_micros, micros, tenant_sql};
use crate::tenancy::TenantTx;

/// The privacy requests created in the period, oldest first. A portal download that has not
/// finished is not one the organization has to act on, so neither report counts it.
const REQUEST_REGISTER: &str = "\
SELECT id, business_unit_id, candidate_id, kind, status, resolution, requested_by,
       ai_audit_entry_id,
       (extract(epoch FROM created_at) * 1000000)::bigint AS created_at,
       (extract(epoch FROM due_at) * 1000000)::bigint AS due_at,
       (extract(epoch FROM completed_at) * 1000000)::bigint AS completed_at
FROM privacy_requests
WHERE /*tenant*/organization_id = $1
  AND ($2::uuid IS NULL OR business_unit_id = $2)
  AND created_at >= to_timestamp($3::float8 / 1000000)
  AND created_at < to_timestamp($4::float8 / 1000000)
  AND (status <> 'open' OR origin IS DISTINCT FROM 'portal_export')
ORDER BY privacy_requests.created_at, id";

/// How the requests created in the period met their deadline, per kind. A request is on time
/// when it was resolved by its `due_at`; one not resolved is overdue once `due_at` is before
/// `$5` (the report's time).
const REQUEST_ADHERENCE: &str = "\
SELECT kind,
       count(*)::bigint AS total,
       (count(*) FILTER (WHERE completed_at IS NOT NULL AND completed_at <= due_at))::bigint
           AS resolved_on_time,
       (count(*) FILTER (WHERE completed_at IS NOT NULL AND completed_at > due_at))::bigint
           AS resolved_late,
       (count(*) FILTER (WHERE completed_at IS NULL
                           AND due_at < to_timestamp($5::float8 / 1000000)))::bigint
           AS unresolved_overdue,
       (count(*) FILTER (WHERE completed_at IS NULL
                           AND due_at >= to_timestamp($5::float8 / 1000000)))::bigint
           AS unresolved_within_deadline
FROM privacy_requests
WHERE /*tenant*/organization_id = $1
  AND ($2::uuid IS NULL OR business_unit_id = $2)
  AND created_at >= to_timestamp($3::float8 / 1000000)
  AND created_at < to_timestamp($4::float8 / 1000000)
  AND (status <> 'open' OR origin IS DISTINCT FROM 'portal_export')
GROUP BY kind
ORDER BY kind";

/// The consent ledger rows of the period, counted per purpose, notice pack and notice version.
const CONSENT_TOTALS: &str = "\
SELECT purpose, notice_pack_id, notice_version,
       (count(*) FILTER (WHERE action = 'granted'))::bigint AS granted,
       (count(*) FILTER (WHERE action = 'withdrawn'))::bigint AS withdrawn,
       (count(*) FILTER (WHERE action = 'expired'))::bigint AS expired
FROM privacy_consents
WHERE /*tenant*/organization_id = $1
  AND ($2::uuid IS NULL OR business_unit_id = $2)
  AND occurred_at >= to_timestamp($3::float8 / 1000000)
  AND occurred_at < to_timestamp($4::float8 / 1000000)
GROUP BY purpose, notice_pack_id, notice_version
ORDER BY purpose, notice_pack_id, notice_version";

/// The erasure rows of the compliance audit trail in the period, oldest first.
const ERASURE_EVENTS: &str = "\
SELECT id, business_unit_id, action, subject ->> 'id' AS candidate_id,
       details ->> 'request_id' AS request_id,
       (details ->> 'objects')::bigint AS objects,
       (extract(epoch FROM occurred_at) * 1000000)::bigint AS occurred_at
FROM audit_logs
WHERE /*tenant*/organization_id = $1
  AND ($2::uuid IS NULL OR business_unit_id = $2)
  AND action IN ('erasure.scheduled', 'erasure.completed', 'retention.anonymized')
  AND occurred_at >= to_timestamp($3::float8 / 1000000)
  AND occurred_at < to_timestamp($4::float8 / 1000000)
ORDER BY audit_logs.occurred_at, id";

const ERASURE_COUNTS: &str = "\
SELECT action, count(*)::bigint AS total
FROM audit_logs
WHERE /*tenant*/organization_id = $1
  AND ($2::uuid IS NULL OR business_unit_id = $2)
  AND action IN ('erasure.scheduled', 'erasure.completed', 'retention.anonymized')
  AND occurred_at >= to_timestamp($3::float8 / 1000000)
  AND occurred_at < to_timestamp($4::float8 / 1000000)
GROUP BY action
ORDER BY action";

/// The AI audit log entries of the period in chain order, with whether each still has its
/// payload.
const AI_LOG: &str = concat!(
    "\
SELECT l.id, l.organization_id, l.business_unit_id, l.candidate_id, l.purpose, l.consent_id,
       l.feature, l.llm_purpose, l.provider, l.model, l.prompt_version, l.weights,
       l.input_digest, l.payload_digest, l.usage_record_id, l.request_id,
       (extract(epoch FROM l.occurred_at) * 1000000)::bigint AS occurred_at_micros,
       l.chain_version, l.chain_seq, l.prev_hash, l.row_hash,
       EXISTS (SELECT 1 FROM ai_audit_payloads p
               WHERE p.organization_id = l.organization_id AND p.entry_id = l.id) AS has_payload,
       ",
    criterion_names!(),
    "
FROM ai_scoring_audit_logs l
WHERE /*tenant*/l.organization_id = $1
  AND ($2::uuid IS NULL OR l.business_unit_id = $2)
  AND l.occurred_at >= to_timestamp($3::float8 / 1000000)
  AND l.occurred_at < to_timestamp($4::float8 / 1000000)
ORDER BY l.chain_seq"
);

/// The features, providers, and models the period's entries used.
const AI_INVENTORY: &str = "\
SELECT l.feature, l.llm_purpose, l.provider, l.model, l.prompt_version,
       count(*)::bigint AS evaluations,
       (extract(epoch FROM min(l.occurred_at)) * 1000000)::bigint AS first_used,
       (extract(epoch FROM max(l.occurred_at)) * 1000000)::bigint AS last_used
FROM ai_scoring_audit_logs l
WHERE /*tenant*/l.organization_id = $1
  AND ($2::uuid IS NULL OR l.business_unit_id = $2)
  AND l.occurred_at >= to_timestamp($3::float8 / 1000000)
  AND l.occurred_at < to_timestamp($4::float8 / 1000000)
GROUP BY l.feature, l.llm_purpose, l.provider, l.model, l.prompt_version
ORDER BY l.feature, l.llm_purpose, l.provider, l.model, l.prompt_version";

/// The period's evaluations, and how many of them have a human review request.
const AI_REVIEW_SHARE: &str = "\
SELECT count(*)::bigint AS evaluations,
       (count(*) FILTER (WHERE EXISTS (
            SELECT 1 FROM privacy_requests r
            WHERE r.organization_id = l.organization_id AND r.ai_audit_entry_id = l.id
              AND r.kind = 'human_review')))::bigint AS with_review_request
FROM ai_scoring_audit_logs l
WHERE /*tenant*/l.organization_id = $1
  AND ($2::uuid IS NULL OR l.business_unit_id = $2)
  AND l.occurred_at >= to_timestamp($3::float8 / 1000000)
  AND l.occurred_at < to_timestamp($4::float8 / 1000000)";

/// The human review requests about the period's evaluations, by status and resolution.
const AI_REVIEW_OUTCOMES: &str = "\
SELECT r.status, r.resolution, count(*)::bigint AS total
FROM privacy_requests r
JOIN ai_scoring_audit_logs l
  ON l.organization_id = r.organization_id AND l.id = r.ai_audit_entry_id
WHERE /*tenant*/r.organization_id = $1
  AND ($2::uuid IS NULL OR l.business_unit_id = $2)
  AND r.kind = 'human_review'
  AND l.occurred_at >= to_timestamp($3::float8 / 1000000)
  AND l.occurred_at < to_timestamp($4::float8 / 1000000)
GROUP BY r.status, r.resolution
ORDER BY r.status, r.resolution NULLS FIRST";

const RETENTION_UNITS: &str = "\
SELECT id, country_code, retention_days, archived_at IS NOT NULL AS archived
FROM business_units
WHERE /*tenant*/organization_id = $1
  AND ($2::uuid IS NULL OR id = $2)
ORDER BY lower(name), id";

/// The queries of this module, for the REL-01 test.
pub const QUERIES: [&str; 10] = [
    REQUEST_REGISTER,
    REQUEST_ADHERENCE,
    CONSENT_TOTALS,
    ERASURE_EVENTS,
    ERASURE_COUNTS,
    AI_LOG,
    AI_INVENTORY,
    AI_REVIEW_SHARE,
    AI_REVIEW_OUTCOMES,
    RETENTION_UNITS,
];

/// The period and the unit a report covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    /// Included.
    pub from: Timestamp,
    /// Not included.
    pub to: Timestamp,
    pub unit: Option<BusinessUnitId>,
}

/// One privacy request of the register. It holds no message and no response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisterRow {
    pub id: Uuid,
    pub business_unit_id: Uuid,
    pub candidate_id: Uuid,
    pub kind: String,
    pub status: String,
    pub resolution: Option<String>,
    pub requested_by: String,
    pub ai_audit_entry_id: Option<Uuid>,
    pub created_at: Timestamp,
    pub due_at: Timestamp,
    pub completed_at: Option<Timestamp>,
}

/// The deadline adherence of one kind of request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdherenceRow {
    pub kind: String,
    pub total: u64,
    pub resolved_on_time: u64,
    pub resolved_late: u64,
    pub unresolved_overdue: u64,
    pub unresolved_within_deadline: u64,
}

/// The consent ledger rows of one purpose, notice pack, and notice version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsentTotalsRow {
    pub purpose: String,
    pub notice_pack_id: String,
    pub notice_version: u32,
    pub granted: u64,
    pub withdrawn: u64,
    pub expired: u64,
}

/// One erasure row of the compliance audit trail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErasureEventRow {
    pub audit_entry_id: Uuid,
    pub business_unit_id: Option<Uuid>,
    pub action: String,
    pub candidate_id: Option<Uuid>,
    pub request_id: Option<Uuid>,
    pub objects: u64,
    pub occurred_at: Timestamp,
}

/// What one feature, provider, and model did in the period.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InventoryRow {
    pub feature: String,
    pub llm_purpose: String,
    pub provider: String,
    pub model: String,
    pub prompt_version: String,
    pub evaluations: u64,
    pub first_used: Timestamp,
    pub last_used: Timestamp,
}

/// The evaluations of the period and those with a human review request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReviewShareRow {
    pub evaluations: u64,
    pub with_review_request: u64,
}

/// The human review requests of one status and resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewOutcomeRow {
    pub status: String,
    pub resolution: Option<String>,
    pub total: u64,
}

/// A tenant report section read through a transaction-local cursor. PostgreSQL sends
/// one batch per fetch, so a failed writer leaves at most one batch to drain.
pub struct ReportRows<T> {
    query: Cow<'static, str>,
    unit: Option<BusinessUnitId>,
    period: Option<(Timestamp, Timestamp)>,
    now: Option<Timestamp>,
    decode: fn(&PgRow) -> Result<T, DbError>,
}

impl<T> ReportRows<T> {
    fn in_window(
        query: &'static str,
        window: Window,
        decode: fn(&PgRow) -> Result<T, DbError>,
    ) -> Self {
        Self {
            query: tenant_sql(query),
            unit: window.unit,
            period: Some((window.from, window.to)),
            now: None,
            decode,
        }
    }

    /// Consume this stream before opening another report section on the same transaction.
    /// If the export fails or is cancelled, rolling back the transaction closes its cursor.
    pub fn fetch<'a>(
        &'a self,
        tx: &'a mut TenantTx,
    ) -> impl Stream<Item = Result<T, DbError>> + Send + 'a
    where
        T: Send + 'a,
    {
        stream::try_unfold(
            (tx, None::<std::vec::IntoIter<PgRow>>),
            move |(tx, mut batch)| async move {
                match &mut batch {
                    Some(rows) => {
                        if let Some(row) = rows.next() {
                            return Ok(Some(((self.decode)(&row)?, (tx, batch))));
                        }
                    }
                    None => self.open(tx).await?,
                }
                // Each section reuses the cursor name with a different row shape.
                let mut rows = sqlx::query("FETCH FORWARD 256 FROM compliance_export_section")
                    .persistent(false)
                    .fetch_all(tx.conn())
                    .await?
                    .into_iter();
                match rows.next() {
                    Some(row) => Ok(Some(((self.decode)(&row)?, (tx, Some(rows))))),
                    None => {
                        sqlx::query("CLOSE compliance_export_section")
                            .execute(tx.conn())
                            .await?;
                        Ok(None)
                    }
                }
            },
        )
    }

    async fn open(&self, tx: &mut TenantTx) -> Result<(), DbError> {
        let sql = format!(
            "DECLARE compliance_export_section NO SCROLL CURSOR FOR {}",
            self.query
        );
        let mut query = sqlx::query(&sql)
            .bind(tx.organization_id().as_uuid())
            .bind(self.unit.map(BusinessUnitId::as_uuid));
        if let Some((from, to)) = self.period {
            query = query.bind(micros(from)).bind(micros(to));
        }
        if let Some(now) = self.now {
            query = query.bind(micros(now));
        }
        query.execute(tx.conn()).await?;
        Ok(())
    }
}

fn count(row: &PgRow, column: &'static str) -> Result<u64, DbError> {
    let value: i64 = row.try_get(column)?;
    u64::try_from(value).map_err(|_| DbError::Query("a count is negative".into()))
}

fn timestamp(row: &PgRow, column: &'static str) -> Result<Timestamp, DbError> {
    Ok(from_micros(row.try_get(column)?))
}

/// The privacy requests created in `window`, oldest first.
pub fn request_register(window: Window) -> ReportRows<RegisterRow> {
    ReportRows::in_window(REQUEST_REGISTER, window, |row| {
        Ok(RegisterRow {
            id: row.try_get("id")?,
            business_unit_id: row.try_get("business_unit_id")?,
            candidate_id: row.try_get("candidate_id")?,
            kind: row.try_get("kind")?,
            status: row.try_get("status")?,
            resolution: row.try_get("resolution")?,
            requested_by: row.try_get("requested_by")?,
            ai_audit_entry_id: row.try_get("ai_audit_entry_id")?,
            created_at: timestamp(row, "created_at")?,
            due_at: timestamp(row, "due_at")?,
            completed_at: row
                .try_get::<Option<i64>, _>("completed_at")?
                .map(from_micros),
        })
    })
}

/// How the requests created in `window` met their deadline, per kind, as of `now`.
pub fn request_adherence(window: Window, now: Timestamp) -> ReportRows<AdherenceRow> {
    let mut report = ReportRows::in_window(REQUEST_ADHERENCE, window, |row| {
        Ok(AdherenceRow {
            kind: row.try_get("kind")?,
            total: count(row, "total")?,
            resolved_on_time: count(row, "resolved_on_time")?,
            resolved_late: count(row, "resolved_late")?,
            unresolved_overdue: count(row, "unresolved_overdue")?,
            unresolved_within_deadline: count(row, "unresolved_within_deadline")?,
        })
    });
    report.now = Some(now);
    report
}

/// The consent ledger rows of `window`, counted per purpose, notice pack, and notice version.
pub fn consent_totals(window: Window) -> ReportRows<ConsentTotalsRow> {
    ReportRows::in_window(CONSENT_TOTALS, window, |row| {
        let version: i32 = row.try_get("notice_version")?;
        Ok(ConsentTotalsRow {
            purpose: row.try_get("purpose")?,
            notice_pack_id: row.try_get("notice_pack_id")?,
            notice_version: u32::try_from(version)
                .map_err(|_| DbError::Query("a notice version is negative".into()))?,
            granted: count(row, "granted")?,
            withdrawn: count(row, "withdrawn")?,
            expired: count(row, "expired")?,
        })
    })
}

/// The erasure rows of the compliance audit trail in `window`, oldest first.
pub fn erasure_events(window: Window) -> ReportRows<ErasureEventRow> {
    ReportRows::in_window(ERASURE_EVENTS, window, |row| {
        let id_text = |column: &'static str| -> Result<Option<Uuid>, DbError> {
            Ok(row
                .try_get::<Option<String>, _>(column)?
                .and_then(|text| Uuid::try_parse(&text).ok()))
        };
        Ok(ErasureEventRow {
            audit_entry_id: row.try_get("id")?,
            business_unit_id: row.try_get("business_unit_id")?,
            action: row.try_get("action")?,
            candidate_id: id_text("candidate_id")?,
            request_id: id_text("request_id")?,
            objects: row
                .try_get::<Option<i64>, _>("objects")?
                .and_then(|objects| u64::try_from(objects).ok())
                .unwrap_or_default(),
            occurred_at: timestamp(row, "occurred_at")?,
        })
    })
}

/// How many erasure rows of each action `window` holds.
pub fn erasure_counts(window: Window) -> ReportRows<(String, u64)> {
    ReportRows::in_window(ERASURE_COUNTS, window, |row| {
        Ok((row.try_get("action")?, count(row, "total")?))
    })
}

/// The AI audit log entries of `window` in chain order.
pub fn ai_log(window: Window) -> ReportRows<AiAuditEntry> {
    ReportRows::in_window(AI_LOG, window, |row| {
        Ok(AiAuditEntry::from_row(
            read_row(row)?,
            row.try_get("has_payload")?,
            row.try_get::<Option<String>, _>("criterion_names")?
                .as_deref(),
        ))
    })
}

/// The features, providers, and models the entries of `window` used.
pub fn ai_inventory(window: Window) -> ReportRows<InventoryRow> {
    ReportRows::in_window(AI_INVENTORY, window, |row| {
        Ok(InventoryRow {
            feature: row.try_get("feature")?,
            llm_purpose: row.try_get("llm_purpose")?,
            provider: row.try_get("provider")?,
            model: row.try_get("model")?,
            prompt_version: row.try_get("prompt_version")?,
            evaluations: count(row, "evaluations")?,
            first_used: timestamp(row, "first_used")?,
            last_used: timestamp(row, "last_used")?,
        })
    })
}

/// The evaluations of `window` and how many have a human review request.
pub async fn ai_review_share(tx: &mut TenantTx, window: Window) -> Result<ReviewShareRow, DbError> {
    let row = sqlx::query(&tenant_sql(AI_REVIEW_SHARE))
        .bind(tx.organization_id().as_uuid())
        .bind(window.unit.map(BusinessUnitId::as_uuid))
        .bind(micros(window.from))
        .bind(micros(window.to))
        .fetch_one(tx.conn())
        .await?;
    Ok(ReviewShareRow {
        evaluations: count(&row, "evaluations")?,
        with_review_request: count(&row, "with_review_request")?,
    })
}

/// The human review requests about the evaluations of `window`, by status and resolution.
pub fn ai_review_outcomes(window: Window) -> ReportRows<ReviewOutcomeRow> {
    ReportRows::in_window(AI_REVIEW_OUTCOMES, window, |row| {
        Ok(ReviewOutcomeRow {
            status: row.try_get("status")?,
            resolution: row.try_get("resolution")?,
            total: count(row, "total")?,
        })
    })
}

/// A business unit's stored retention configuration.
pub struct RetentionUnitRow {
    pub id: BusinessUnitId,
    pub country_code: String,
    pub own_days: Option<u32>,
    pub archived: bool,
}

/// The stored retention configuration of each matching unit, including archived units.
pub fn retention_units(unit: Option<BusinessUnitId>) -> ReportRows<RetentionUnitRow> {
    ReportRows {
        query: tenant_sql(RETENTION_UNITS),
        unit,
        period: None,
        now: None,
        decode: |row| {
            Ok(RetentionUnitRow {
                id: BusinessUnitId::from_uuid(row.try_get("id")?),
                country_code: row.try_get("country_code")?,
                own_days: row
                    .try_get::<Option<i32>, _>("retention_days")?
                    .map(u32::try_from)
                    .transpose()
                    .map_err(|_| DbError::Query("a retention setting is negative".into()))?,
                archived: row.try_get("archived")?,
            })
        },
    }
}
