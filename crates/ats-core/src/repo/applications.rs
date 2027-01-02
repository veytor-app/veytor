//! Application and transition storage, scoped to a tenant and business unit.

use std::collections::HashMap;
use std::collections::HashSet;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use jiff::Timestamp;
use serde_json::Value;
use uuid::Uuid;

use crate::db::DbError;
use crate::ids::ReferralLinkId;
use crate::ids::{BusinessUnitId, CandidateId, JobId, StageTransitionId};
use crate::repo::{micros, record_query, tenant_sql};
use crate::tenancy::TenantTx;

#[derive(sqlx::FromRow, serde::Deserialize)]
pub struct Card {
    pub id: Uuid,
    pub job_id: Uuid,
    pub candidate_id: Uuid,
    pub current_stage_id: Uuid,
    pub source: String,
    pub stage_entered_at: i64,
    pub created_at: i64,
    pub automations_held: bool,
    #[serde(default)]
    pub revision: i64,
    pub scorecards_requested: i16,
    pub scorecards_submitted: i16,
    pub full_name: Option<String>,
    pub email: Option<String>,
    pub anonymized: bool,
}

impl Card {
    pub fn cursor(&self) -> String {
        let mut bytes = [0; 24];
        bytes[..8].copy_from_slice(&self.stage_entered_at.to_be_bytes());
        bytes[8..].copy_from_slice(self.id.as_bytes());
        URL_SAFE_NO_PAD.encode(bytes)
    }
}

#[derive(sqlx::FromRow)]
pub struct Transition {
    pub id: StageTransitionId,
    pub from_stage_id: Option<Uuid>,
    pub to_stage_id: Uuid,
    pub moved_by: Value,
    pub moved_at: i64,
    pub bulk_move_id: Option<Uuid>,
}

const FIRST_ACTIVE_STAGE: &str = "
SELECT id FROM pipeline_stages
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3
  AND category = 'active' AND archived_at IS NULL
ORDER BY position LIMIT 1 FOR SHARE";
const INSERT_APPLICATION: &str = "
INSERT INTO applications (
    id, organization_id, business_unit_id, job_id, candidate_id, current_stage_id, source,
    stage_entered_at, created_at, updated_at, created_by, automations_held, referral_link_id
)
VALUES ($4, $1, $2, $3, $5, $6, $10, (to_timestamp($7::bigint / 1000000) + ($7 % 1000000) * interval '1 microsecond'),
        (to_timestamp($7::bigint / 1000000) + ($7 % 1000000) * interval '1 microsecond'),
        (to_timestamp($7::bigint / 1000000) + ($7 % 1000000) * interval '1 microsecond'), $8, $9, $11)
ON CONFLICT (organization_id, business_unit_id, job_id, candidate_id) DO NOTHING
RETURNING id";
const EXISTING_APPLICATION: &str = "
SELECT id FROM applications
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3 AND candidate_id = $4";
const INSERT_TRANSITION: &str = "
INSERT INTO stage_transitions (id, organization_id, business_unit_id, job_id, application_id,
    from_stage_id, to_stage_id, moved_by, moved_at, bulk_move_id)
VALUES ($4, $1, $2, $3, $5, $6, $7, $8, (to_timestamp($9::bigint / 1000000) + ($9 % 1000000) * interval '1 microsecond'), $10)";
const INSERT_TRANSITIONS: &str = "
INSERT INTO stage_transitions (id, organization_id, business_unit_id, job_id, application_id,
    from_stage_id, to_stage_id, moved_by, moved_at, bulk_move_id)
SELECT moved.id, $1, $2, $3, moved.application_id, moved.from_stage_id, $7, $8,
       (to_timestamp($9::bigint / 1000000) + ($9 % 1000000) * interval '1 microsecond'), $10
