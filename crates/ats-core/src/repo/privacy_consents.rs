//! `privacy_consents`, the append-only consent ledger, read and appended through the caller's
//! own tenant transaction.
//!
//! Every query filters on the transaction's organization, the candidate's business unit, and,
//! except the unit-wide summary, the candidate (REL-01, ADR 0004 §6). There is no update and no
//! delete: the table refuses both.

use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use crate::country_packs::{NoticeLocale, Purpose};
use crate::db::DbError;
use crate::ids::{BusinessUnitId, CandidateId, ConsentId};
use crate::privacy::consents::{ConsentAction, ConsentRecord, ConsentSource, NoticeIdentity};
use crate::repo::{from_micros, micros, record_query, tenant_sql};
use crate::tenancy::TenantTx;

macro_rules! columns {
    () => {
        "id, business_unit_id, candidate_id, purpose, action, notice_pack_id, notice_version,
       notice_sha256, locale, source, evidence_message_id,
       (extract(epoch FROM expires_at) * 1000000)::bigint AS expires_at,
       (extract(epoch FROM occurred_at) * 1000000)::bigint AS occurred_at"
    };
}

const LATEST: &str = concat!(
    "SELECT ",
    columns!(),
    "
FROM privacy_consents
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
  AND purpose = $4
ORDER BY occurred_at DESC
LIMIT 1"
);

const LATEST_PER_PURPOSE: &str = concat!(
    "SELECT DISTINCT ON (candidate_id, purpose) ",
    columns!(),
    "
FROM privacy_consents
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = ANY($3)
ORDER BY candidate_id, purpose, occurred_at DESC"
);

const GET: &str = concat!(
    "SELECT ",
    columns!(),
    "
FROM privacy_consents
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3 AND id = $4"
);

const INSERT: &str = "\
INSERT INTO privacy_consents (
    id, organization_id, business_unit_id, candidate_id, purpose, action, notice_pack_id,
    notice_version, notice_sha256, locale, source, evidence_message_id, expires_at, occurred_at
) VALUES ($4, $1, $2, $3, $5, $6, $7, $8, $9, $10, $11, $12,
    to_timestamp($13::float8 / 1000000), to_timestamp($14::float8 / 1000000))";

/// The queries of this module. The REL-01 test runs each through this module's functions and
/// proves they filter on the organization and the unit.
pub const UNIT_QUERIES: [&str; 4] = [LATEST, LATEST_PER_PURPOSE, GET, INSERT];

fn read(row: PgRow) -> Result<ConsentRecord, DbError> {
    let text = |name: &'static str| -> Result<String, DbError> { Ok(row.try_get(name)?) };
    let purpose = text("purpose")?;
    let action = text("action")?;
    let locale = text("locale")?;
    let source = text("source")?;
    let version: i32 = row.try_get("notice_version")?;
    let expires_at: Option<i64> = row.try_get("expires_at")?;
    Ok(ConsentRecord {
        id: ConsentId::from_uuid(row.try_get("id")?),
        business_unit_id: BusinessUnitId::from_uuid(row.try_get("business_unit_id")?),
        candidate_id: CandidateId::from_uuid(row.try_get("candidate_id")?),
        purpose: Purpose::parse(&purpose).ok_or_else(|| unknown("purpose"))?,
        action: ConsentAction::parse(&action).ok_or_else(|| unknown("action"))?,
        notice: NoticeIdentity {
            pack: text("notice_pack_id")?,
            version: u32::try_from(version).map_err(|_| unknown("notice_version"))?,
            locale: NoticeLocale::parse(&locale).ok_or_else(|| unknown("locale"))?,
            sha256: text("notice_sha256")?,
        },
        source: ConsentSource::parse(&source).ok_or_else(|| unknown("source"))?,
        evidence_message_id: row.try_get("evidence_message_id")?,
        expires_at: expires_at.map(from_micros),
        occurred_at: from_micros(row.try_get("occurred_at")?),
    })
}

