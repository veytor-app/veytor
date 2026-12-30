//! `spam.detect` (analytics and spam spec §8.1 and §8.4, ADR 0021 A3): the job that
//! fingerprints an application's resume, finds its partners, and writes the cluster they form.
//!
//! It writes the fingerprint, cluster, and member tables and one audit row. It never moves,
//! rejects, or otherwise changes an application, and it sends nothing.
//!
//! One attempt is one guarded transaction: the unit's advisory lock, the unlocked reads, the
//! candidates `FOR SHARE` in ascending order, the clusters `FOR UPDATE` in ascending order, a
//! check that nothing it read has changed, and the writes.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::candidates::identity::DigestKeys;
use crate::db::DbError;
use crate::ids::{
    ApplicationId, BusinessUnitId, OrganizationId, ResumeFingerprintId, SpamClusterId,
};
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject};
use crate::repo::{audit_logs, micros, spam_clusters, tenant_sql};
use crate::tenancy::{TenantScope, TenantTx};

use super::model::ClusterReason;
use super::rules::{self, Applicant, Joiner, OpenCluster, Partners};
use super::synthetic_detector::{
    self, APPLICATION_BURST_WINDOW_MINUTES, DETECTOR_VERSION, NEAR_DUPLICATE_MAX_HAMMING,
    NEAR_DUPLICATE_WINDOW_DAYS,
};

/// Underway queue of the detector.
pub const DETECT_QUEUE: &str = "spam.detect";

/// The reads one run makes before it gives up to a later retry, when what it read keeps
/// changing under it.
const ATTEMPTS: u32 = 5;

/// The application to look at. It holds IDs only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectInput {
    pub organization_id: Uuid,
    pub business_unit_id: Uuid,
    pub application_id: Uuid,
}

/// Enqueues a detection of `application` in the caller's transaction.
pub async fn enqueue(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    application: ApplicationId,
) -> Result<(), DbError> {
    let input = DetectInput {
        organization_id: tx.organization_id().as_uuid(),
        business_unit_id: unit.as_uuid(),
        application_id: application.as_uuid(),
    };
    crate::talent::queue::enqueue(tx.conn(), DETECT_QUEUE, &input, Duration::ZERO).await
}

/// A successful text parse can affect the linked application and any explicit selections.
pub(crate) async fn enqueue_for_document(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    parse: Uuid,
) -> Result<(), DbError> {
    let organization = tx.organization_id().as_uuid();
    let applications: Vec<Uuid> = sqlx::query_scalar(&tenant_sql(
        "SELECT a.id FROM resume_parses p
         JOIN candidate_documents d ON d.organization_id = p.organization_id
             AND d.business_unit_id = p.business_unit_id AND d.candidate_id = p.candidate_id
             AND d.id = p.document_id
         JOIN applications a ON a.organization_id = p.organization_id
             AND a.business_unit_id = p.business_unit_id AND a.candidate_id = p.candidate_id
             AND (a.id = d.application_id OR a.resume_document_id = d.id)
         WHERE /*tenant*/p.organization_id = $1 AND p.business_unit_id = $2 AND p.id = $3
             AND p.status = 'succeeded' AND p.extractor IN ('pdf_text', 'docx_text')
         ORDER BY a.id",
    ))
    .bind(organization)
    .bind(unit.as_uuid())
    .bind(parse)
    .fetch_all(tx.conn())
    .await?;
    for application in applications {
        enqueue(tx, unit, ApplicationId::from_uuid(application)).await?;
    }
    Ok(())
}

#[derive(Debug, thiserror::Error)]
pub enum DetectError {
    #[error("what the detector read kept changing")]
    Unsettled,
    #[error(transparent)]
    Database(#[from] DbError),
}

impl From<sqlx::Error> for DetectError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error.into())
    }
}

/// The two boundaries at which a review can change the detector's unlocked reads.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ReadPoint {
    BeforeMemberships,
    BeforeLocks,
}

pub type Pause<'a> =
    dyn Fn(ReadPoint) -> futures_util::future::BoxFuture<'a, ()> + Send + Sync + 'a;