FROM unnest($4::uuid[], $5::uuid[], $6::uuid[]) AS moved(id, application_id, from_stage_id)";
const SET_ACTIVITY: &str = "
UPDATE candidates
SET last_activity_at = to_timestamp(activity.at::float8 / 1000000),
    retention_until = to_timestamp(activity.retention_until::float8 / 1000000)
FROM unnest($3::uuid[], $4::bigint[], $5::bigint[]) AS activity(candidate_id, at, retention_until)
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = activity.candidate_id";
const RELEASE: &str = "
UPDATE applications SET automations_held = false, updated_at = to_timestamp($4::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3 AND automations_held";
const CANDIDATE_OF: &str = "
SELECT candidate_id FROM applications
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3";

macro_rules! card_columns {
    () => {
        "a.id, a.job_id, a.candidate_id, a.current_stage_id, a.source, a.automations_held, a.revision,
         (extract(epoch FROM a.stage_entered_at) * 1000000)::bigint AS stage_entered_at,
         (extract(epoch FROM a.created_at) * 1000000)::bigint AS created_at,
         a.scorecards_requested, a.scorecards_submitted, c.full_name, c.email,
         c.anonymized_at IS NOT NULL AS anonymized"
    };
}
const GET_CARD: &str = concat!(
    "SELECT ",
    card_columns!(),
    "
     FROM applications a
     JOIN candidates c ON (c.organization_id, c.business_unit_id, c.id) =
                          (a.organization_id, a.business_unit_id, a.candidate_id)
     WHERE /*tenant*/a.organization_id = $1 AND a.business_unit_id = $2 AND a.id = $3"
);
const GET_CARDS: &str = concat!(
    "SELECT ",
    card_columns!(),
    "
     FROM applications a
     JOIN candidates c ON (c.organization_id, c.business_unit_id, c.id) =
                          (a.organization_id, a.business_unit_id, a.candidate_id)
     WHERE /*tenant*/a.organization_id = $1 AND a.business_unit_id = $2 AND a.id = ANY($3)"
);
const HISTORIES: &str = "
SELECT application_id, id, from_stage_id, to_stage_id,
       CASE WHEN moved_by->>'kind'='assessment' AND NOT EXISTS (
           SELECT 1 FROM assessment_submissions s
           WHERE s.organization_id=t.organization_id AND s.business_unit_id=t.business_unit_id
             AND s.application_id=t.application_id AND s.progression_transition_id=t.id
             AND s.voided_at IS NULL AND s.results_erased_at IS NULL
       ) THEN jsonb_build_object('kind','automated','id',NULL) ELSE moved_by END AS moved_by,
       bulk_move_id, (extract(epoch FROM moved_at) * 1000000)::bigint AS moved_at
FROM stage_transitions t
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = ANY($3)
  AND application_id = ANY($4)
ORDER BY application_id, moved_at DESC, id DESC";
const HISTORY: &str = "
SELECT id, from_stage_id, to_stage_id,
       CASE WHEN moved_by->>'kind'='assessment' AND NOT EXISTS (
           SELECT 1 FROM assessment_submissions s
           WHERE s.organization_id=t.organization_id AND s.business_unit_id=t.business_unit_id
             AND s.application_id=t.application_id AND s.progression_transition_id=t.id
             AND s.voided_at IS NULL AND s.results_erased_at IS NULL
       ) THEN jsonb_build_object('kind','automated','id',NULL) ELSE moved_by END AS moved_by,
       bulk_move_id, (extract(epoch FROM moved_at) * 1000000)::bigint AS moved_at
FROM stage_transitions t
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3 AND application_id = $4
ORDER BY moved_at DESC, id DESC";

pub(crate) async fn first_active_stage(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
) -> Result<Option<Uuid>, DbError> {
    Ok(sqlx::query_scalar(&tenant_sql(FIRST_ACTIVE_STAGE))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .fetch_optional(tx.conn())
        .await?)
}

/// The candidate and the job are already locked by the intake operation.
pub(crate) struct NewApplication {
    pub candidate: CandidateId,
    pub job: JobId,
    pub stage: Uuid,
    pub at: Timestamp,
    pub creator: Value,
    pub held: bool,
    pub source: &'static str,
    pub referral_link: Option<ReferralLinkId>,
}

pub(crate) async fn insert(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    new: &NewApplication,
) -> Result<Result<Uuid, Uuid>, DbError> {
    let org = tx.organization_id().as_uuid();
    record_query(INSERT_APPLICATION);
    let inserted = sqlx::query_scalar(INSERT_APPLICATION)
        .bind(org)
        .bind(unit.as_uuid())
        .bind(new.job.as_uuid())
        .bind(Uuid::new_v4())
        .bind(new.candidate.as_uuid())
        .bind(new.stage)
        .bind(micros(new.at))
        .bind(&new.creator)
        .bind(new.held)
        .bind(new.source)
        .bind(new.referral_link.map(ReferralLinkId::as_uuid))
        .fetch_optional(tx.conn())
        .await?;
    if let Some(id) = inserted {
        return Ok(Ok(id));
    }
    let existing = sqlx::query_scalar(&tenant_sql(EXISTING_APPLICATION))
        .bind(org)
        .bind(unit.as_uuid())
        .bind(new.job.as_uuid())
        .bind(new.candidate.as_uuid())
        .fetch_one(tx.conn())
        .await?;
    Ok(Err(existing))
}

pub(crate) struct NewTransition<'a> {
    pub job: JobId,
    pub application: Uuid,
    pub from: Option<Uuid>,
    pub to: Uuid,
    pub actor: &'a Value,
    pub at: Timestamp,
    pub bulk_move: Option<Uuid>,
}