/// The latest row of one candidate's `purpose`, or `None` when the candidate never decided.
pub async fn latest(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    purpose: Purpose,
) -> Result<Option<ConsentRecord>, DbError> {
    let organization_id = tx.organization_id();
    let row = sqlx::query(&tenant_sql(LATEST))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(purpose.as_str())
        .fetch_optional(tx.conn())
        .await?;
    row.map(read).transpose()
}

/// The latest row of every (candidate, purpose) pair of `candidates` of `unit` that has one.
pub async fn latest_per_purpose(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidates: &[CandidateId],
) -> Result<Vec<ConsentRecord>, DbError> {
    let organization_id = tx.organization_id();
    let ids: Vec<Uuid> = candidates.iter().map(|id| id.as_uuid()).collect();
    let rows = sqlx::query(&tenant_sql(LATEST_PER_PURPOSE))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(&ids)
        .fetch_all(tx.conn())
        .await?;
    rows.into_iter().map(read).collect()
}

/// One row of one candidate of `unit`, or `None` (also for a row of another candidate, unit, or
/// organization).
pub async fn get(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    id: ConsentId,
) -> Result<Option<ConsentRecord>, DbError> {
    let organization_id = tx.organization_id();
    let row = sqlx::query(&tenant_sql(GET))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    row.map(read).transpose()
}

/// Appends `record` to the ledger of the transaction's organization. The caller holds the
/// candidate's row locked (ADR 0004 §1) and chose an `occurred_at` after the pair's latest row.
pub async fn append(tx: &mut TenantTx, record: &ConsentRecord) -> Result<(), DbError> {
    let organization_id = tx.organization_id();
    record_query(INSERT);
    sqlx::query(INSERT)
        .bind(organization_id.as_uuid())
        .bind(record.business_unit_id.as_uuid())
        .bind(record.candidate_id.as_uuid())
        .bind(record.id.as_uuid())
        .bind(record.purpose.as_str())
        .bind(record.action.as_str())
        .bind(&record.notice.pack)
        .bind(i32::try_from(record.notice.version).unwrap_or(i32::MAX))
        .bind(&record.notice.sha256)
        .bind(record.notice.locale.as_str())
        .bind(record.source.as_str())
        .bind(record.evidence_message_id.as_deref())
        .bind(record.expires_at.map(micros))
        .bind(micros(record.occurred_at))
        .execute(tx.conn())
        .await?;
    if record.purpose == Purpose::InterviewRecording && record.action == ConsentAction::Withdrawn {
        super::screening_audio::withdraw(tx, record.business_unit_id, record.candidate_id).await?;
        crate::interviews::privacy::enqueue_purge(tx, record).await?;
    }
    // The talent pool follows both purposes, so the ledger's one writer tells it (ADR 0012
    // sections 1 and 5).
    if matches!(record.purpose, Purpose::AiScoring | Purpose::TalentPool) {
        let (unit, candidate) = (record.business_unit_id, record.candidate_id);
        match record.action {
            ConsentAction::Granted => crate::talent::enqueue_refresh(tx, unit, candidate).await?,
            ConsentAction::Withdrawn | ConsentAction::Expired => {
                crate::talent::enqueue_purge(tx, unit, candidate).await?;
            }
        }
    }
    Ok(())
}

fn unknown(column: &'static str) -> DbError {
    DbError::Query(Box::new(UnknownValue(column)))
}

/// A stored value outside what this build understands: the schema and the code disagree.
#[derive(Debug, thiserror::Error)]
#[error("privacy_consents.{0} holds a value this build does not know")]
struct UnknownValue(&'static str);

/// The candidate's complete ledger, in chronological order, for their data export.
pub(crate) async fn export_ledger(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
) -> Result<Vec<ConsentRecord>, DbError> {
    const LEDGER: &str = concat!(
        "SELECT ",
        columns!(),
        " FROM privacy_consents
          WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
          ORDER BY occurred_at, id",
    );
    let rows = sqlx::query(&tenant_sql(LEDGER))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .fetch_all(tx.conn())
        .await?;
    rows.into_iter().map(read).collect()
}
