//! `ai_scoring_audit_logs`, `ai_audit_payloads`, and `ai_audit_chain_heads`, read and written
//! through the caller's own tenant transaction, and the candidate row lock of the consent guard.
//!
//! Every query filters on the transaction's organization, and on the business unit and the
//! candidate where it addresses one (REL-01). The chained table has no update and no delete: it
//! refuses both. Timestamps are written and read as whole microseconds with integer arithmetic,
//! so the stored value is exactly the one that was hashed.

use sqlx::Row;
use sqlx::postgres::PgRow;

use crate::country_packs::CountryCode;
use crate::db::DbError;
use crate::ids::{AiAuditEntryId, BusinessUnitId, CandidateId};
use crate::privacy::ai_audit::chain::{ChainHead, ChainRow, PayloadState};
use crate::repo::{record_query, tenant_sql};
use crate::tenancy::TenantTx;

/// The consent guard's lock (ADR 0004 §1): `FOR SHARE`, so two AI commits for one candidate run
/// at once, but never while a consent change or an erasure holds the row `FOR UPDATE`.
const LOCK_CANDIDATE: &str = "\
SELECT anonymized_at IS NOT NULL AS anonymized, country_code
FROM candidates
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
FOR SHARE";

const LOCK_CANDIDATES: &str = "\
SELECT id, anonymized_at IS NOT NULL AS anonymized
FROM candidates
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = ANY($3)
ORDER BY id
FOR SHARE";

const ENSURE_HEAD: &str = "\
INSERT INTO ai_audit_chain_heads (organization_id, chain_seq, row_hash)
VALUES ($1, 0, $2)
ON CONFLICT (organization_id) DO NOTHING";

const LOCK_HEAD: &str = "\
SELECT chain_seq, row_hash FROM ai_audit_chain_heads
WHERE /*tenant*/organization_id = $1
FOR UPDATE";

const HEAD: &str = "\
SELECT chain_seq, row_hash FROM ai_audit_chain_heads
WHERE /*tenant*/organization_id = $1";

const MOVE_HEAD: &str = "\
UPDATE ai_audit_chain_heads SET chain_seq = $2, row_hash = $3
WHERE /*tenant*/organization_id = $1";

const INSERT_ROW: &str = "\
INSERT INTO ai_scoring_audit_logs (
    id, organization_id, business_unit_id, candidate_id, purpose, consent_id, feature,
    llm_purpose, provider, model, prompt_version, weights, input_digest, payload_digest,
    usage_record_id, request_id, occurred_at, chain_version, chain_seq, prev_hash, row_hash
) VALUES ($2, $1, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16,
    timestamptz 'epoch' + $17::bigint * interval '1 microsecond', $18, $19, $20, $21)";

const INSERT_PAYLOAD: &str = "\
INSERT INTO ai_audit_payloads (entry_id, organization_id, business_unit_id, candidate_id, outcome, salt)
VALUES ($4, $1, $2, $3, $5, $6)";

macro_rules! row_columns {
    () => {
        "l.id, l.organization_id, l.business_unit_id, l.candidate_id, l.purpose, l.consent_id,
       l.feature, l.llm_purpose, l.provider, l.model, l.prompt_version, l.weights,
       l.input_digest, l.payload_digest, l.usage_record_id, l.request_id,
       (extract(epoch FROM l.occurred_at) * 1000000)::bigint AS occurred_at_micros,
       l.chain_version, l.chain_seq, l.prev_hash, l.row_hash"
    };
}

/// The erasable names of a `fit.score` or `fit.explain` entry `l`'s criteria, by ID, as stored JSON. Every read
/// that shows weights selects it, for [`crate::privacy::ai_audit::AiAuditEntry`].
macro_rules! criterion_names {
    () => {
        "(SELECT (p.outcome::jsonb -> 'criteria')::text FROM ai_audit_payloads p
        WHERE p.organization_id = l.organization_id AND p.entry_id = l.id
          AND l.feature IN ('fit.score', 'fit.explain')) AS criterion_names"
    };
}
pub(crate) use criterion_names;