pub(crate) async fn append_transition(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    new: NewTransition<'_>,
) -> Result<StageTransitionId, DbError> {
    let id = StageTransitionId::new();
    record_query(INSERT_TRANSITION);
    sqlx::query(INSERT_TRANSITION)
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(new.job.as_uuid())
        .bind(id.as_uuid())
        .bind(new.application)
        .bind(new.from)
        .bind(new.to)
        .bind(new.actor)
        .bind(micros(new.at))
        .bind(new.bulk_move)
        .execute(tx.conn())
        .await?;
    Ok(id)
}

pub(crate) struct Activity {
    pub candidate: CandidateId,
    pub at: Timestamp,
    pub retention_until: Timestamp,
}

/// One statement for any number of candidates. The caller holds their locks.
pub(crate) async fn set_activity(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    activities: &[Activity],
) -> Result<(), DbError> {
    let candidates: Vec<_> = activities.iter().map(|a| a.candidate.as_uuid()).collect();
    let at: Vec<_> = activities.iter().map(|a| micros(a.at)).collect();
    let until: Vec<_> = activities
        .iter()
        .map(|a| micros(a.retention_until))
        .collect();
    sqlx::query(&tenant_sql(SET_ACTIVITY))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidates)
        .bind(at)
        .bind(until)
        .execute(tx.conn())
        .await?;
    Ok(())
}

pub(crate) async fn candidate_of(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    application: Uuid,
) -> Result<Option<CandidateId>, DbError> {
    Ok(sqlx::query_scalar(&tenant_sql(CANDIDATE_OF))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(application)
        .fetch_optional(tx.conn())
        .await?
        .map(CandidateId::from_uuid))
}

pub(crate) async fn release(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    application: Uuid,
    at: Timestamp,
) -> Result<bool, DbError> {
    let updated = sqlx::query(&tenant_sql(RELEASE))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(application)
        .bind(micros(at))
        .execute(tx.conn())
        .await?;
    Ok(updated.rows_affected() == 1)
}

pub async fn get_card(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    application: Uuid,
) -> Result<Option<Card>, DbError> {
    Ok(sqlx::query_as(&tenant_sql(GET_CARD))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(application)
        .fetch_optional(tx.conn())
        .await?)
}

