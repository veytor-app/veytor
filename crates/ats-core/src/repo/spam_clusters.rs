//! The reads of `spam_clusters` and `spam_cluster_members`, and the one rewrite of a cluster's
//! totals, through the caller's own tenant transaction. A cluster that erasure left without a member is listed, read, and counted nowhere
//! (ADR 0021 A3).

use jiff::Timestamp;
use uuid::Uuid;

use crate::db::DbError;
use crate::ids::{ApplicationId, BusinessUnitId, JobId, SpamClusterId, UserId};
use crate::repo::{micros, tenant_sql};
use crate::spam::model::{ClusterStatus, ReviewDecision};
use crate::tenancy::TenantTx;

/// The most jobs a cluster names in a list (spec §8.5).
pub const JOBS_PER_CLUSTER: i64 = 5;

/// A cluster as stored. `status` and `reasons` are words of [`crate::spam::model`].
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct ClusterRow {
    pub id: Uuid,
    pub status: String,
    pub reasons: Vec<String>,
    pub revision: i32,
    pub member_count: i32,
    pub candidate_count: i32,
    pub job_count: i32,
    pub first_member_at: i64,
    pub last_member_at: i64,
    pub reviewed_at: Option<i64>,
}

/// One job a cluster has members in.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct ClusterJobRow {
    pub cluster_id: Uuid,
    pub job_id: Uuid,
    pub title: String,
}

/// A member with what the cluster page shows of its application. It holds no resume text,
/// fingerprint, bucket, or contact key.
#[derive(Clone, sqlx::FromRow)]
pub struct MemberRow {
    pub application_id: Uuid,
    pub job_id: Uuid,
    pub job_title: String,
    pub candidate_id: Uuid,
    /// The stored name, not yet masked.
    pub candidate_name: Option<String>,
    pub stage_id: Uuid,
    pub stage_name: Option<String>,
    pub stage_default_key: Option<String>,
    pub stage_category: String,
    pub application_revision: i64,
    pub source: String,
    pub applied_at: i64,
    pub reasons: Vec<String>,
    pub similarity: Option<i16>,
    pub outcome: Option<String>,
    pub added_at: i64,
}

/// The open clusters of one job (the board banner, spec §8.7).
#[derive(Debug, Clone, Copy, PartialEq, Eq, sqlx::FromRow)]
pub struct JobSummary {
    pub open_clusters: i64,
    pub applications_in_open_clusters: i64,
}

macro_rules! cluster_columns {
    () => {
        "id, status, reasons, revision, member_count, candidate_count, job_count,
    (extract(epoch FROM first_member_at) * 1000000)::bigint AS first_member_at,
    (extract(epoch FROM last_member_at) * 1000000)::bigint AS last_member_at,
    (extract(epoch FROM reviewed_at) * 1000000)::bigint AS reviewed_at"
    };
}

const LIST: &str = concat!(
    "SELECT ",
    cluster_columns!(),
    " FROM spam_clusters c
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND status = $3
    AND member_count > 0
    AND ($4::uuid IS NULL OR EXISTS (
        SELECT 1 FROM spam_cluster_members m
        WHERE m.organization_id = c.organization_id AND m.business_unit_id = c.business_unit_id
            AND m.cluster_id = c.id AND m.job_id = $4))
    AND ($5::bigint IS NULL
        OR (c.last_member_at, c.id) < (to_timestamp($5::float8 / 1000000), $6))
ORDER BY c.last_member_at DESC, c.id DESC
LIMIT $7"
);

const GET: &str = concat!(
    "SELECT ",
    cluster_columns!(),
    " FROM spam_clusters
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3 AND member_count > 0"
);

const LOCK: &str = concat!(
    "SELECT ",
    cluster_columns!(),
    " FROM spam_clusters
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3 AND member_count > 0
FOR UPDATE"
);

const JOBS: &str = "\
SELECT cluster_id, job_id, title
FROM (
    SELECT m.cluster_id, m.job_id, j.title,
        row_number() OVER (PARTITION BY m.cluster_id ORDER BY j.title, m.job_id) AS position
    FROM (SELECT DISTINCT cluster_id, job_id, organization_id, business_unit_id
          FROM spam_cluster_members
          WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2
              AND cluster_id = ANY($3)) m
    JOIN jobs j ON j.organization_id = m.organization_id
        AND j.business_unit_id = m.business_unit_id AND j.id = m.job_id
) numbered
WHERE position <= $4
ORDER BY cluster_id, position";