/// One batch of the chain in `chain_seq` order, with what verification needs to know about each
/// row's payload.
const CHAIN_BATCH: &str = concat!(
    "SELECT ",
    row_columns!(),
    ",
       p.outcome, p.salt, (c.anonymized_at IS NOT NULL) AS anonymized
FROM ai_scoring_audit_logs l
LEFT JOIN ai_audit_payloads p
       ON p.organization_id = l.organization_id AND p.entry_id = l.id
LEFT JOIN candidates c
       ON c.organization_id = l.organization_id AND c.business_unit_id = l.business_unit_id
      AND c.id = l.candidate_id
WHERE /*tenant*/l.organization_id = $1 AND l.chain_seq > $2 AND l.chain_seq <= $3
ORDER BY l.chain_seq
LIMIT $4"
);

const FIRST_SEQ_AFTER: &str = "\
SELECT min(chain_seq) AS chain_seq FROM ai_scoring_audit_logs
WHERE /*tenant*/organization_id = $1 AND chain_seq > $2";

/// A page of the log, newest first, with whether each entry still has its payload.
const LIST: &str = concat!(
    "SELECT ",
    row_columns!(),
    ",
       EXISTS (SELECT 1 FROM ai_audit_payloads p
               WHERE p.organization_id = l.organization_id AND p.entry_id = l.id) AS has_payload,
       ",
    criterion_names!(),
    "
FROM ai_scoring_audit_logs l
WHERE /*tenant*/l.organization_id = $1
  AND ($2::uuid IS NULL OR l.business_unit_id = $2)
  AND ($3::uuid IS NULL OR l.candidate_id = $3)
  AND ($4::bigint IS NULL OR l.chain_seq < $4)
ORDER BY l.chain_seq DESC
LIMIT $5"
);

/// One candidate's latest entries, newest first (the portal).
const FOR_CANDIDATE: &str = concat!(
    "SELECT ",
    row_columns!(),
    "
FROM ai_scoring_audit_logs l
WHERE /*tenant*/l.organization_id = $1 AND l.business_unit_id = $2 AND l.candidate_id = $3
ORDER BY l.occurred_at DESC, l.id
LIMIT $4"
);

/// The same after one entry's key. The first bound on `occurred_at` is what starts the index
/// scan at that key; the second condition only settles ties.
const FOR_CANDIDATE_AFTER: &str = concat!(
    "SELECT ",
    row_columns!(),
    "
FROM ai_scoring_audit_logs l
WHERE /*tenant*/l.organization_id = $1 AND l.business_unit_id = $2 AND l.candidate_id = $3
  AND l.occurred_at <= timestamptz 'epoch' + $5::bigint * interval '1 microsecond'
  AND (l.occurred_at < timestamptz 'epoch' + $5::bigint * interval '1 microsecond' OR l.id > $6)
ORDER BY l.occurred_at DESC, l.id
LIMIT $4"
);

/// One entry's input digest and its payload's salt, if the payload exists.
const DIGEST_AND_SALT: &str = "\
SELECT l.input_digest, p.salt
FROM ai_scoring_audit_logs l
LEFT JOIN ai_audit_payloads p ON p.organization_id = l.organization_id AND p.entry_id = l.id
WHERE /*tenant*/l.organization_id = $1 AND l.id = $2";

/// The queries of this module. The REL-01 test runs each of them through this module's
/// functions and proves they filter on the organization, and on the unit and the candidate
/// where they address one.
pub const QUERIES: [&str; 13] = [
    LOCK_CANDIDATE,
    ENSURE_HEAD,
    LOCK_HEAD,
    HEAD,
    MOVE_HEAD,
    INSERT_ROW,
    INSERT_PAYLOAD,
    CHAIN_BATCH,
    FIRST_SEQ_AFTER,
    LIST,
    FOR_CANDIDATE,
    FOR_CANDIDATE_AFTER,
    DIGEST_AND_SALT,
];