/// The cards of those of `applications` that are of the unit, in one statement, in no order.
pub async fn get_cards(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    applications: &[Uuid],
) -> Result<Vec<Card>, DbError> {
    Ok(sqlx::query_as(&tenant_sql(GET_CARDS))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(applications)
        .fetch_all(tx.conn())
        .await?)
}

/// [`history`] of each of `applications`, whose jobs are `jobs`.
pub async fn histories(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    jobs: &[Uuid],
    applications: &[Uuid],
) -> Result<HashMap<Uuid, Vec<Transition>>, DbError> {
    #[derive(sqlx::FromRow)]
    struct Row {
        application_id: Uuid,
        #[sqlx(flatten)]
        transition: Transition,
    }
    let rows: Vec<Row> = sqlx::query_as(&tenant_sql(HISTORIES))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(jobs)
        .bind(applications)
        .fetch_all(tx.conn())
        .await?;
    let mut histories: HashMap<Uuid, Vec<Transition>> = HashMap::new();
    for row in rows {
        histories
            .entry(row.application_id)
            .or_default()
            .push(row.transition);
    }
    Ok(histories)
}

pub async fn history(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    application: Uuid,
) -> Result<Vec<Transition>, DbError> {
    Ok(sqlx::query_as(&tenant_sql(HISTORY))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .bind(application)
        .fetch_all(tx.conn())
        .await?)
}

#[derive(sqlx::FromRow)]
pub struct BoardColumn {
    pub job_id: Uuid,
    pub title: String,
    pub status: String,
    pub stage: Option<sqlx::types::Json<crate::repo::pipeline::Stage>>,
    pub application_count: i64,
    /// The stage's matches of a search or filter; present only in a filtered read.
    #[sqlx(default)]
    pub matched_count: Option<i64>,
    /// False when the search term has no usable trigram; present only in a filtered read.
    #[sqlx(default)]
    pub term_usable: Option<bool>,
    pub cards: sqlx::types::Json<Vec<Card>>,
}

/// The exact count of each stage of the job: the sum of its stored changes (ADR 0008 §6), never
/// an aggregate over `applications`. Materialized: row-level security makes the planner expect
/// one stage, so it would otherwise run the sum again for each stage.
macro_rules! stage_counts_cte {
    () => {
        "counts AS MATERIALIZED (
         SELECT stage_id, sum(delta)::bigint AS application_count
         FROM pipeline_stage_count_entries
         WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3
         GROUP BY stage_id
     )"
    };
}

// Sum the job's stored counts once. For each stage, limit applications before joining candidates.
const BOARD: &str = concat!(
    "WITH ",
    stage_counts_cte!(),
    "
     SELECT j.id AS job_id, j.title, j.status,
            CASE WHEN s.id IS NOT NULL THEN jsonb_build_object(
                'id', s.id, 'job_id', s.job_id, 'category', s.category, 'default_key', s.default_key,
                'name', s.name, 'position', s.position, 'entry_automations_json', s.entry_automations_json,
                'archived_at', NULL,
                'created_at', (extract(epoch FROM s.created_at) * 1000000)::bigint,
                'updated_at', (extract(epoch FROM s.updated_at) * 1000000)::bigint
            ) END AS stage,
            coalesce(counts.application_count, 0) AS application_count,
            coalesce(page.cards, '[]'::jsonb) AS cards
     FROM jobs j
     LEFT JOIN pipeline_stages s ON (s.organization_id, s.business_unit_id, s.job_id) =
                                    (j.organization_id, j.business_unit_id, j.id)
                                AND s.archived_at IS NULL
     LEFT JOIN counts ON counts.stage_id = s.id
     LEFT JOIN LATERAL (
         SELECT jsonb_agg(to_jsonb(card) ORDER BY card.stage_entered_at, card.id) AS cards
         FROM (
             SELECT ", card_columns!(), "
             FROM (
                 SELECT id, organization_id, business_unit_id, job_id, candidate_id, current_stage_id,
                        source, automations_held, revision, stage_entered_at, created_at, scorecards_requested, scorecards_submitted
                 FROM applications
                 WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3
                   AND current_stage_id = s.id
                 ORDER BY stage_entered_at, id LIMIT $4
             ) a
             JOIN candidates c ON (c.organization_id, c.business_unit_id, c.id) =
                                  (a.organization_id, a.business_unit_id, a.candidate_id)
         ) card
     ) page ON true
     WHERE /*tenant*/j.organization_id = $1 AND j.business_unit_id = $2 AND j.id = $3
     ORDER BY s.position, s.id"
);

