//! The ranked list of a job and its live preview (resume matching spec §§6.8, 7.6). It stores
//! nothing. The reads decide from `application_ranking_states`, one row of facts per application
//! that triggers write (ADR 0016 A11), and compare those facts with the clock, the notice minimum
//! and the job. Every row of a page is then checked again with the full rule of [`super::read`]:
//! the stored state never proves consent.
//!
//! What each read costs:
//!
//! - the stored page walks the order index of the current settings version, criteria and each
//!   embedding space, and stops when the page is full, also when no stored score is current;
//! - the `not_scored` page walks the index of the rows that are listed for their own facts, and
//!   the ranges of expired and outdated grants, and stops when the page is full, also when the
//!   list is empty or short. When the whole job is not scored (no criteria or no embedding
//!   model), it walks the job's index;
//! - `pending_count` reads only the rows that are not current: those whose own facts leave them
//!   open, from one partial index, and those evaluated for other versions than the job's, from
//!   the ranges of the order index around the current ones;
//! - a preview reads one entry per current score from the order index;
//! - the check reads only the applications of the page.
//!
//! No ranking request loads documents, consents or audit rows of an application that is not on
//! its page. A stage filter adds one lookup of the application per row read.

use std::collections::{HashMap, HashSet};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jiff::Timestamp;
use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use super::read::{self, JobFacts, Reason, Standing};
use super::score::tier_of;
use super::settings::SettingsIssue;
use super::{FitTier, MatchSettings, MatchWeights};
use crate::ai::EmbeddingSupport;
use crate::candidates::identity::DigestKeys;
use crate::db::DbError;
use crate::ids::{BusinessUnitId, JobId};
use crate::repo::tenant_sql;
use crate::tenancy::TenantTx;

/// The distinct embedding spaces of the job's criterion vectors.
const SPACES: &str = "\
SELECT DISTINCT config_digest, dimensions FROM job_criterion_embeddings
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3";

/// The lowest notice version of an `ai_scoring` grant that counts in the unit.
const MINIMUM_NOTICE: &str = "\
SELECT coalesce((
  SELECT m.min_version FROM consent_notice_minimums m
  JOIN business_units u ON u.country_code = m.country_code
  WHERE /*tenant*/u.organization_id = $1 AND u.id = $2 AND m.purpose = 'ai_scoring'), 1)";

/// The row's parse and evaluation are of the grant it holds, so only the job can make its score
/// stale. The partial indexes repeat this text.
macro_rules! settled {
    () => {
        "s.parse_status = 'succeeded' AND s.parse_grant_id = s.grant_id
  AND s.eval_parse_id = s.parse_id AND s.eval_grant_id = s.grant_id"
    };
}

/// A settled row evaluated for the job's settings version and criteria.
macro_rules! of_this_job {
    () => {
        concat!(
            " AND ",
            settled!(),
            " AND s.eval_settings_version = $6 AND s.eval_criteria_digest = $7"
        )
    };
}