const MEMBERS: &str = "\
SELECT m.application_id, m.job_id, j.title AS job_title, m.candidate_id,
    c.full_name AS candidate_name, s.id AS stage_id, s.name AS stage_name,
    s.default_key AS stage_default_key, s.category AS stage_category,
    a.revision AS application_revision, a.source,
    (extract(epoch FROM a.created_at) * 1000000)::bigint AS applied_at,
    m.reasons, m.similarity, m.outcome,
    (extract(epoch FROM m.added_at) * 1000000)::bigint AS added_at
FROM spam_cluster_members m
JOIN applications a ON a.organization_id = m.organization_id
    AND a.business_unit_id = m.business_unit_id AND a.id = m.application_id
JOIN pipeline_stages s ON s.organization_id = a.organization_id
    AND s.business_unit_id = a.business_unit_id AND s.job_id = a.job_id
    AND s.id = a.current_stage_id
JOIN jobs j ON j.organization_id = m.organization_id
    AND j.business_unit_id = m.business_unit_id AND j.id = m.job_id
JOIN candidates c ON c.organization_id = m.organization_id
    AND c.business_unit_id = m.business_unit_id AND c.id = m.candidate_id
WHERE /*tenant*/m.organization_id = $1 AND m.business_unit_id = $2 AND m.cluster_id = $3
    AND ($4::bigint IS NULL
        OR (m.added_at, m.application_id) > (to_timestamp($4::float8 / 1000000), $5))
ORDER BY m.added_at, m.application_id
LIMIT $6";

const JOB_SUMMARY: &str = "\
SELECT count(DISTINCT cluster_id) AS open_clusters, count(*) AS applications_in_open_clusters
FROM spam_cluster_members
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3 AND cluster_open";

/// The clusters of `unit` in `status`, newest `last_member_at` first, after the keyset position
/// `after`; with `job`, only those with a member in that job.
pub async fn list(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    status: crate::spam::model::ClusterStatus,
    job: Option<JobId>,
    after: Option<(Timestamp, SpamClusterId)>,
    limit: i64,
) -> Result<Vec<ClusterRow>, DbError> {
    let organization = tx.organization_id().as_uuid();
    Ok(sqlx::query_as(&tenant_sql(LIST))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(status.as_str())
        .bind(job.map(JobId::as_uuid))
        .bind(after.map(|(at, _)| micros(at)))
        .bind(after.map(|(_, id)| id.as_uuid()))
        .bind(limit)
        .fetch_all(tx.conn())
        .await?)
}

/// The cluster, or `None` when the unit has no such cluster with a member.
pub async fn get(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    cluster: SpamClusterId,
) -> Result<Option<ClusterRow>, DbError> {
    one(tx, GET, unit, cluster).await
}

/// [`get`], holding the row `FOR UPDATE`. Take the candidate and application locks first
/// (ADR 0021 A3): no path locks either while it holds a cluster.
pub async fn lock(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    cluster: SpamClusterId,
) -> Result<Option<ClusterRow>, DbError> {
    one(tx, LOCK, unit, cluster).await
}

async fn one(
    tx: &mut TenantTx,
    query: &'static str,
    unit: BusinessUnitId,
    cluster: SpamClusterId,
) -> Result<Option<ClusterRow>, DbError> {
    let organization = tx.organization_id().as_uuid();
    Ok(sqlx::query_as(&tenant_sql(query))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(cluster.as_uuid())
        .fetch_optional(tx.conn())
        .await?)
}

/// Up to [`JOBS_PER_CLUSTER`] jobs of each of `clusters`, by title.
pub async fn jobs(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    clusters: &[SpamClusterId],
) -> Result<Vec<ClusterJobRow>, DbError> {
    let organization = tx.organization_id().as_uuid();
    let ids: Vec<Uuid> = clusters.iter().map(|id| id.as_uuid()).collect();
    Ok(sqlx::query_as(&tenant_sql(JOBS))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(ids)
        .bind(JOBS_PER_CLUSTER)
        .fetch_all(tx.conn())
        .await?)
}