/// Runs the detection of `input` at `now`. An application that is unknown or erased, or whose
/// group does not qualify, gets at most its fingerprint.
pub async fn run(
    pool: &PgPool,
    keys: &DigestKeys,
    input: DetectInput,
    now: Timestamp,
    lock_timeout: Duration,
) -> Result<(), DetectError> {
    run_with(pool, keys, input, now, lock_timeout, None).await
}

/// [`run`], allowing a test to pause an attempt at either read boundary.
pub async fn run_with(
    pool: &PgPool,
    keys: &DigestKeys,
    input: DetectInput,
    now: Timestamp,
    lock_timeout: Duration,
    pause: Option<&Pause<'_>>,
) -> Result<(), DetectError> {
    let scope = TenantScope::new(OrganizationId::from_uuid(input.organization_id));
    let unit = BusinessUnitId::from_uuid(input.business_unit_id);
    for _ in 0..ATTEMPTS {
        let mut tx = TenantTx::begin_guarded(pool, &scope, lock_timeout).await?;
        lock_unit(&mut tx, unit).await?;
        let Some(found) = read(&mut tx, keys, unit, input.application_id, now, pause).await? else {
            return Ok(());
        };
        if let Some(pause) = pause {
            pause(ReadPoint::BeforeLocks).await;
        }
        if !lock(&mut tx, keys, unit, &found).await? {
            tx.rollback().await?;
            continue;
        }
        write(&mut tx, unit, found, now).await?;
        tx.commit().await?;
        return Ok(());
    }
    Err(DetectError::Unsettled)
}

