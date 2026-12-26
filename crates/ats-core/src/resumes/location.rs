//! Where a candidate says they live in the resume an application is scored from (resume matching
//! spec §§5.1, 5.1a, 6.5). It is AI-derived: it is read only under the candidate's active
//! `ai_scoring` grant that it was stored under, and only from an eligible document. Active is the
//! shared predicate `talvoro_consent_active` (ADR 0012 §5).

use std::collections::HashMap;
use std::time::Duration;

use jiff::Timestamp;
use sqlx::postgres::PgRow;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::candidates::identity::{DigestKeys, ProofKind};
use crate::db::DbError;
use crate::ids::{BusinessUnitId, CandidateId, OrganizationId};
use crate::repo::{self, tenant_sql};
use crate::tenancy::{SystemTx, TenantScope, TenantTx};

use super::ProfileLocation;

/// The scoring parse: the latest `succeeded` parse of the document.
const SCORING_PARSES: &str = "\
SELECT DISTINCT ON (document_id) document_id,
  talvoro_consent_active(organization_id, business_unit_id, candidate_id, 'ai_scoring',
         consent_grant_id, to_timestamp($4::float8 / 1000000)) AS consented,
  (parsed_profile_json -> 'location')::text AS location
FROM resume_parses
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND document_id = ANY($3)
  AND status = 'succeeded'
ORDER BY document_id, created_at DESC, id DESC";

/// Whether the document of `row` came under an address the candidate still holds. `row` gives
/// `channel`, `sender_key_digest`, `contact_key_kind` and `contact_key_digest`. A channel that
/// proves its sender by a session stores no address, so it always passes.
pub(crate) fn under_current_key(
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
            && under_current_key(keys, organization, email.as_deref(), phone.as_deref(), &row)?;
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
  AND (organization_id, business_unit_id, candidate_id) > ($2, $3, $4)
ORDER BY organization_id, business_unit_id, candidate_id
LIMIT $1";

/// The wait after the first failed check of a candidate; it doubles with each failure.
const FIRST_WAIT: Duration = Duration::from_secs(60);
const LONGEST_WAIT: Duration = Duration::from_secs(60 * 60);
/// The most failing candidates a process remembers.
const REMEMBERED: usize = 10_000;

/// An organization, a unit and a candidate, in the order the check reads them.
type Key = (Uuid, Uuid, Uuid);

#[derive(Debug, Clone, Copy)]
struct Failing {
    wait: Duration,
    next_try: Timestamp,
}

/// What [`record_unchecked_addresses`] keeps between its runs, in the memory of the process: the
/// candidates whose check failed and when each is tried again, and where the next run starts. A
/// restart forgets it, at the cost of one more try for each.
#[derive(Debug, Default)]
pub struct AddressBackoff {
    failing: HashMap<Key, Failing>,
    /// The last candidate a run tried before it stopped short of the end.
    after: Option<Key>,
}

impl AddressBackoff {
    fn waits(&self, key: &Key, now: Timestamp) -> bool {
        self.failing
            .get(key)
            .is_some_and(|failing| now < failing.next_try)
    }

    fn failed(&mut self, key: Key, now: Timestamp) {
        let wait = self
            .failing
            .get(&key)
            .map_or(FIRST_WAIT, |failing| (failing.wait * 2).min(LONGEST_WAIT));
        // Past the end of time there is no later try to wait for.
        let next_try = now.checked_add(wait).unwrap_or(Timestamp::MAX);
        self.failing.insert(key, Failing { wait, next_try });
        if self.failing.len() > REMEMBERED {
            // The one that would be tried soonest anyway.
            let soonest = self
                .failing
                .iter()
                .min_by_key(|(_, failing)| failing.next_try)
                .map(|(key, _)| *key);
            if let Some(soonest) = soonest {
                self.failing.remove(&soonest);
            }
        }
    }
}

/// Fills [`record_addresses`] for up to `limit` candidates that miss it, each in its own
/// transaction under the candidate lock, and returns how many it filled. It reads page after page
/// until it has filled `limit`, failed on `limit`, or reached the end. A run that stopped short
/// of the end leaves its place to the next one, so failing candidates cannot hold back the ones
/// after them.
///
/// A candidate whose check failed is skipped until its next try: a minute after the first
/// failure, then twice as long each time, at most an hour. A run with failures logs one error
/// for all of them.
///
/// # Errors
///
/// An unreachable database ends the run at once. A failed candidate is not an error: the next
/// scheduled run comes anyway.
pub async fn record_unchecked_addresses(
    pool: &PgPool,
    keys: &DigestKeys,
    limit: u16,
    backoff: &mut AddressBackoff,
    now: Timestamp,
) -> Result<usize, DbError> {
    let limit = usize::from(limit);
    let (mut filled, mut failed, mut skipped, mut example) = (0, 0, 0, None);
    // No row has a nil ID, so every one comes after this.
    let mut after = backoff
        .after
        .unwrap_or((Uuid::nil(), Uuid::nil(), Uuid::nil()));
    let stopped_at = 'run: loop {
        let mut tx = SystemTx::begin_read_committed(pool).await?;
        let page: Vec<Key> = sqlx::query_as(UNCHECKED)
            .bind(limit as i64)
            .bind(after.0)
            .bind(after.1)
            .bind(after.2)
            .fetch_all(tx.conn())
            .await?;
        tx.commit().await?;
        if page.is_empty() {
            break None;
        }

        for key in page {
            if filled == limit || failed == limit {
                break 'run Some(after);
            }
            after = key;
            if backoff.waits(&key, now) {
                skipped += 1;
                continue;
            }
            let organization = OrganizationId::from_uuid(key.0);
            let unit = BusinessUnitId::from_uuid(key.1);
            let candidate = CandidateId::from_uuid(key.2);
            match record_locked(pool, keys, organization, unit, candidate).await {
                Ok(()) => {
                    filled += 1;
                    backoff.failing.remove(&key);
                }
                Err(error @ DbError::Unavailable(_)) => return Err(error),
                Err(error) => {
                    failed += 1;
                    backoff.failed(key, now);
                    example = Some((organization, candidate, error));
                }
            }
        }
    };
    backoff.after = stopped_at;
    if let Some((organization, candidate, error)) = example {
        tracing::error!(
            failed,
            skipped,
            %organization,
            %candidate,
            %error,
            "checking the resume addresses of some candidates failed"
        );
    }
    Ok(filled)
}