/// The members of `cluster` in the order they joined, after the keyset position `after`.
pub async fn members(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    cluster: SpamClusterId,
    after: Option<(Timestamp, ApplicationId)>,
    limit: i64,
) -> Result<Vec<MemberRow>, DbError> {
    let organization = tx.organization_id().as_uuid();
    Ok(sqlx::query_as(&tenant_sql(MEMBERS))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(cluster.as_uuid())
        .bind(after.map(|(at, _)| micros(at)))
        .bind(after.map(|(_, id)| id.as_uuid()))
        .bind(limit)
        .fetch_all(tx.conn())
        .await?)
}

/// How many open clusters have a member in `job`, and how many of its applications are in them.
pub async fn job_summary(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
) -> Result<JobSummary, DbError> {
    let organization = tx.organization_id().as_uuid();
    Ok(sqlx::query_as(&tenant_sql(JOB_SUMMARY))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .fetch_one(tx.conn())
        .await?)
}

const RECOUNT: &str = "\
UPDATE spam_clusters c
SET member_count = t.members, candidate_count = t.candidates, job_count = t.jobs,
    reasons = CASE WHEN t.members = 0 THEN c.reasons ELSE t.reasons END,
    first_member_at = coalesce(t.first_at, c.first_member_at),
    last_member_at = coalesce(t.last_at, c.last_member_at),
    revision = c.revision + $4, updated_at = to_timestamp($5::float8 / 1000000)
FROM (
    SELECT wanted.id, count(m.application_id)::int AS members,
        count(DISTINCT m.candidate_id)::int AS candidates,
        count(DISTINCT m.job_id)::int AS jobs,
        min(m.added_at) AS first_at, max(m.added_at) AS last_at,
        ARRAY(SELECT known.reason
              FROM unnest($6::text[]) WITH ORDINALITY AS known(reason, position)
              WHERE EXISTS (SELECT 1 FROM spam_cluster_members linked
                  WHERE linked.organization_id = $1 AND linked.cluster_id = wanted.id
                      AND known.reason = ANY(linked.reasons))
              ORDER BY known.position) AS reasons
    FROM unnest($3::uuid[]) AS wanted(id)
    LEFT JOIN spam_cluster_members m ON m.organization_id = $1 AND m.cluster_id = wanted.id
    GROUP BY wanted.id
) t
WHERE /*tenant*/c.organization_id = $1 AND c.business_unit_id = $2 AND c.id = t.id";

/// Rewrites the counts, reasons, and times of `clusters` from their members, and with `changed`
/// increments their `revision`. The caller holds the clusters.
pub(crate) async fn recount(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    clusters: &[Uuid],
    changed: bool,
    now: Timestamp,
) -> Result<(), DbError> {
    let organization = tx.organization_id().as_uuid();
    let reasons: Vec<&str> = crate::spam::model::ClusterReason::ALL
        .iter()
        .map(|reason| reason.as_str())
        .collect();
    sqlx::query(&tenant_sql(RECOUNT))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(clusters)
        .bind(i32::from(changed))
        .bind(micros(now))
        .bind(reasons)
        .execute(tx.conn())
        .await?;
    Ok(())
}

const MEMBERS_AMONG: &str = "\
SELECT application_id FROM spam_cluster_members
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND cluster_id = $3
    AND application_id = ANY($4)";

const MEMBER_IDS: &str = "\
SELECT application_id FROM spam_cluster_members
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND cluster_id = $3
ORDER BY added_at, application_id";

const STANDING_REJECTED: &str = "\
SELECT a.id FROM applications a
JOIN pipeline_stages s ON s.organization_id = a.organization_id
    AND s.business_unit_id = a.business_unit_id AND s.job_id = a.job_id
    AND s.id = a.current_stage_id
WHERE /*tenant*/a.organization_id = $1 AND a.business_unit_id = $2 AND a.id = ANY($3)
    AND s.category = 'rejected'";

const REJECTION_STAGES: &str = "\
SELECT DISTINCT ON (a.id) a.id, s.id
FROM applications a
JOIN pipeline_stages s ON s.organization_id = a.organization_id
    AND s.business_unit_id = a.business_unit_id AND s.job_id = a.job_id
WHERE /*tenant*/a.organization_id = $1 AND a.business_unit_id = $2 AND a.id = ANY($3)
    AND s.category = 'rejected' AND s.archived_at IS NULL
ORDER BY a.id, s.position";