/// The candidate's state as the guard reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LockedCandidate {
    pub anonymized: bool,
    pub country: Option<CountryCode>,
}

/// Locks the candidate of `unit` `FOR SHARE` until the transaction ends. `None` when there is no
/// such candidate in the unit.
pub async fn lock_candidate(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
) -> Result<Option<LockedCandidate>, DbError> {
    let organization_id = tx.organization_id();
    let row = sqlx::query(&tenant_sql(LOCK_CANDIDATE))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    row.map(|row| {
        let country: Option<String> = row.try_get("country_code")?;
        Ok(LockedCandidate {
            anonymized: row.try_get("anonymized")?,
            country: country.and_then(|code| CountryCode::parse(&code)),
        })
    })
    .transpose()
}

/// [`lock_candidate`] for several candidates, in ascending ID order in one statement. Returns
/// those that exist in the unit and are not anonymized.
pub async fn lock_candidates(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidates: &[CandidateId],
) -> Result<Vec<CandidateId>, DbError> {
    let organization_id = tx.organization_id();
    let ids: Vec<uuid::Uuid> = candidates.iter().map(|id| id.as_uuid()).collect();
    let rows = sqlx::query(&tenant_sql(LOCK_CANDIDATES))
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(&ids)
        .fetch_all(tx.conn())
        .await?;
    let mut present = Vec::with_capacity(rows.len());
    for row in rows {
        if !row.try_get::<bool, _>("anonymized")? {
            present.push(CandidateId::from_uuid(row.try_get("id")?));
        }
    }
    Ok(present)
}

fn hash(row: &PgRow, column: &str) -> Result<[u8; 32], DbError> {
    let bytes: Vec<u8> = row.try_get(column)?;
    bytes
        .try_into()
        .map_err(|_| DbError::Query(format!("{column} is not 32 bytes").into()))
}

fn read_head(row: PgRow) -> Result<ChainHead, DbError> {
    Ok(ChainHead {
        chain_seq: row.try_get("chain_seq")?,
        row_hash: hash(&row, "row_hash")?,
    })
}

/// Creates the organization's head on its first append, then locks it until the transaction
/// ends. Appends of one organization queue here; other organizations never wait.
pub async fn lock_head(tx: &mut TenantTx) -> Result<ChainHead, DbError> {
    let organization_id = tx.organization_id();
    record_query(ENSURE_HEAD);
    sqlx::query(ENSURE_HEAD)
        .bind(organization_id.as_uuid())
        .bind(&ChainHead::EMPTY.row_hash[..])
        .execute(tx.conn())
        .await?;
    let row = sqlx::query(&tenant_sql(LOCK_HEAD))
        .bind(organization_id.as_uuid())
        .fetch_one(tx.conn())
        .await?;
    read_head(row)
}

