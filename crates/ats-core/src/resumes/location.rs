//! Where a candidate says they live in the resume an application is scored from (resume matching
//! spec §§5.1, 5.1a, 6.5). It is AI-derived: it is read only under the candidate's active
//! `ai_scoring` grant that it was stored under, and only from an eligible document. Active is the
//! shared predicate `talvoro_consent_active` (ADR 0012 §5).

use jiff::Timestamp;
use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use crate::candidates::identity::{DigestKeys, ProofKind};
use crate::db::DbError;
use crate::ids::OrganizationId;
use crate::repo::candidates::Candidate;
use crate::repo::tenant_sql;
use crate::tenancy::TenantTx;

use super::ProfileLocation;
use super::staff::application_documents;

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
    email: Option<&str>,
    phone: Option<&str>,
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
    let documents = application_documents(tx, keys, unit, &[application]).await?;
    let Some(&document) = documents.get(&application) else {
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