/// One statement returns the visible stages, exact counts and one bounded page per stage.
/// An empty vector is a missing job; a row without a stage is an uninitialized pipeline.
pub async fn board(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    limit: u16,
) -> Result<Vec<BoardColumn>, DbError> {
    Ok(sqlx::query_as(&tenant_sql(BOARD))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .bind(i64::from(limit))
        .fetch_all(tx.conn())
        .await?)
}

macro_rules! column_sql {
    ($cursor:literal, $limit:literal) => {
        concat!(
    "SELECT CASE WHEN card.id IS NOT NULL THEN to_jsonb(card) END
     FROM pipeline_stages s
     LEFT JOIN LATERAL (
         SELECT ", card_columns!(), "
         FROM (
             SELECT id, organization_id, business_unit_id, job_id, candidate_id, current_stage_id,
                    source, automations_held, revision, stage_entered_at, created_at, scorecards_requested, scorecards_submitted
             FROM applications
             WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3
               AND current_stage_id = $4
               ", $cursor, "
             ORDER BY stage_entered_at, id LIMIT ", $limit, "
         ) a
         JOIN candidates c ON (c.organization_id, c.business_unit_id, c.id) =
                              (a.organization_id, a.business_unit_id, a.candidate_id)
         ORDER BY a.stage_entered_at, a.id
     ) card ON true
     WHERE /*tenant*/s.organization_id = $1 AND s.business_unit_id = $2
       AND s.job_id = $3 AND s.id = $4 AND s.archived_at IS NULL"

        )
    };
}
const COLUMN_PAGE: &str = column_sql!("", "$5");
const COLUMN_AFTER: &str = column_sql!(
    "AND (stage_entered_at, id) > (
         (TIMESTAMP '1970-01-01' + ($5::bigint / 86400000000)::integer * INTERVAL '1 day'
            + ($5::bigint % 86400000000) * INTERVAL '1 microsecond') AT TIME ZONE 'UTC',
         $6::uuid
     )",
    "$7"
);

#[derive(Debug, Clone, Copy)]
pub struct Cursor {
    pub entered_at: Timestamp,
    pub application: Uuid,
}

/// The earliest instant PostgreSQL's `timestamptz` holds (4713 BC), in microseconds since the Unix epoch.
pub const PG_MIN_UNIX_MICROSECONDS: i64 = -210_866_803_200_000_000;

impl Cursor {
    pub fn decode(text: &str) -> Option<Self> {
        if text.len() != 32 {
            return None;
        }
        let bytes = URL_SAFE_NO_PAD.decode(text).ok()?;
        let (timestamp, id) = bytes.split_at(8);
        let micros = i64::from_be_bytes(timestamp.try_into().ok()?);
        if micros < PG_MIN_UNIX_MICROSECONDS {
            return None;
        }
        Some(Self {
            entered_at: Timestamp::from_microsecond(micros).ok()?,
            application: Uuid::from_slice(id).ok()?,
        })
    }
}

