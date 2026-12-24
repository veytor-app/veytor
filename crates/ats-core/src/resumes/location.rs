//! Where a candidate says they live in the resume an application is scored from (resume matching
//! spec §§5.1, 5.1a, 6.5). It is AI-derived: it is read only under the candidate's active
//! `ai_scoring` grant that it was stored under, and only from an eligible document. Active is the
//! shared predicate `talvoro_consent_active` (ADR 0012 §5).

use jiff::Timestamp;
use sqlx::postgres::PgRow;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::candidates::identity::{DigestKeys, ProofKind};
use crate::db::DbError;
use crate::ids::{BusinessUnitId, CandidateId, OrganizationId};
use crate::repo::candidates::Candidate;
use crate::repo::{self, tenant_sql};
use crate::tenancy::{SystemTx, TenantScope, TenantTx};

use super::ProfileLocation;

/// The accepted resume documents an application can use, the selected one first, then the newest.
/// A Fast Apply document counts once its submission is confirmed.
const DOCUMENTS: &str = "\
SELECT d.id, d.channel, d.sender_key_digest, s.contact_key_kind, s.contact_key_digest
FROM applications a
JOIN candidate_documents d
  ON d.organization_id = a.organization_id AND d.business_unit_id = a.business_unit_id
  AND d.candidate_id = a.candidate_id
  AND (d.application_id = a.id OR d.id = a.resume_document_id)
LEFT JOIN application_submissions s
  ON s.organization_id = d.organization_id AND s.business_unit_id = d.business_unit_id
  AND s.document_id = d.id
WHERE /*tenant*/a.organization_id = $1 AND a.business_unit_id = $2 AND a.id = $3
  AND a.candidate_id = $4 AND d.kind = 'resume' AND d.review_status = 'accepted'
  AND (d.channel <> 'fast_apply' OR s.confirmed_at IS NOT NULL)
ORDER BY (d.id = a.resume_document_id) IS TRUE DESC, d.created_at DESC, d.id DESC";

/// The scoring parse: the latest `succeeded` parse of the document.
const SCORING_PARSE: &str = "\
SELECT talvoro_consent_active(organization_id, business_unit_id, candidate_id, 'ai_scoring',
         consent_grant_id, to_timestamp($4::float8 / 1000000)) AS consented,
  (parsed_profile_json -> 'location')::text AS location
FROM resume_parses
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND document_id = $3
  AND status = 'succeeded'
ORDER BY created_at DESC, id DESC
LIMIT 1";

/// Whether the document of `row` came under an address the candidate still holds. `row` gives
/// `channel`, `sender_key_digest`, `contact_key_kind` and `contact_key_digest`. A channel that
/// proves its sender by a session stores no address, so it always passes.
pub(super) fn under_current_key(
    keys: &DigestKeys,
    organization: OrganizationId,
    candidate: &Candidate,
    row: &PgRow,
) -> Result<bool, sqlx::Error> {
    under_keys(
        keys,
        organization,
        candidate.email.as_deref(),
        candidate.phone.as_deref(),
        row,
    )
}

/// [`under_current_key`] with the candidate's keys as they are stored.
pub(crate) fn under_keys(
    keys: &DigestKeys,
    organization: OrganizationId,
    email: Option<&str>,
    phone: Option<&str>,
    row: &PgRow,
) -> Result<bool, sqlx::Error> {
    let (kind, stored): (ProofKind, Vec<u8>) = match row.try_get::<&str, _>("channel")? {
        "fast_apply" => {
            let kind = match row.try_get::<&str, _>("contact_key_kind")? {
                "phone" => ProofKind::Phone,
                _ => ProofKind::Email,
            };
            (kind, row.try_get("contact_key_digest")?)
        }
        "inbound_email" => (ProofKind::Email, row.try_get("sender_key_digest")?),
        _ => return Ok(true),
    };
    let key = match kind {
        ProofKind::Phone => phone,
        ProofKind::Email => email,
    };
    Ok(keys.proves_current_key(organization, kind, key, &stored))
}

/// Each resume of the candidate that came on a channel with an address, with the keys held now.
const ADDRESSED: &str = "\
SELECT d.id, d.channel, d.sender_key_digest, s.contact_key_kind, s.contact_key_digest,
  c.email, c.phone
FROM candidate_documents d
JOIN candidates c
  ON c.organization_id = d.organization_id AND c.business_unit_id = d.business_unit_id
  AND c.id = d.candidate_id
LEFT JOIN application_submissions s
  ON s.organization_id = d.organization_id AND s.business_unit_id = d.business_unit_id
  AND s.document_id = d.id
WHERE /*tenant*/d.organization_id = $1 AND d.business_unit_id = $2 AND d.candidate_id = $3
  AND d.channel IN ('fast_apply', 'inbound_email')";