/// [`record_addresses`] in a transaction of its own, under the candidate lock.
async fn record_locked(
    pool: &PgPool,
    keys: &DigestKeys,
    organization: OrganizationId,
    unit: BusinessUnitId,
    candidate: CandidateId,
) -> Result<(), DbError> {
    let mut tx = TenantTx::begin_read_committed(pool, &TenantScope::new(organization)).await?;
    if repo::candidates::get_for_update(&mut tx, unit, candidate)
        .await?
        .is_some()
    {
        record_addresses(&mut tx, keys, unit, candidate).await?;
    }
    tx.commit().await?;
    Ok(())
}

/// The location in the scoring parse of each of `documents` that has one: the resume documents
/// the applications are scored from ([`application_documents`]). A document with no succeeded
/// parse, or a parse whose grant is not active at `now`, has no entry.
///
/// [`application_documents`]: super::staff::application_documents
pub async fn scoring_locations(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    documents: &[Uuid],
    now: Timestamp,
) -> Result<HashMap<Uuid, ProfileLocation>, DbError> {
    if documents.is_empty() {
        return Ok(HashMap::new());
    }
    let rows = sqlx::query(&tenant_sql(SCORING_PARSES))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(documents)
        .bind(now.as_microsecond() as f64)
        .fetch_all(tx.conn())
        .await?;
    let mut locations = HashMap::new();
    for parse in &rows {
        if !parse.try_get::<bool, _>("consented")? {
            continue;
        }
        let stored: Option<String> = parse.try_get("location")?;
        if let Some(location) = stored.and_then(|stored| serde_json::from_str(&stored).ok()) {
            locations.insert(parse.try_get("document_id")?, location);
        }
    }
    Ok(locations)
}