pub async fn column_page(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    stage: Uuid,
    after: Option<Cursor>,
    limit: u16,
) -> Result<Option<Vec<Card>>, DbError> {
    let query = if after.is_some() {
        COLUMN_AFTER
    } else {
        COLUMN_PAGE
    };
    let sql = tenant_sql(query);
    let query = sqlx::query_scalar(&sql)
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .bind(stage);
    let query = match after {
        Some(cursor) => query
            .bind(micros(cursor.entered_at))
            .bind(cursor.application),
        None => query,
    };
    let rows: Vec<Option<sqlx::types::Json<Card>>> =
        query.bind(i64::from(limit)).fetch_all(tx.conn()).await?;
    if rows.is_empty() {
        return Ok(None);
    }
    let mut cards: Vec<_> = rows.into_iter().flatten().map(|card| card.0).collect();
    cards.sort_unstable_by_key(|card| (card.stage_entered_at, card.id));
    Ok(Some(cards))
}

const FOR_CANDIDATE: &str = concat!(
    "SELECT ",
    card_columns!(),
    "
     FROM applications a
     JOIN candidates c ON (c.organization_id, c.business_unit_id, c.id) =
                          (a.organization_id, a.business_unit_id, a.candidate_id)
     WHERE /*tenant*/a.organization_id = $1 AND a.business_unit_id = $2 AND a.candidate_id = $3
     ORDER BY a.stage_entered_at, a.id"
);

pub async fn for_candidate(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
) -> Result<Vec<Card>, DbError> {
    Ok(sqlx::query_as(&tenant_sql(FOR_CANDIDATE))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .fetch_all(tx.conn())
        .await?)
}

#[derive(sqlx::FromRow)]
pub(crate) struct MoveRow {
    pub id: Uuid,
    pub job_id: Uuid,
    pub candidate_id: Uuid,
    pub current_stage_id: Uuid,
    pub automations_held: bool,
    pub revision: i64,
}

const LOCATE_APPLICATIONS: &str = "
SELECT id, job_id, candidate_id, current_stage_id, automations_held, revision
FROM applications
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = ANY($3)
ORDER BY id";
const LOCK_APPLICATIONS: &str = "
SELECT id, job_id, candidate_id, current_stage_id, automations_held, revision
FROM applications
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = ANY($3)
ORDER BY id FOR UPDATE";
const LOCK_TARGET_STAGE: &str = "
SELECT job_id, archived_at IS NOT NULL FROM pipeline_stages
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
FOR SHARE";
const MOVE_APPLICATIONS: &str = "
UPDATE applications SET current_stage_id = $5, revision = revision + 1,
    stage_entered_at = to_timestamp($6::bigint / 1000000) + ($6 % 1000000) * interval '1 microsecond',
    updated_at = to_timestamp($6::bigint / 1000000) + ($6 % 1000000) * interval '1 microsecond'
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3 AND id = ANY($4)";

pub(crate) async fn move_rows(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    ids: &[Uuid],
    lock: bool,
) -> Result<Vec<MoveRow>, DbError> {
    let query = if lock {
        LOCK_APPLICATIONS
    } else {
        LOCATE_APPLICATIONS
    };
    Ok(sqlx::query_as(&tenant_sql(query))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(ids)
        .fetch_all(tx.conn())
        .await?)
}

/// Serialize interview content changes with panel edits without changing the application.
pub(crate) async fn lock_for_interview(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: Uuid,
) -> Result<Option<MoveRow>, DbError> {
    Ok(move_rows(tx, unit, &[id], true).await?.pop())
}

/// The caller must hold the application locks before reading the latest transition timestamps.
pub(crate) async fn latest_transition_micros(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    applications: &[Uuid],
) -> Result<Option<i64>, DbError> {
    const QUERY: &str = "
SELECT (extract(epoch FROM max(latest.moved_at)) * 1000000)::bigint
FROM unnest($4::uuid[]) AS affected(id)
CROSS JOIN LATERAL (
    SELECT moved_at FROM stage_transitions
    WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3
      AND application_id = affected.id
    ORDER BY moved_at DESC LIMIT 1
) latest";
    Ok(sqlx::query_scalar(&tenant_sql(QUERY))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .bind(applications)
        .fetch_one(tx.conn())
        .await?)
}