/// Serializes the cluster writes of one unit, in a namespace of its own.
async fn lock_unit(tx: &mut TenantTx, unit: BusinessUnitId) -> Result<(), DbError> {
    let mut hasher = Sha256::new();
    hasher.update(b"veytor.spam-detect.v1\0");
    hasher.update(tx.organization_id().as_uuid().as_bytes());
    hasher.update(unit.as_uuid().as_bytes());
    let digest = hasher.finalize();
    let mut key = [0; 8];
    key.copy_from_slice(&digest[..8]);
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(i64::from_be_bytes(key))
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// A membership of an application the detector looked at.
#[derive(Debug, Clone, sqlx::FromRow)]
struct Membership {
    application_id: Uuid,
    cluster_id: Uuid,
    status: String,
    confirmed_spam_evidence: bool,
    revision: i32,
    member_count: i32,
    created_at: i64,
}

/// A member of an open cluster of the group.
#[derive(Debug, sqlx::FromRow)]
struct Held {
    cluster_id: Uuid,
    application_id: Uuid,
    candidate_id: Uuid,
    reasons: Vec<String>,
}

/// What one attempt read without locks.
struct Found {
    own: Applicant,
    document: Option<Uuid>,
    /// The resume document and fingerprint to store, when the application has none yet.
    new_fingerprint: Option<(Uuid, u64)>,
    group: Option<Vec<Joiner>>,
    /// The open cluster of each application of the group that is in one.
    open_of: HashMap<Uuid, Uuid>,
    open: Vec<OpenCluster>,
    /// The members of the open clusters.
    held: Vec<Held>,
    /// Every cluster it consulted, with the revision it read.
    revisions: HashMap<Uuid, i32>,
}

impl Found {
    /// The candidates to hold: the group's, and those of the members a merge would move.
    fn candidates(&self) -> BTreeSet<Uuid> {
        let mut candidates = BTreeSet::from([self.own.candidate_id]);
        candidates.extend(
            self.group
                .iter()
                .flatten()
                .map(|joiner| joiner.applicant.candidate_id),
        );
        if let Some((_, absorbed)) = rules::place(&self.open, 0).merge {
            candidates.extend(
                self.held
                    .iter()
                    .filter(|member| absorbed.contains(&member.cluster_id))
                    .map(|member| member.candidate_id),
            );
        }
        candidates
    }
}

const OWN: &str = "\
SELECT a.candidate_id, a.job_id,
    (extract(epoch FROM a.created_at) * 1000000)::bigint AS created_at
FROM applications a
JOIN candidates c ON c.organization_id = a.organization_id
    AND c.business_unit_id = a.business_unit_id AND c.id = a.candidate_id
WHERE /*tenant*/a.organization_id = $1 AND a.business_unit_id = $2 AND a.id = $3
    AND c.anonymized_at IS NULL";

const STORED_FINGERPRINT: &str = "\
SELECT simhash FROM resume_fingerprints
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND application_id = $3
    AND document_id = $4 AND detector_version = $5";

/// The parse text of the document: of a succeeded text extraction only, never of OCR.
const SOURCE_TEXT: &str = "\
SELECT source_text FROM resume_parses
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND candidate_id = $3
    AND document_id = $4 AND status = 'succeeded' AND extractor IN ('pdf_text', 'docx_text')
    AND source_text IS NOT NULL
ORDER BY created_at DESC, id DESC
LIMIT 1";

const NEAR: &str = "\
WITH banded AS (
    SELECT id FROM resume_fingerprints
    WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND band_0 = $3
        AND created_at >= to_timestamp($7::float8 / 1000000)
    UNION SELECT id FROM resume_fingerprints
    WHERE organization_id = $1 AND business_unit_id = $2 AND band_1 = $4
        AND created_at >= to_timestamp($7::float8 / 1000000)
    UNION SELECT id FROM resume_fingerprints
    WHERE organization_id = $1 AND business_unit_id = $2 AND band_2 = $5
        AND created_at >= to_timestamp($7::float8 / 1000000)
    UNION SELECT id FROM resume_fingerprints
    WHERE organization_id = $1 AND business_unit_id = $2 AND band_3 = $6
        AND created_at >= to_timestamp($7::float8 / 1000000)
), nearest AS (
SELECT DISTINCT ON (a.id) a.id AS application_id, a.candidate_id, a.job_id, f.simhash,
    bit_count((f.simhash # $9)::bit(64)) AS distance, f.created_at
FROM banded
JOIN resume_fingerprints f ON f.organization_id = $1 AND f.id = banded.id
JOIN applications a ON a.organization_id = f.organization_id
    AND a.business_unit_id = f.business_unit_id AND a.id = f.application_id
JOIN candidates c ON c.organization_id = a.organization_id
    AND c.business_unit_id = a.business_unit_id AND c.id = a.candidate_id
WHERE a.candidate_id <> $8 AND c.anonymized_at IS NULL
    AND bit_count((f.simhash # $9)::bit(64)) <= $10
ORDER BY a.id, distance, f.created_at, f.id
)
SELECT application_id, candidate_id, job_id, simhash FROM nearest
ORDER BY distance, created_at, application_id";

const BURST: &str = "\
SELECT a.id AS application_id, a.candidate_id, a.job_id
FROM applications a
WHERE /*tenant*/a.organization_id = $1 AND a.business_unit_id = $2 AND a.candidate_id = $3
    AND a.id <> $4
    AND a.created_at BETWEEN to_timestamp($5::float8 / 1000000)
        AND to_timestamp($6::float8 / 1000000)
ORDER BY a.created_at, a.id";

const MEMBERSHIPS: &str = "\
SELECT m.application_id, m.cluster_id, k.status, m.confirmed_spam_evidence, k.revision, k.member_count,
    (extract(epoch FROM k.created_at) * 1000000)::bigint AS created_at
FROM spam_cluster_members m
JOIN spam_clusters k ON k.organization_id = m.organization_id AND k.id = m.cluster_id
WHERE /*tenant*/m.organization_id = $1 AND m.business_unit_id = $2
    AND m.application_id = ANY($3)";

const HELD: &str = "\
SELECT cluster_id, application_id, candidate_id, reasons FROM spam_cluster_members
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND cluster_id = ANY($3)
ORDER BY cluster_id, added_at, application_id";

fn minutes(at: Timestamp, minutes: i64) -> Timestamp {
    at.checked_add(SignedDuration::from_secs(minutes * 60))
        .unwrap_or(Timestamp::MAX)
}

/// ATS-006 §5.1a applies before looking for a parse or reusing a fingerprint.
async fn effective_document(
    tx: &mut TenantTx,
    keys: &DigestKeys,
    unit: BusinessUnitId,
    application: Uuid,
) -> Result<Option<Uuid>, DbError> {
    let documents =
        crate::resumes::staff::application_documents(tx, keys, unit, &[application]).await?;
    Ok(documents.get(&application).copied())
}

/// The unlocked reads. `None` when the application is unknown or its candidate is erased.
async fn read(
    tx: &mut TenantTx,
    keys: &DigestKeys,
    unit: BusinessUnitId,
    application: Uuid,
    now: Timestamp,
    pause: Option<&Pause<'_>>,
) -> Result<Option<Found>, DbError> {
    let organization = tx.organization_id().as_uuid();
    let Some(row) = sqlx::query(&tenant_sql(OWN))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(application)
        .fetch_optional(tx.conn())
        .await?
    else {
        return Ok(None);
    };
    let own = Applicant {
        application_id: application,
        candidate_id: row.try_get("candidate_id")?,
        job_id: row.try_get("job_id")?,
    };
    let created_at = crate::repo::from_micros(row.try_get("created_at")?);
    let document = effective_document(tx, keys, unit, application).await?;

    let mut partners = Partners::default();
    let mut new_fingerprint = None;
    if let Some(document) = document {
        let stored: Option<i64> = sqlx::query_scalar(&tenant_sql(STORED_FINGERPRINT))
            .bind(organization)
            .bind(unit.as_uuid())
            .bind(application)
            .bind(document)
            .bind(DETECTOR_VERSION)
            .fetch_optional(tx.conn())
            .await?;
        partners.fingerprint = stored.map(|simhash| simhash as u64);
        if partners.fingerprint.is_none() {
            let text: Option<String> = sqlx::query_scalar(&tenant_sql(SOURCE_TEXT))
                .bind(organization)
                .bind(unit.as_uuid())
                .bind(own.candidate_id)
                .bind(document)
                .fetch_optional(tx.conn())
                .await?;
            partners.fingerprint = text.as_deref().and_then(synthetic_detector::fingerprint);
            new_fingerprint = partners.fingerprint.map(|print| (document, print));
        }
    }
    if let Some(print) = partners.fingerprint {
        let [a, b, c, d] = synthetic_detector::bands(print);
        let since = now
            .checked_sub(SignedDuration::from_hours(24 * NEAR_DUPLICATE_WINDOW_DAYS))
            .unwrap_or(Timestamp::MIN);
        let rows = sqlx::query(&tenant_sql(NEAR))
            .bind(organization)
            .bind(unit.as_uuid())
            .bind(a)
            .bind(b)
            .bind(c)
            .bind(d)
            .bind(micros(since))
            .bind(own.candidate_id)
            .bind(print as i64)
            .bind(i64::from(NEAR_DUPLICATE_MAX_HAMMING))
            .fetch_all(tx.conn())
            .await?;
        // The query returns only the nearest fingerprint of each application.
        for row in rows {
            let partner = Applicant {
                application_id: row.try_get("application_id")?,
                candidate_id: row.try_get("candidate_id")?,
                job_id: row.try_get("job_id")?,
            };
            let simhash: i64 = row.try_get("simhash")?;
            partners.near.push((partner, simhash as u64));
        }
    }
    partners.network = super::network::partners(tx, unit, own, now).await?;
    partners.burst = sqlx::query_as(&tenant_sql(BURST))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(own.candidate_id)
        .bind(application)
        .bind(micros(minutes(
            created_at,
            -APPLICATION_BURST_WINDOW_MINUTES,
        )))
        .bind(micros(minutes(
            created_at,
            APPLICATION_BURST_WINDOW_MINUTES,
        )))
        .fetch_all(tx.conn())
        .await?;

    let looked_at: Vec<Uuid> = partners
        .near
        .iter()
        .map(|(partner, _)| partner)
        .chain(&partners.network)
        .chain(&partners.burst)
        .map(|partner| partner.application_id)
        .chain([application])
        .collect();
    if let Some(pause) = pause {
        pause(ReadPoint::BeforeMemberships).await;
    }
    let memberships: Vec<Membership> = sqlx::query_as(&tenant_sql(MEMBERSHIPS))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(&looked_at)
        .fetch_all(tx.conn())
        .await?;
    // A review can commit between the partner searches and this read. Use one snapshot
    // for eligibility, evidence and revisions, then check those revisions under the locks.
    let mut excluded = HashSet::new();
    for membership in &memberships {
        if membership.status == "confirmed_spam" && membership.confirmed_spam_evidence {
            partners.confirmed.insert(membership.application_id);
        } else if matches!(membership.status.as_str(), "dismissed" | "confirmed_spam") {
            excluded.insert(membership.application_id);
        }
    }
    let eligible = |partner: &Applicant| {
        !excluded.contains(&partner.application_id)
            || partners.confirmed.contains(&partner.application_id)
    };
    partners.near.retain(|(partner, _)| eligible(partner));
    partners.network.retain(eligible);
    partners.burst.retain(eligible);

    // An application a person already decided about is left as they decided.
    let reviewed = memberships
        .iter()
        .any(|m| m.application_id == application && m.status != "open");
    let group = (!reviewed).then(|| rules::group(own, &partners)).flatten();

    let mut open_of = HashMap::new();
    let mut open = BTreeSet::new();
    let in_group: HashSet<Uuid> = group
        .iter()
        .flatten()
        .map(|joiner| joiner.applicant.application_id)
        .collect();
    for membership in &memberships {
        if membership.status == "open" && in_group.contains(&membership.application_id) {
            open_of.insert(membership.application_id, membership.cluster_id);
            open.insert(OpenCluster {
                created_at: membership.created_at,
                id: membership.cluster_id,
                member_count: usize::try_from(membership.member_count).unwrap_or_default(),
            });
        }
    }
    let open: Vec<OpenCluster> = open.into_iter().collect();
    let held = if open.is_empty() {
        Vec::new()
    } else {
        let ids: Vec<Uuid> = open.iter().map(|cluster| cluster.id).collect();
        sqlx::query_as(&tenant_sql(HELD))
            .bind(organization)
            .bind(unit.as_uuid())
            .bind(&ids)
            .fetch_all(tx.conn())
            .await?
    };
    Ok(Some(Found {
        own,
        document,
        new_fingerprint,
        group,
        open_of,
        open,
        held,
        revisions: memberships
            .into_iter()
            .map(|m| (m.cluster_id, m.revision))
            .collect(),
    }))
}

/// Recheck erasure, the effective resume and cluster revisions under the ordered locks.
async fn lock(
    tx: &mut TenantTx,
    keys: &DigestKeys,
    unit: BusinessUnitId,
    found: &Found,
) -> Result<bool, DbError> {
    let organization = tx.organization_id().as_uuid();
    let candidates: Vec<Uuid> = found.candidates().into_iter().collect();
    let erased: Vec<bool> = sqlx::query_scalar(&tenant_sql(
        "SELECT anonymized_at IS NOT NULL FROM candidates
         WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = ANY($3)
         ORDER BY id FOR SHARE",
    ))
    .bind(organization)
    .bind(unit.as_uuid())
    .bind(&candidates)
    .fetch_all(tx.conn())
    .await?;
    if erased.len() != candidates.len() || erased.contains(&true) {
        return Ok(false);
    }
    // Selection, document review and key changes serialize on the candidate row.
    if effective_document(tx, keys, unit, found.own.application_id).await? != found.document {
        return Ok(false);
    }
    let clusters: Vec<Uuid> = found.revisions.keys().copied().collect();
    let revisions: Vec<(Uuid, i32)> = sqlx::query_as(&tenant_sql(
        "SELECT id, revision FROM spam_clusters
         WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = ANY($3)
         ORDER BY id FOR UPDATE",
    ))
    .bind(organization)
    .bind(unit.as_uuid())
    .bind(&clusters)
    .fetch_all(tx.conn())
    .await?;
    Ok(revisions.len() == clusters.len()
        && revisions
            .iter()
            .all(|(id, revision)| found.revisions.get(id) == Some(revision)))
}

fn words(reasons: &BTreeSet<ClusterReason>) -> Vec<&'static str> {
    reasons.iter().map(|reason| reason.as_str()).collect()
}

async fn write(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    found: Found,
    now: Timestamp,
) -> Result<(), DbError> {
    let organization = tx.organization_id().as_uuid();
    if let Some((document, print)) = found.new_fingerprint {
        store_fingerprint(tx, unit, found.own, document, print, now).await?;
    }
    let Some(group) = found.group else {
        return Ok(());
    };
    let newcomers: Vec<&Joiner> = group
        .iter()
        .filter(|joiner| !found.open_of.contains_key(&joiner.applicant.application_id))
        .collect();
    let placement = rules::place(&found.open, newcomers.len());
    // Clusters to rewrite as changed, and those that gained members or reasons.
    let mut changed = BTreeSet::new();
    let mut grown = BTreeSet::new();
    let mut moved = HashMap::new();

    if let Some((target, absorbed)) = &placement.merge {
        sqlx::query(&tenant_sql(
            "UPDATE spam_cluster_members SET cluster_id = $4
             WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2
                 AND cluster_id = ANY($3)",
        ))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(absorbed)
        .bind(target)
        .execute(tx.conn())
        .await?;
        sqlx::query(&tenant_sql(
            "UPDATE spam_clusters SET status = 'merged', is_open = false, merged_into_id = $4
             WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = ANY($3)",
        ))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(absorbed)
        .bind(target)
        .execute(tx.conn())
        .await?;
        for id in absorbed {
            moved.insert(*id, *target);
            changed.insert(*id);
        }
        changed.insert(*target);
        grown.insert(*target);
    }

    // A member already there may be linked for a reason it did not have.
    let held_by_application: HashMap<_, _> = found
        .held
        .iter()
        .map(|member| (member.application_id, member))
        .collect();
    for joiner in &group {
        let application = joiner.applicant.application_id;
        let Some(held) = held_by_application.get(&application) else {
            continue;
        };
        if joiner
            .reasons
            .iter()
            .all(|reason| held.reasons.iter().any(|word| word == reason.as_str()))
        {
            continue;
        }
        let cluster = *moved.get(&held.cluster_id).unwrap_or(&held.cluster_id);
        let reasons: Vec<&str> = ClusterReason::ALL
            .iter()
            .filter(|reason| {
                joiner.reasons.contains(reason)
                    || held.reasons.iter().any(|word| word == reason.as_str())
            })
            .map(|reason| reason.as_str())
            .collect();
        sqlx::query(&tenant_sql(
            "UPDATE spam_cluster_members
             SET reasons = $5, similarity = greatest(similarity, $6)
             WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2
                 AND cluster_id = $3 AND application_id = $4",
        ))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(cluster)
        .bind(application)
        .bind(reasons)
        .bind(joiner.similarity)
        .execute(tx.conn())
        .await?;
        changed.insert(cluster);
        grown.insert(cluster);
    }

    for (cluster, positions) in &placement.join {
        for position in positions {
            insert_member(tx, unit, *cluster, newcomers[*position], now).await?;
        }
        changed.insert(*cluster);
        grown.insert(*cluster);
    }
    let mut created = Vec::new();
    for positions in &placement.create {
        let cluster = SpamClusterId::new().as_uuid();
        let joiners: Vec<&Joiner> = positions.iter().map(|p| newcomers[*p]).collect();
        let reasons: BTreeSet<ClusterReason> = joiners
            .iter()
            .flat_map(|joiner| joiner.reasons.iter().copied())
            .collect();
        sqlx::query(&tenant_sql(
            "INSERT INTO spam_clusters (organization_id, business_unit_id, id, status, is_open,
                 reasons, revision, member_count, candidate_count, job_count, first_member_at,
                 last_member_at, created_at, updated_at)
             SELECT $1, $2, $3, 'open', true, $4, 1, 0, 0, 0, at, at, at, at
             FROM (SELECT to_timestamp($5::float8 / 1000000) AS at) AS clock
             WHERE /*tenant*/$1::uuid IS NOT NULL",
        ))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(cluster)
        .bind(words(&reasons))
        .bind(micros(now))
        .execute(tx.conn())
        .await?;
        for joiner in joiners {
            insert_member(tx, unit, cluster, joiner, now).await?;
        }
        created.push(cluster);
        grown.insert(cluster);
    }

    let changed: Vec<Uuid> = changed.into_iter().collect();
    spam_clusters::recount(tx, unit, &changed, true, now).await?;
    spam_clusters::recount(tx, unit, &created, false, now).await?;
    for cluster in grown {
        audit(tx, unit, SpamClusterId::from_uuid(cluster), now).await?;
    }
    Ok(())
}

async fn store_fingerprint(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    own: Applicant,
    document: Uuid,
    print: u64,
    now: Timestamp,
) -> Result<(), DbError> {
    let organization = tx.organization_id().as_uuid();
    let [a, b, c, d] = synthetic_detector::bands(print);
    // A fingerprint of an earlier detector version gives way.
    sqlx::query(&tenant_sql(
        "INSERT INTO resume_fingerprints (organization_id, business_unit_id, id, application_id,
             candidate_id, document_id, simhash, band_0, band_1, band_2, band_3,
             detector_version, created_at)
         SELECT $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12,
             to_timestamp($13::float8 / 1000000)
         WHERE /*tenant*/$1::uuid IS NOT NULL
         ON CONFLICT (organization_id, application_id, document_id) DO UPDATE
         SET simhash = excluded.simhash, band_0 = excluded.band_0, band_1 = excluded.band_1,
             band_2 = excluded.band_2, band_3 = excluded.band_3,
             detector_version = excluded.detector_version, created_at = excluded.created_at",
    ))
    .bind(organization)
    .bind(unit.as_uuid())
    .bind(ResumeFingerprintId::new().as_uuid())
    .bind(own.application_id)
    .bind(own.candidate_id)
    .bind(document)
    .bind(print as i64)
    .bind(a)
    .bind(b)
    .bind(c)
    .bind(d)
    .bind(DETECTOR_VERSION)
    .bind(micros(now))
    .execute(tx.conn())
    .await?;
    Ok(())
}

async fn insert_member(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    cluster: Uuid,
    joiner: &Joiner,
    now: Timestamp,
) -> Result<(), DbError> {
    let organization = tx.organization_id().as_uuid();
    sqlx::query(&tenant_sql(
        "INSERT INTO spam_cluster_members (organization_id, business_unit_id, cluster_id,
             application_id, candidate_id, job_id, cluster_open, reasons, similarity, added_at)
         SELECT $1, $2, $3, $4, $5, $6, true, $7, $8, to_timestamp($9::float8 / 1000000)
         WHERE /*tenant*/$1::uuid IS NOT NULL",
    ))
    .bind(organization)
    .bind(unit.as_uuid())
    .bind(cluster)
    .bind(joiner.applicant.application_id)
    .bind(joiner.applicant.candidate_id)
    .bind(joiner.applicant.job_id)
    .bind(words(&joiner.reasons))
    .bind(joiner.similarity)
    .bind(micros(now))
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// `spam_cluster.detected`, with the cluster's totals and reasons.
async fn audit(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    cluster: SpamClusterId,
    now: Timestamp,
) -> Result<(), DbError> {
    let Some(row) = spam_clusters::get(tx, unit, cluster).await? else {
        return Ok(());
    };
    audit_logs::append(
        tx,
        &NewAuditEntry {
            business_unit_id: Some(unit),
            actor: Actor::System,
            subject: Subject::SpamCluster(cluster),
            event: AuditEvent::SpamClusterDetected {
                members: row.member_count,
                candidates: row.candidate_count,
                jobs: row.job_count,
                reasons: row.reasons,
            },
            trace_id: None,
            occurred_at: now,
        },
    )
    .await?;
    Ok(())
}