/// Each stored row of the job with `unscored`, null when its score is current.
///
/// `$4` now in microseconds, `$5` the minimum notice version, `$6` to `$8` the settings version,
/// criteria digest and embedding spaces a current score has, `$9` the embedding support, `$10`
/// whether the job has no criteria, `$11` the configuration's digest, `$12` the preview weights,
/// `$13` the stage.
macro_rules! standing {
    ($filter:expr) => {
        concat!(
            "\
SELECT s.application_id, s.application_created_at AS created_at, s.overall_skill_sim,
  s.recent_skill_sim, s.seniority_fit, s.fit_raw, s.score_halves,
  CASE
    WHEN $9 IN ('configured', 'unusable') AND g.id IS NOT NULL AND s.parse_status = 'succeeded'
      AND s.parse_grant_id = g.id AND s.eval_parse_id = s.parse_id AND s.eval_grant_id = g.id
      AND s.eval_settings_version = $6 AND s.eval_criteria_digest = $7
      AND s.eval_config_digest = ANY($8)
      THEN NULL
    WHEN g.id IS NULL THEN 'no_consent'
    WHEN s.document_id IS NULL THEN 'no_resume'
    WHEN s.parse_status = 'failed' THEN 'parse_failed'
    WHEN $10 THEN 'no_criteria'
    WHEN s.parse_status IS DISTINCT FROM 'succeeded' OR s.parse_grant_id IS DISTINCT FROM g.id
      THEN CASE WHEN s.eval_parse_id IS NULL THEN 'parse_pending' ELSE 'stale' END
    WHEN $9 = 'not_configured' THEN 'ai_not_configured'
    WHEN $9 = 'unsupported' THEN 'capability_unsupported'
    WHEN s.failed_inputs <> '{}' AND encode(sha256(
          convert_to('talvoro.fit-inputs.v1', 'UTF8') || '\\x00'::bytea || uuid_send(s.parse_id)
          || uuid_send(g.id) || int4send($6) || $7 || convert_to($11, 'UTF8')), 'hex')
          = ANY(s.failed_inputs)
      THEN 'evaluation_failed'
    WHEN $9 = 'unusable' THEN 'ai_not_configured'
    ELSE 'stale'
  END AS unscored
FROM application_ranking_states s
CROSS JOIN LATERAL (SELECT CASE WHEN (s.grant_expires_at IS NULL
      OR s.grant_expires_at > to_timestamp($4::float8 / 1000000))
    AND s.grant_notice_version >= $5 THEN s.grant_id END AS id) g
WHERE /*tenant*/s.organization_id = $1 AND s.business_unit_id = $2 AND s.job_id = $3
  AND ($13::uuid IS NULL OR EXISTS (
    SELECT 1 FROM applications a
    WHERE a.organization_id = s.organization_id AND a.id = s.application_id
      AND a.current_stage_id = $13))",
            $filter
        )
    };
}