const STAGE_IS_REJECTED: &str = "
SELECT EXISTS (SELECT 1 FROM pipeline_stages
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
  AND category = 'rejected')";

const DECISION_STAGES: &str = "
SELECT id FROM pipeline_stages
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = ANY($3)
  AND category IN ('rejected', 'hired')";

/// Those of `stages` that decide about a candidate: their category is `rejected` or `hired`,
/// whatever their name. A stage the unit does not have is not one. A stage's category never
/// changes, so this read takes no lock.
pub async fn decision_stages(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    stages: &[Uuid],
) -> Result<HashSet<Uuid>, DbError> {
    let decided: Vec<Uuid> = sqlx::query_scalar(&tenant_sql(DECISION_STAGES))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(stages)
        .fetch_all(tx.conn())
        .await?;
    Ok(decided.into_iter().collect())
}

/// A stage's category never changes, so this read takes no lock.
pub(crate) async fn is_rejected_stage(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    stage: Uuid,
) -> Result<bool, DbError> {
    Ok(sqlx::query_scalar(&tenant_sql(STAGE_IS_REJECTED))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(stage)
        .fetch_one(tx.conn())
        .await?)
}

pub(crate) async fn lock_target(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    stage: Uuid,
) -> Result<Option<(Uuid, bool)>, DbError> {
    Ok(sqlx::query_as(&tenant_sql(LOCK_TARGET_STAGE))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(stage)
        .fetch_optional(tx.conn())
        .await?)
}

/// Moves every application of `applications` in one statement, so the stored stage counts gain
/// one row per stage, not one per application (ADR 0008 §6).
/// The caller holds the application locks.
pub(crate) async fn move_to(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    applications: &[Uuid],
    stage: Uuid,
    at: Timestamp,
) -> Result<(), DbError> {
    sqlx::query(&tenant_sql(MOVE_APPLICATIONS))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .bind(applications)
        .bind(stage)
        .bind(micros(at))
        .execute(tx.conn())
        .await?;
    Ok(())
}

pub(crate) struct Transitions<'a> {
    pub job: JobId,
    /// Each application and the stage it leaves.
    pub applications: &'a [(Uuid, Uuid)],
    pub to: Uuid,
    pub actor: &'a Value,
    pub at: Timestamp,
    pub bulk_move: Option<Uuid>,
}

/// Appends one transition per application, in one statement. The returned IDs are in the order
/// of the applications.
pub(crate) async fn append_transitions(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    new: Transitions<'_>,
) -> Result<Vec<StageTransitionId>, DbError> {
    let ids: Vec<_> = new
        .applications
        .iter()
        .map(|_| StageTransitionId::new())
        .collect();
    let (applications, from): (Vec<_>, Vec<_>) = new.applications.iter().copied().unzip();
    record_query(INSERT_TRANSITIONS);
    sqlx::query(INSERT_TRANSITIONS)
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(new.job.as_uuid())
        .bind(ids.iter().map(|id| id.as_uuid()).collect::<Vec<_>>())
        .bind(applications)
        .bind(from)
        .bind(new.to)
        .bind(new.actor)
        .bind(micros(new.at))
        .bind(new.bulk_move)
        .execute(tx.conn())
        .await?;
    Ok(ids)
}

mod search;
pub use search::{
    BOARD_FILTERED_SQL, BOARD_SEARCHED_SQL, COLUMN_FILTERED_SQL, COLUMN_SEARCHED_SQL,
    ScorecardStatus, SearchFilters, Searched, board_filtered, column_page_filtered,
};

#[cfg(test)]
mod search_tests;
#[cfg(test)]
mod tests;