const WRITE_ADDRESSES: &str = "\
UPDATE candidate_documents d SET under_previous_address = f.previous
FROM unnest($4::uuid[], $5::bool[]) AS f(id, previous)
WHERE /*tenant*/d.organization_id = $1 AND d.business_unit_id = $2 AND d.candidate_id = $3
  AND d.id = f.id AND d.under_previous_address IS DISTINCT FROM f.previous";

/// Writes, for each resume of the candidate that came with an address, whether the candidate no
/// longer holds it. SQL cannot check the digest, and the ranking reads this column (ADR 0016
/// A11). The caller holds the candidate's lock.
pub async fn record_addresses(
    tx: &mut TenantTx,
    keys: &DigestKeys,
    unit: BusinessUnitId,
    candidate: CandidateId,
) -> Result<(), DbError> {
    let organization = tx.organization_id();
    let (mut documents, mut previous) = (Vec::new(), Vec::new());
    for row in sqlx::query(&tenant_sql(ADDRESSED))
        .bind(organization.as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .fetch_all(tx.conn())
        .await?
    {
        let email: Option<String> = row.try_get("email")?;
        let phone: Option<String> = row.try_get("phone")?;
        // A Fast Apply document without its submission proves no address.
        let held = !(row.try_get::<&str, _>("channel")? == "fast_apply"
            && row
                .try_get::<Option<&str>, _>("contact_key_kind")?
                .is_none())
            && under_keys(keys, organization, email.as_deref(), phone.as_deref(), &row)?;
        documents.push(row.try_get::<Uuid, _>("id")?);
        previous.push(!held);
    }
    if documents.is_empty() {
        return Ok(());
    }
    sqlx::query(&tenant_sql(WRITE_ADDRESSES))
        .bind(organization.as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(&documents)
        .bind(&previous)
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// The candidates with a resume whose address nothing has checked yet: rows from before the
/// column, and rows whose answer a key change or a rebuild removed.
const UNCHECKED: &str = "\
SELECT DISTINCT organization_id, business_unit_id, candidate_id FROM candidate_documents
WHERE under_previous_address IS NULL AND channel IN ('fast_apply', 'inbound_email')
ORDER BY organization_id, business_unit_id, candidate_id
LIMIT $1";

/// Fills [`record_addresses`] for up to `limit` candidates that miss it, each in its own
/// transaction under the candidate lock, and returns how many it filled.
pub async fn record_unchecked_addresses(
    pool: &PgPool,
    keys: &DigestKeys,
    limit: u16,
) -> Result<usize, DbError> {
    let mut tx = SystemTx::begin_read_committed(pool).await?;
    let candidates: Vec<(Uuid, Uuid, Uuid)> = sqlx::query_as(UNCHECKED)
        .bind(i64::from(limit))
        .fetch_all(tx.conn())
        .await?;
    tx.commit().await?;

    for &(organization, unit, candidate) in &candidates {
        let scope = TenantScope::new(OrganizationId::from_uuid(organization));
        let mut tx = TenantTx::begin(pool, &scope).await?;
        let unit = BusinessUnitId::from_uuid(unit);
        let candidate = CandidateId::from_uuid(candidate);
        if repo::candidates::get_for_update(&mut tx, unit, candidate)
            .await?
            .is_some()
        {
            record_addresses(&mut tx, keys, unit, candidate).await?;
        }
        tx.commit().await?;
    }
    Ok(candidates.len())
}

/// The location in the scoring parse of `application`, or `None`: no eligible resume document, no
/// succeeded parse, or a parse whose grant is not active at `now`. A document that came under an
/// address the candidate no longer holds is not eligible.
pub async fn scoring_location(
    tx: &mut TenantTx,
    keys: &DigestKeys,
    candidate: &Candidate,
    application: Uuid,
    now: Timestamp,
) -> Result<Option<ProfileLocation>, DbError> {
    let organization = tx.organization_id();
    let unit = candidate.business_unit_id;
    let documents = sqlx::query(&tenant_sql(DOCUMENTS))
        .bind(organization.as_uuid())
        .bind(unit.as_uuid())
        .bind(application)
        .bind(candidate.id.as_uuid())
        .fetch_all(tx.conn())
        .await?;
    let mut resume = None;
    for row in documents {
        if under_current_key(keys, organization, candidate, &row)? {
            resume = Some(row.try_get::<Uuid, _>("id")?);
            break;
        }
    }
    let Some(document) = resume else {
        return Ok(None);
    };
    let Some(parse) = sqlx::query(&tenant_sql(SCORING_PARSE))
        .bind(organization.as_uuid())
        .bind(unit.as_uuid())
        .bind(document)
        .bind(now.as_microsecond() as f64)
        .fetch_optional(tx.conn())
        .await?
    else {
        return Ok(None);
    };
    if !parse.try_get::<bool, _>("consented")? {
        return Ok(None);
    }
    let location: Option<String> = parse.try_get("location")?;
    Ok(location.and_then(|location| serde_json::from_str(&location).ok()))
}