/// `ranked`: each row with its `reason` and its `fit` under the stored or the previewed weights.
macro_rules! ranked {
    ($filter:expr) => {
        concat!(
            "SELECT application_id, created_at,
    CASE WHEN total = 0 THEN 'no_active_component' ELSE unscored END AS reason,
    CASE
      WHEN unscored IS NOT NULL OR total = 0 THEN NULL
      WHEN total IS NULL THEN fit_raw
      ELSE (2 * (($12::int[])[1] * overall_skill_sim + ($12::int[])[2] * recent_skill_sim
            + ($12::int[])[3] * coalesce(seniority_fit, 0)) + total) / (2 * total)
    END AS fit,
    score_halves
  FROM (
    SELECT t.*,
      CASE WHEN t.unscored IS NULL AND $12::int[] IS NOT NULL THEN
        ($12::int[])[1] + ($12::int[])[2]
          + CASE WHEN t.seniority_fit IS NULL THEN 0 ELSE ($12::int[])[3] END
      END AS total
    FROM (",
            standing!($filter),
            ") t
  ) w"
        )
    };
}

/// A preview's page: every current score is weighed again before the page is cut. It is not built
/// on `ranked`, which would evaluate the standing of a row once for the filter, once for the
/// weights and once for the order.
const PREVIEW: &str = concat!(
    "SELECT application_id, (extract(epoch FROM created_at) * 1000000)::bigint AS created_at, fit,
  (fit * 20 + 1000) / 2000 AS halves
FROM (
  SELECT application_id, created_at,
    (2 * (($12::int[])[1] * overall_skill_sim + ($12::int[])[2] * recent_skill_sim
          + ($12::int[])[3] * coalesce(seniority_fit, 0)) + total) / (2 * nullif(total, 0)) AS fit
  FROM (
    SELECT t.*, ($12::int[])[1] + ($12::int[])[2]
        + CASE WHEN t.seniority_fit IS NULL THEN 0 ELSE ($12::int[])[3] END AS total
    FROM (",
    standing!(concat!(
        of_this_job!(),
        " AND s.eval_config_digest = ANY($8)"
    )),
    ") t
    WHERE t.unscored IS NULL
  ) w
) r
WHERE fit IS NOT NULL
  AND ($14::int IS NULL OR fit < $14
       OR (fit = $14 AND (created_at, application_id) >
                         (to_timestamp(0) + $15::bigint * interval '1 microsecond', $16::uuid)))
ORDER BY fit DESC, r.created_at, application_id
LIMIT $17"
);

/// The stored page: the first rows of each embedding space in the order of the order index, then
/// the first of those.
const STORED: &str = concat!(
    "SELECT application_id, (extract(epoch FROM created_at) * 1000000)::bigint AS created_at,
  fit_raw AS fit, score_halves AS halves
FROM unnest($8::text[]) AS space(digest)
CROSS JOIN LATERAL (
  SELECT * FROM (",
    standing!(concat!(
        of_this_job!(),
        " AND s.eval_config_digest = space.digest AND s.fit_raw <= coalesce($14::int, 2147483647)
  AND ($14::int IS NULL OR s.fit_raw < $14
       OR (s.application_created_at, s.application_id) >
          (to_timestamp(0) + $15::bigint * interval '1 microsecond', $16::uuid))"
    )),
    ") c
  WHERE unscored IS NULL
  ORDER BY fit_raw DESC, c.created_at, application_id
  LIMIT $17
) t
ORDER BY fit_raw DESC, t.created_at, application_id
LIMIT $17"
);

/// One way a row can be listed as not scored, read after `$14` until `$15` rows are found.
macro_rules! listed {
    ($filter:expr) => {
        concat!(
            "(SELECT application_id, reason FROM (",
            ranked!($filter),
            ") r
  WHERE reason NOT IN ('parse_pending', 'stale')
  ORDER BY application_id LIMIT $15)"
        )
    };
}

/// The `not_scored` page when the whole job is listed for what the job or the provider lacks.
const UNSCORED_JOB: &str = listed!(" AND ($14::uuid IS NULL OR s.application_id > $14)");

/// The `not_scored` page otherwise: the rows listed for their own facts, the grants that expired
/// or fell below the notice minimum with no write, and, for a preview of the seniority alone, the
/// scores without one.
const UNSCORED: &str = concat!(
    "SELECT application_id, reason FROM (",
    listed!(
        " AND (s.grant_id IS NULL OR s.document_id IS NULL OR s.parse_status = 'failed'
          OR s.failed_inputs <> '{}')
  AND ($14::uuid IS NULL OR s.application_id > $14)"
    ),
    " UNION ",
    listed!(
        " AND s.grant_expires_at <= to_timestamp($4::float8 / 1000000)
  AND ($14::uuid IS NULL OR s.application_id > $14)"
    ),
    " UNION ",
    listed!(
        " AND s.grant_id IS NOT NULL AND s.grant_notice_version < $5
  AND ($14::uuid IS NULL OR s.application_id > $14)"
    ),
    " UNION ",
    listed!(concat!(
        of_this_job!(),
        " AND ($12::int[])[1] = 0 AND ($12::int[])[2] = 0 AND s.seniority_fit IS NULL
  AND ($14::uuid IS NULL OR s.application_id > $14)"
    )),
    ") u
ORDER BY application_id
LIMIT $15"
);

/// How many of the rows `$filter` selects are pending.
macro_rules! pending {
    ($filter:expr) => {
        concat!(
            "(SELECT count(*) AS n FROM (",
            standing!($filter),
            ") c WHERE unscored IN ('parse_pending', 'stale'))"
        )
    };
}

/// A row is pending in one of two ways, and an index finds each without the current rows: its
/// own facts leave it open, or it is settled for other versions than the job's. The second reads
/// the ranges around the job's version and criteria, and between its embedding spaces. `'g'` sorts
/// after every hex digest.
///
/// Each range has its own count. PostgreSQL 17 ends a scan on a row comparison only by its first
/// column, and it flattens a lateral join with no aggregate into a filter over every current row.
const PENDING: &str = concat!(
    "SELECT ",
    pending!(concat!(
        " AND s.grant_id IS NOT NULL AND s.document_id IS NOT NULL
  AND s.parse_status IS DISTINCT FROM 'failed' AND (",
        settled!(),
        ") IS NOT TRUE"
    )),
    " + ",
    pending!(concat!(
        " AND ",
        settled!(),
        " AND s.eval_settings_version < $6"
    )),
    " + ",
    pending!(concat!(
        " AND ",
        settled!(),
        " AND s.eval_settings_version > $6"
    )),
    " + ",
    pending!(concat!(
        " AND ",
        settled!(),
        " AND s.eval_settings_version = $6 AND s.eval_criteria_digest < $7"
    )),
    " + ",
    pending!(concat!(
        " AND ",
        settled!(),
        " AND s.eval_settings_version = $6 AND s.eval_criteria_digest > $7"
    )),
    " + (SELECT coalesce(sum(other.n), 0)::bigint
  FROM (
    SELECT lag(digest, 1, '') OVER (ORDER BY digest) AS low, digest AS high
    FROM unnest(array_append($8::text[], 'g')) AS space(digest)
  ) gap
  CROSS JOIN LATERAL ",
    pending!(concat!(
        of_this_job!(),
        " AND s.eval_config_digest > gap.low AND s.eval_config_digest < gap.high"
    )),
    " other)"
);

/// The stored standing of some applications of the job, for [`differences`].
const STANDINGS: &str = standing!(" AND s.application_id = ANY($14)");

/// Who the applications of a page are about, and where each stands in the pipeline.
const PAGE: &str = "\
SELECT a.id AS application_id, a.current_stage_id AS stage_id, c.id AS candidate_id,
  c.full_name, c.email, c.anonymized_at IS NOT NULL AS anonymized
FROM applications a
JOIN candidates c
  ON c.organization_id = a.organization_id AND c.business_unit_id = a.business_unit_id
  AND c.id = a.candidate_id
WHERE /*tenant*/a.organization_id = $1 AND a.business_unit_id = $2 AND a.id = ANY($3)";

/// Where a page of scored applications ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RankCursor {
    fit: i32,
    created: i64,
    application: Uuid,
}

impl RankCursor {
    #[must_use]
    pub fn encode(&self) -> String {
        let mut bytes = Vec::with_capacity(28);
        bytes.extend_from_slice(&self.fit.to_be_bytes());
        bytes.extend_from_slice(&self.created.to_be_bytes());
        bytes.extend_from_slice(self.application.as_bytes());
        URL_SAFE_NO_PAD.encode(bytes)
    }

    #[must_use]
    pub fn decode(text: &str) -> Option<Self> {
        let bytes = URL_SAFE_NO_PAD.decode(text).ok()?;
        let (fit, rest) = bytes.split_first_chunk::<4>()?;
        let (created, application) = rest.split_first_chunk::<8>()?;
        let created = i64::from_be_bytes(*created);
        Timestamp::from_microsecond(created).ok()?;
        Some(Self {
            fit: i32::from_be_bytes(*fit),
            created,
            application: Uuid::from_slice(application).ok()?,
        })
    }
}

/// What one page asks for.
#[derive(Debug, Clone, Copy)]
pub struct RankingQuery {
    /// Preview weights; `None` ranks by the stored scores.
    pub weights: Option<MatchWeights>,
    pub stage: Option<Uuid>,
    pub cursor: Option<RankCursor>,
    pub not_scored_cursor: Option<Uuid>,
    pub limit: u16,
}

/// Who an entry is about. Candidate PII, so there is no `Debug`.
#[derive(Clone)]
pub struct RankedCandidate {
    pub id: Uuid,
    pub full_name: Option<String>,
    pub email: Option<String>,
    pub anonymized: bool,
}

pub struct Ranked {
    pub application: Uuid,
    pub candidate: RankedCandidate,
    pub stage: Uuid,
    pub score_halves: u8,
    pub tier: FitTier,
}

pub struct Unscored {
    pub application: Uuid,
    pub candidate: RankedCandidate,
    pub stage: Uuid,
    pub reason: UnscoredReason,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnscoredReason {
    Standing(Reason),
    /// Only in a preview: none of the previewed weights is used by this row.
    NoActiveComponent,
}

pub struct Ranking {
    /// The settings ranked by: the stored ones, with the preview weights in a preview.
    pub settings: MatchSettings,
    pub items: Vec<Ranked>,
    pub not_scored: Vec<Unscored>,
    pub pending_count: u64,
    pub next_cursor: Option<RankCursor>,
    pub not_scored_next_cursor: Option<Uuid>,
}

/// What every statement over the stored rows binds.
struct Inputs {
    organization: Uuid,
    unit: Uuid,
    job: Uuid,
    now: f64,
    minimum_notice: i32,
    settings_version: i32,
    criteria_digest: Vec<u8>,
    spaces: Vec<String>,
    support: &'static str,
    no_criteria: bool,
    configuration: String,
    weights: Option<Vec<i32>>,
    stage: Option<Uuid>,
}

type Statement<'q> = sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments>;

impl Inputs {
    fn bind<'q>(&'q self, sql: &'q str) -> Statement<'q> {
        sqlx::query(sql)
            .bind(self.organization)
            .bind(self.unit)
            .bind(self.job)
            .bind(self.now)
            .bind(self.minimum_notice)
            .bind(self.settings_version)
            .bind(&self.criteria_digest)
            .bind(&self.spaces)
            .bind(self.support)
            .bind(self.no_criteria)
            .bind(&self.configuration)
            .bind(&self.weights)
            .bind(self.stage)
    }
}

/// The page of the job's ranking, or `None` when the unit holds no such job.
///
/// # Errors
///
/// The inner error is the rule of §6.6 the preview weights break against the job's settings.
pub async fn ranking(
    tx: &mut TenantTx,
    keys: &DigestKeys,
    support: &EmbeddingSupport,
    unit: BusinessUnitId,
    job: JobId,
    query: &RankingQuery,
    now: Timestamp,
) -> Result<Option<Result<Ranking, SettingsIssue>>, DbError> {
    let Some(facts) = read::jobs(tx, unit, &[job.as_uuid()])
        .await?
        .remove(&job.as_uuid())
    else {
        return Ok(None);
    };
    let mut settings = facts.settings;
    if let Some(weights) = query.weights {
        settings.weights = weights;
        if let Err(issue) = settings.validate() {
            return Ok(Some(Err(issue)));
        }
    }
    let inputs = inputs(tx, support, unit, job, &facts, query, now).await?;
    // Compiling these statements costs seconds on a large job and repays none of it, and which
    // index serves best depends on the values, so no plan is reused.
    for statement in [
        "SET LOCAL jit = off",
        "SET LOCAL plan_cache_mode = force_custom_plan",
    ] {
        sqlx::query(statement).execute(tx.conn()).await?;
    }
    let limit = usize::from(query.limit);

    let statement = if query.weights.is_some() {
        PREVIEW
    } else {
        STORED
    };
    let cursor = query.cursor;
    let mut rows = inputs
        .bind(&tenant_sql(statement))
        .bind(cursor.map(|c| c.fit))
        .bind(cursor.map(|c| c.created))
        .bind(cursor.map(|c| c.application))
        .bind(i64::from(query.limit) + 1)
        .fetch_all(tx.conn())
        .await?;
    let more = rows.len() > limit;
    rows.truncate(limit);
    let next_cursor = match rows.last().filter(|_| more) {
        Some(row) => Some(RankCursor {
            fit: row.try_get("fit")?,
            created: row.try_get("created_at")?,
            application: row.try_get("application_id")?,
        }),
        None => None,
    };

    let statement = if inputs.support == "configured" && !inputs.no_criteria {
        UNSCORED
    } else {
        UNSCORED_JOB
    };
    let mut unscored = inputs
        .bind(&tenant_sql(statement))
        .bind(query.not_scored_cursor)
        .bind(i64::from(query.limit) + 1)
        .fetch_all(tx.conn())
        .await?;
    let more = unscored.len() > limit;
    unscored.truncate(limit);
    let not_scored_next_cursor = match unscored.last().filter(|_| more) {
        Some(row) => Some(row.try_get("application_id")?),
        None => None,
    };

    let pending: i64 = inputs
        .bind(&tenant_sql(PENDING))
        .fetch_one(tx.conn())
        .await?
        .try_get(0)?;

    let mut ids = Vec::new();
    for row in rows.iter().chain(&unscored) {
        ids.push(row.try_get::<Uuid, _>("application_id")?);
    }
    let full = read::standings(tx, keys, support, unit, &ids, now).await?;
    let mut page = HashMap::new();
    for row in sqlx::query(&tenant_sql(PAGE))
        .bind(inputs.organization)
        .bind(inputs.unit)
        .bind(&ids)
        .fetch_all(tx.conn())
        .await?
    {
        page.insert(row.try_get::<Uuid, _>("application_id")?, row);
    }
    let entry = |application: Uuid| -> Result<(RankedCandidate, Uuid), DbError> {
        let found: &PgRow = page
            .get(&application)
            .ok_or_else(|| DbError::Query("a ranked application is gone".into()))?;
        Ok((
            RankedCandidate {
                id: found.try_get("candidate_id")?,
                full_name: found.try_get("full_name")?,
                email: found.try_get("email")?,
                anonymized: found.try_get("anonymized")?,
            },
            found.try_get("stage_id")?,
        ))
    };

    let stored_order = query.weights.is_none();
    let mut rejected = 0_usize;
    let mut items = Vec::new();
    for row in &rows {
        let application: Uuid = row.try_get("application_id")?;
        let score_halves = u8::try_from(row.try_get::<i32, _>("halves")?).unwrap_or_default();
        let holds = match full.get(&application) {
            Some(Standing::Scored {
                score_halves: evaluated,
                ..
            }) => !stored_order || *evaluated == score_halves,
            _ => false,
        };
        if !holds {
            rejected += 1;
            continue;
        }
        let (candidate, stage) = entry(application)?;
        items.push(Ranked {
            application,
            candidate,
            stage,
            score_halves,
            tier: tier_of(score_halves.saturating_mul(10)),
        });
    }
    let mut not_scored = Vec::new();
    for row in &unscored {
        let application: Uuid = row.try_get("application_id")?;
        let reason = reason(row.try_get("reason")?)?;
        let holds = match (full.get(&application), reason) {
            // The full rule has no answer about an anonymized candidate.
            (None, UnscoredReason::Standing(Reason::NoConsent)) => true,
            (Some(Standing::NotScored(found)), UnscoredReason::Standing(stored)) => {
                *found == stored
            }
            (Some(Standing::Scored { .. }), UnscoredReason::NoActiveComponent) => true,
            _ => false,
        };
        if !holds {
            rejected += 1;
            continue;
        }
        let (candidate, stage) = entry(application)?;
        not_scored.push(Unscored {
            application,
            candidate,
            stage,
            reason,
        });
    }
    if rejected > 0 {
        tracing::warn!(
            metric = "ranking_state_rows_rejected",
            count = rejected,
            "stored ranking rows failed the full rule"
        );
    }

    Ok(Some(Ok(Ranking {
        settings,
        items,
        not_scored,
        pending_count: u64::try_from(pending).unwrap_or_default(),
        next_cursor,
        not_scored_next_cursor,
    })))
}

fn reason(stored: &str) -> Result<UnscoredReason, DbError> {
    Ok(UnscoredReason::Standing(match stored {
        "no_consent" => Reason::NoConsent,
        "no_resume" => Reason::NoResume,
        "parse_failed" => Reason::ParseFailed,
        "no_criteria" => Reason::NoCriteria,
        "ai_not_configured" => Reason::AiNotConfigured,
        "capability_unsupported" => Reason::CapabilityUnsupported,
        "evaluation_failed" => Reason::EvaluationFailed,
        "no_active_component" => return Ok(UnscoredReason::NoActiveComponent),
        _ => return Err(DbError::Query("a ranking reason is not known".into())),
    }))
}

async fn inputs(
    tx: &mut TenantTx,
    support: &EmbeddingSupport,
    unit: BusinessUnitId,
    job: JobId,
    facts: &JobFacts,
    query: &RankingQuery,
    now: Timestamp,
) -> Result<Inputs, DbError> {
    let organization = tx.organization_id();
    let minimum_notice: i32 = sqlx::query_scalar(&tenant_sql(MINIMUM_NOTICE))
        .bind(organization.as_uuid())
        .bind(unit.as_uuid())
        .fetch_one(tx.conn())
        .await?;

    let (mut spaces, mut configuration) = (Vec::new(), String::new());
    if let EmbeddingSupport::Configured(configured) | EmbeddingSupport::Unusable(configured) =
        support
    {
        configuration = configured.digest(0);
        for row in sqlx::query(&tenant_sql(SPACES))
            .bind(organization.as_uuid())
            .bind(unit.as_uuid())
            .bind(job.as_uuid())
            .fetch_all(tx.conn())
            .await?
        {
            let stored: String = row.try_get("config_digest")?;
            let dimensions = usize::try_from(row.try_get::<i32, _>("dimensions")?).ok();
            if dimensions.is_some_and(|d| configured.digest(d) == stored) {
                spaces.push(stored);
            }
        }
    }

    Ok(Inputs {
        organization: organization.as_uuid(),
        unit: unit.as_uuid(),
        job: job.as_uuid(),
        now: now.as_microsecond() as f64,
        minimum_notice,
        settings_version: facts.settings_version,
        criteria_digest: facts.criteria_digest.to_vec(),
        spaces,
        support: match support {
            EmbeddingSupport::Configured(_) => "configured",
            EmbeddingSupport::Unusable(_) => "unusable",
            EmbeddingSupport::NotConfigured => "not_configured",
            EmbeddingSupport::Unsupported => "unsupported",
        },
        no_criteria: facts.criteria.is_empty(),
        configuration,
        weights: query.weights.map(|w| {
            [w.overall_skill, w.recent_skill, w.seniority]
                .map(i32::from)
                .to_vec()
        }),
        stage: query.stage,
    })
}

/// Computes the stored rows of the candidate again, for a change no trigger sees.
pub(crate) async fn refresh(tx: &mut TenantTx, candidate: Uuid) -> Result<(), DbError> {
    sqlx::query("SELECT veytor_refresh_ranking_states($1, ARRAY[$2])")
        .bind(tx.organization_id().as_uuid())
        .bind(candidate)
        .execute(tx.conn())
        .await?;
    Ok(())
}

/// The scored applications of `$3` whose stored copy of a value differs from its source.
const MISCOPIED: &str = "\
SELECT s.application_id
FROM application_ranking_states s
JOIN applications a
  ON a.organization_id = s.organization_id AND a.id = s.application_id
LEFT JOIN application_fit_evaluations e
  ON e.organization_id = s.organization_id AND e.business_unit_id = s.business_unit_id
  AND e.application_id = s.application_id
WHERE /*tenant*/s.organization_id = $1 AND s.business_unit_id = $2 AND s.application_id = ANY($3)
  AND ROW(s.overall_skill_sim, s.recent_skill_sim, s.seniority_fit, s.fit_raw, s.score_halves,
          s.application_created_at)
      IS DISTINCT FROM
      ROW(e.overall_skill_sim, e.recent_skill_sim, e.seniority_fit, e.fit_raw, e.score_halves,
          a.created_at)";

/// What a comparison of a job's stored rows with the full rule found.
#[derive(Debug, Default)]
pub struct Comparison {
    /// The applications whose stored row does not answer as the full rule does.
    pub different: Vec<Uuid>,
    /// How many applications the full rule says are scored.
    pub scored: usize,
}

/// Compares every stored row of the job with the full rule (ADR 0016 A11): the reason, and for a
/// scored application every copied value. It reads the whole job, so only a check calls it: the tests and the volume run.
pub async fn differences(
    tx: &mut TenantTx,
    keys: &DigestKeys,
    support: &EmbeddingSupport,
    unit: BusinessUnitId,
    job: JobId,
    now: Timestamp,
) -> Result<Comparison, DbError> {
    let Some(facts) = read::jobs(tx, unit, &[job.as_uuid()])
        .await?
        .remove(&job.as_uuid())
    else {
        return Ok(Comparison::default());
    };
    let query = RankingQuery {
        weights: None,
        stage: None,
        cursor: None,
        not_scored_cursor: None,
        limit: 1,
    };
    let inputs = inputs(tx, support, unit, job, &facts, &query, now).await?;
    let applications: Vec<Uuid> = sqlx::query_scalar(&tenant_sql(
        "SELECT id FROM applications
         WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3
         ORDER BY id",
    ))
    .bind(inputs.organization)
    .bind(inputs.unit)
    .bind(inputs.job)
    .fetch_all(tx.conn())
    .await?;
    let mut compared = Comparison::default();
    for batch in applications.chunks(1000) {
        let full = read::standings(tx, keys, support, unit, batch, now).await?;
        let mut stored = HashMap::new();
        for row in inputs
            .bind(&tenant_sql(STANDINGS))
            .bind(batch)
            .fetch_all(tx.conn())
            .await?
        {
            stored.insert(
                row.try_get::<Uuid, _>("application_id")?,
                row.try_get::<Option<String>, _>("unscored")?,
            );
        }
        let miscopied: HashSet<Uuid> = sqlx::query_scalar(&tenant_sql(MISCOPIED))
            .bind(inputs.organization)
            .bind(inputs.unit)
            .bind(batch)
            .fetch_all(tx.conn())
            .await?
            .into_iter()
            .collect();
        for application in batch {
            let scored = matches!(full.get(application), Some(Standing::Scored { .. }));
            compared.scored += usize::from(scored);
            let expected = match full.get(application) {
                Some(Standing::Scored { .. }) => None,
                Some(Standing::Pending(reason) | Standing::NotScored(reason)) => Some(*reason),
                None => Some(Reason::NoConsent),
            };
            let found = stored.get(application).map(|unscored| match unscored {
                None => Ok(None),
                Some(text) => match text.as_str() {
                    "parse_pending" => Ok(Some(Reason::ParsePending)),
                    "stale" => Ok(Some(Reason::Stale)),
                    other => reason(other).map(|reason| match reason {
                        UnscoredReason::Standing(reason) => Some(reason),
                        UnscoredReason::NoActiveComponent => None,
                    }),
                },
            });
            if found.transpose()? != Some(expected) || (scored && miscopied.contains(application)) {
                compared.different.push(*application);
            }
        }
    }
    Ok(compared)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cursor_returns_as_it_was_written() {
        let cursor = RankCursor {
            fit: 734,
            created: 1_796_000_000_123_456,
            application: Uuid::from_u128(7),
        };
        assert_eq!(RankCursor::decode(&cursor.encode()), Some(cursor));
        for text in ["", "AAAA", "not base64!"] {
            assert_eq!(RankCursor::decode(text), None, "{text}");
        }
    }

    #[test]
    fn no_ranking_statement_skips_rows_by_count() {
        for statement in [PREVIEW, STORED, UNSCORED_JOB, UNSCORED, PENDING] {
            assert!(!statement.to_uppercase().contains("OFFSET"));
        }
    }
}