/// The organization's head, or `None` before its first append.
pub async fn head(tx: &mut TenantTx) -> Result<Option<ChainHead>, DbError> {
    let organization_id = tx.organization_id();
    let row = sqlx::query(&tenant_sql(HEAD))
        .bind(organization_id.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    row.map(read_head).transpose()
}

/// Appends `row` and moves the head to it.
pub async fn append(tx: &mut TenantTx, row: &ChainRow) -> Result<(), DbError> {
    insert_row(tx, row).await?;
    move_head(
        tx,
        ChainHead {
            chain_seq: row.chain_seq,
            row_hash: row.row_hash,
        },
    )
    .await
}

/// Appends `row`. The caller holds the head's lock and moves the head to its last row in the
/// same transaction.
pub(crate) async fn insert_row(tx: &mut TenantTx, row: &ChainRow) -> Result<(), DbError> {
    let organization_id = tx.organization_id();
    record_query(INSERT_ROW);
    sqlx::query(INSERT_ROW)
        .bind(organization_id.as_uuid())
        .bind(row.id)
        .bind(row.business_unit_id)
        .bind(row.candidate_id)
        .bind(&row.purpose)
        .bind(row.consent_id)
        .bind(&row.feature)
        .bind(&row.llm_purpose)
        .bind(&row.provider)
        .bind(&row.model)
        .bind(&row.prompt_version)
        .bind(&row.weights)
        .bind(&row.input_digest[..])
        .bind(&row.payload_digest[..])
        .bind(row.usage_record_id)
        .bind(&row.request_id)
        .bind(row.occurred_at_micros)
        .bind(row.chain_version)
        .bind(row.chain_seq)
        .bind(&row.prev_hash[..])
        .bind(&row.row_hash[..])
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// Moves the organization's head to `head`.
pub(crate) async fn move_head(tx: &mut TenantTx, head: ChainHead) -> Result<(), DbError> {
    let organization_id = tx.organization_id();
    sqlx::query(&tenant_sql(MOVE_HEAD))
        .bind(organization_id.as_uuid())
        .bind(head.chain_seq)
        .bind(&head.row_hash[..])
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// Stores the payload of entry `entry` of the candidate of `unit`.
pub async fn insert_payload(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    entry: AiAuditEntryId,
    outcome: &str,
    salt: &[u8; 32],
) -> Result<(), DbError> {
    let organization_id = tx.organization_id();
    record_query(INSERT_PAYLOAD);
    sqlx::query(INSERT_PAYLOAD)
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(entry.as_uuid())
        .bind(outcome)
        .bind(&salt[..])
        .execute(tx.conn())
        .await?;
    Ok(())
}

pub(crate) fn read_row(row: &PgRow) -> Result<ChainRow, DbError> {
    Ok(ChainRow {
        id: row.try_get("id")?,
        organization_id: row.try_get("organization_id")?,
        business_unit_id: row.try_get("business_unit_id")?,
        candidate_id: row.try_get("candidate_id")?,
        purpose: row.try_get("purpose")?,
        consent_id: row.try_get("consent_id")?,
        feature: row.try_get("feature")?,
        llm_purpose: row.try_get("llm_purpose")?,
        provider: row.try_get("provider")?,
        model: row.try_get("model")?,
        prompt_version: row.try_get("prompt_version")?,
        weights: row.try_get("weights")?,
        input_digest: hash(row, "input_digest")?,
        payload_digest: hash(row, "payload_digest")?,
        usage_record_id: row.try_get("usage_record_id")?,
        request_id: row.try_get("request_id")?,
        occurred_at_micros: row.try_get("occurred_at_micros")?,
        chain_version: row.try_get("chain_version")?,
        chain_seq: row.try_get("chain_seq")?,
        prev_hash: hash(row, "prev_hash")?,
        row_hash: hash(row, "row_hash")?,
    })
}

/// Up to `limit` rows of the organization's chain after `after_seq` and up to `up_to_seq`, in
/// order, each with its payload's state.
pub async fn chain_batch(
    tx: &mut TenantTx,
    after_seq: i64,
    up_to_seq: i64,
    limit: i64,
) -> Result<Vec<(ChainRow, PayloadState)>, DbError> {
    let organization_id = tx.organization_id();
    let rows = sqlx::query(&tenant_sql(CHAIN_BATCH))
        .bind(organization_id.as_uuid())
        .bind(after_seq)
        .bind(up_to_seq)
        .bind(limit)
        .fetch_all(tx.conn())
        .await?;
    rows.iter()
        .map(|row| {
            let outcome: Option<String> = row.try_get("outcome")?;
            let salt: Option<Vec<u8>> = row.try_get("salt")?;
            let anonymized: Option<bool> = row.try_get("anonymized")?;
            let payload = match (outcome, salt) {
                (Some(outcome), Some(salt)) => PayloadState::Present { outcome, salt },
                _ if anonymized == Some(true) => PayloadState::Erased,
                _ => PayloadState::Missing,
            };
            Ok((read_row(row)?, payload))
        })
        .collect()
}

/// The `chain_seq` of the organization's first row after `after_seq`, if there is one.
pub async fn first_seq_after(tx: &mut TenantTx, after_seq: i64) -> Result<Option<i64>, DbError> {
    let organization_id = tx.organization_id();
    let row = sqlx::query(&tenant_sql(FIRST_SEQ_AFTER))
        .bind(organization_id.as_uuid())
        .bind(after_seq)
        .fetch_one(tx.conn())
        .await?;
    Ok(row.try_get("chain_seq")?)
}

/// A row of the log as the read API lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedRow {
    pub row: ChainRow,
    /// `false` once the payload was erased with the candidate.
    pub has_payload: bool,
    /// The erasable names of a score's criteria, by ID, as stored JSON.
    pub criterion_names: Option<String>,
}

/// Up to `limit` rows of the organization, newest first, optionally of one unit and one
/// candidate, before `before_seq`.
pub async fn list(
    tx: &mut TenantTx,
    unit: Option<BusinessUnitId>,
    candidate: Option<CandidateId>,
    before_seq: Option<i64>,
    limit: i64,
) -> Result<Vec<ListedRow>, DbError> {
    let organization_id = tx.organization_id();
    let rows = sqlx::query(&tenant_sql(LIST))
        .bind(organization_id.as_uuid())
        .bind(unit.map(BusinessUnitId::as_uuid))
        .bind(candidate.map(CandidateId::as_uuid))
        .bind(before_seq)
        .bind(limit)
        .fetch_all(tx.conn())
        .await?;
    rows.iter()
        .map(|row| {
            Ok(ListedRow {
                row: read_row(row)?,
                has_payload: row.try_get("has_payload")?,
                criterion_names: row.try_get("criterion_names")?,
            })
        })
        .collect()
}

/// Up to `limit` rows of one candidate of `unit`, newest first, then by ID, after the entry
/// whose time (in microseconds) and ID `after` holds.
pub async fn for_candidate(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    after: Option<(i64, uuid::Uuid)>,
    limit: i64,
) -> Result<Vec<ChainRow>, DbError> {
    let organization_id = tx.organization_id();
    let sql = tenant_sql(if after.is_some() {
        FOR_CANDIDATE_AFTER
    } else {
        FOR_CANDIDATE
    });
    let mut query = sqlx::query(&sql)
        .bind(organization_id.as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(limit);
    if let Some((micros, id)) = after {
        query = query.bind(micros).bind(id);
    }
    let rows = query.fetch_all(tx.conn()).await?;
    rows.iter().map(read_row).collect()
}

/// The input digest of entry `entry` and its payload's salt (`None` once erased), or `None`
/// when the organization has no such entry.
pub async fn digest_and_salt(
    tx: &mut TenantTx,
    entry: AiAuditEntryId,
) -> Result<Option<([u8; 32], Option<Vec<u8>>)>, DbError> {
    let organization_id = tx.organization_id();
    let row = sqlx::query(&tenant_sql(DIGEST_AND_SALT))
        .bind(organization_id.as_uuid())
        .bind(entry.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    row.map(|row| {
        Ok((
            hash(&row, "input_digest")?,
            row.try_get::<Option<Vec<u8>>, _>("salt")?,
        ))
    })
    .transpose()
}

/// The UUID form of an entry ID, for callers that hold a [`ChainRow`].
pub fn entry_id(row: &ChainRow) -> AiAuditEntryId {
    AiAuditEntryId::from_uuid(row.id)
}

/// Deletes erasable outcomes and their salts. The chained rows stay intact.
pub(crate) async fn erase_payloads(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
) -> Result<(), DbError> {
    const PAYLOADS: &str = "DELETE FROM ai_audit_payloads
        WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3";
    sqlx::query(&tenant_sql(PAYLOADS))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .execute(tx.conn())
        .await?;
    Ok(())
}