const CLOSE: &str = "\
UPDATE spam_clusters SET status = $4, is_open = false, reviewed_by = $5,
    reviewed_at = to_timestamp($6::float8 / 1000000), revision = revision + 1,
    updated_at = to_timestamp($6::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";

const SET_OUTCOMES: &str = "\
UPDATE spam_cluster_members SET
    outcome = CASE WHEN application_id = ANY($4) THEN 'rejected' ELSE 'kept' END,
    confirmed_spam_evidence = application_id = ANY($5)
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND cluster_id = $3";

const INSERT_REVIEW: &str = "\
INSERT INTO spam_cluster_reviews (id, cluster_id, organization_id, business_unit_id, decision,
    revision, reviewed_by, rejected_count, kept_count, bulk_move_ids, reviewed_at)
VALUES ($3, $4, $1, $2, $5, $6, $7, $8, $9, $10, to_timestamp($11::float8 / 1000000))";

/// Those of `applications` that are members of `cluster`.
pub(crate) async fn members_among(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    cluster: SpamClusterId,
    applications: &[Uuid],
) -> Result<Vec<Uuid>, DbError> {
    let organization = tx.organization_id().as_uuid();
    Ok(sqlx::query_scalar(&tenant_sql(MEMBERS_AMONG))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(cluster.as_uuid())
        .bind(applications)
        .fetch_all(tx.conn())
        .await?)
}

/// Every member of `cluster`, in the order they joined.
pub(crate) async fn member_ids(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    cluster: SpamClusterId,
) -> Result<Vec<Uuid>, DbError> {
    let organization = tx.organization_id().as_uuid();
    Ok(sqlx::query_scalar(&tenant_sql(MEMBER_IDS))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(cluster.as_uuid())
        .fetch_all(tx.conn())
        .await?)
}

/// Those of `applications` that stand in a stage of category `rejected`.
pub(crate) async fn standing_rejected(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    applications: &[Uuid],
) -> Result<Vec<Uuid>, DbError> {
    let organization = tx.organization_id().as_uuid();
    Ok(sqlx::query_scalar(&tenant_sql(STANDING_REJECTED))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(applications)
        .fetch_all(tx.conn())
        .await?)
}

/// For each of `applications`, the first active `rejected` stage of its job.
pub(crate) async fn rejection_stages(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    applications: &[Uuid],
) -> Result<Vec<(Uuid, Uuid)>, DbError> {
    let organization = tx.organization_id().as_uuid();
    Ok(sqlx::query_as(&tenant_sql(REJECTION_STAGES))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(applications)
        .fetch_all(tx.conn())
        .await?)
}

/// What a review writes of a cluster the caller holds `FOR UPDATE`.
pub(crate) struct NewReview<'a> {
    pub cluster: SpamClusterId,
    pub decision: ReviewDecision,
    /// The revision the reviewer saw.
    pub revision: i32,
    pub reviewed_by: UserId,
    pub rejected: &'a [Uuid],
    /// The members the review moved itself.
    pub moved: &'a [Uuid],
    pub kept_count: i32,
    pub bulk_move_ids: &'a [Uuid],
    pub at: Timestamp,
}

/// Closes the cluster, sets every member's outcome, and appends the review.
pub(crate) async fn record_review(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    review: NewReview<'_>,
) -> Result<(), DbError> {
    let organization = tx.organization_id().as_uuid();
    let status = match review.decision {
        ReviewDecision::ConfirmSpam => ClusterStatus::ConfirmedSpam,
        ReviewDecision::Dismiss => ClusterStatus::Dismissed,
    };
    sqlx::query(&tenant_sql(CLOSE))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(review.cluster.as_uuid())
        .bind(status.as_str())
        .bind(review.reviewed_by.as_uuid())
        .bind(micros(review.at))
        .execute(tx.conn())
        .await?;
    sqlx::query(&tenant_sql(SET_OUTCOMES))
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(review.cluster.as_uuid())
        .bind(review.rejected)
        .bind(review.moved)
        .execute(tx.conn())
        .await?;
    sqlx::query(INSERT_REVIEW)
        .bind(organization)
        .bind(unit.as_uuid())
        .bind(Uuid::new_v4())
        .bind(review.cluster.as_uuid())
        .bind(review.decision.as_str())
        .bind(review.revision)
        .bind(review.reviewed_by.as_uuid())
        .bind(i32::try_from(review.rejected.len()).unwrap_or(i32::MAX))
        .bind(review.kept_count)
        .bind(review.bulk_move_ids)
        .bind(micros(review.at))
        .execute(tx.conn())
        .await?;
    Ok(())
}
