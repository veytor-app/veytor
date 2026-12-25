//! The ranked list of a job and its live preview (resume matching spec §§6.8, 7.6). It stores
//! nothing. One common table expression decides what an application of the job stands at, by the
//! rule of [`super::read`]. The scored rows of a page are read in batches, so their cost follows the
//! page. The pending count and a preview read it over the whole job, and so does the `not_scored`
//! list when fewer of its applications than a page holds exist. The resume address check of every
//! ranking request also reads the whole job.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jiff::Timestamp;
use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use super::read::{self, JobFacts, Reason};
use super::score::tier_of;
use super::settings::SettingsIssue;
use super::{FitTier, MatchSettings, MatchWeights};
use crate::ai::EmbeddingSupport;
use crate::candidates::identity::DigestKeys;
use crate::db::DbError;
use crate::ids::{BusinessUnitId, JobId};
use crate::repo::tenant_sql;
use crate::resumes::location::under_current_key;
use crate::tenancy::TenantTx;

/// The documents whose eligibility depends on an address the candidate may no longer hold.
const ADDRESSED: &str = "\
SELECT d.id, d.channel, d.sender_key_digest, s.contact_key_kind, s.contact_key_digest,
  c.email, c.phone
FROM applications a
JOIN candidates c
  ON c.organization_id = a.organization_id AND c.business_unit_id = a.business_unit_id
  AND c.id = a.candidate_id
JOIN candidate_documents d
  ON d.organization_id = a.organization_id AND d.business_unit_id = a.business_unit_id
  AND d.candidate_id = a.candidate_id
  AND (d.application_id = a.id OR d.id = a.resume_document_id)
  AND d.kind = 'resume' AND d.review_status = 'accepted'
  AND d.channel IN ('fast_apply', 'inbound_email')
LEFT JOIN application_submissions s
  ON s.organization_id = d.organization_id AND s.business_unit_id = d.business_unit_id
  AND s.document_id = d.id
WHERE /*tenant*/a.organization_id = $1 AND a.business_unit_id = $2 AND a.job_id = $3";

/// The distinct embedding spaces of the job's criterion vectors.
const SPACES: &str = "\
SELECT DISTINCT config_digest, dimensions FROM job_criterion_embeddings
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3";

/// `ranked`: each application of the job with its `reason` (null when its score is current and
/// some component is used), and its `fit` under the stored or the previewed weights. The
/// document, parse, grant and currentness rules are those of [`super::read`].
///
/// `$4` now in microseconds, `$5` the documents under a previous address, `$6` to `$8` the
/// settings version, criteria digest and embedding spaces a current score has, `$9` the
/// embedding support, `$10` whether the job has no criteria, `$11` the configuration's digest,
/// `$12` the preview weights.
macro_rules! ranked {
    () => {
        "\
WITH standing AS (
  SELECT a.id AS application_id, a.candidate_id, a.current_stage_id AS stage_id, a.created_at,
    e.overall_skill_sim, e.recent_skill_sim, e.seniority_fit, e.fit_raw, e.score_halves,
    CASE
      WHEN $9 = 'configured' AND g.id IS NOT NULL AND p.status = 'succeeded'
        AND p.consent_grant_id = g.id AND e.resume_parse_id = p.id AND e.consent_grant_id = g.id
        AND e.settings_version = $6 AND e.criteria_digest = $7 AND e.config_digest = ANY($8)
        THEN NULL
      WHEN g.id IS NULL THEN 'no_consent'
      WHEN d.id IS NULL THEN 'no_resume'
      WHEN p.status = 'failed' THEN 'parse_failed'
      WHEN $10 THEN 'no_criteria'
      WHEN p.status IS DISTINCT FROM 'succeeded' OR p.consent_grant_id IS DISTINCT FROM g.id
        THEN CASE WHEN e.id IS NULL THEN 'parse_pending' ELSE 'stale' END
      WHEN $9 = 'not_configured' THEN 'ai_not_configured'
      WHEN $9 = 'unsupported' THEN 'capability_unsupported'
      WHEN EXISTS (
        SELECT 1 FROM audit_logs l
        WHERE l.organization_id = a.organization_id AND l.business_unit_id = a.business_unit_id
          AND l.subject ->> 'kind' = 'candidate' AND l.subject ->> 'id' = a.candidate_id::text
          AND l.action = 'ai.failed_after_call' AND l.details ->> 'application_id' = a.id::text
          AND l.details ->> 'inputs' = encode(sha256(
                convert_to('talvoro.fit-inputs.v1', 'UTF8') || '\\x00'::bytea || uuid_send(p.id)
                || uuid_send(g.id) || int4send($6) || $7 || convert_to($11, 'UTF8')), 'hex'))
        THEN 'evaluation_failed'
      ELSE 'stale'
    END AS unscored
  FROM applications a
  JOIN candidates c
    ON c.organization_id = a.organization_id AND c.business_unit_id = a.business_unit_id
    AND c.id = a.candidate_id
  LEFT JOIN LATERAL (
    SELECT g.id FROM privacy_consents g
    WHERE g.organization_id = a.organization_id AND g.business_unit_id = a.business_unit_id
      AND g.candidate_id = a.candidate_id AND c.anonymized_at IS NULL
      AND g.purpose = 'ai_scoring' AND g.action = 'granted'
      AND talvoro_consent_active(g.organization_id, g.business_unit_id, g.candidate_id,
            g.purpose, g.id, to_timestamp($4::float8 / 1000000))
    LIMIT 1) g ON true
  LEFT JOIN LATERAL (
    SELECT d.id FROM candidate_documents d
    LEFT JOIN application_submissions s
      ON s.organization_id = d.organization_id AND s.business_unit_id = d.business_unit_id
      AND s.document_id = d.id
    WHERE d.organization_id = a.organization_id AND d.business_unit_id = a.business_unit_id
      AND d.candidate_id = a.candidate_id
      AND (d.application_id = a.id OR d.id = a.resume_document_id)
      AND d.kind = 'resume' AND d.review_status = 'accepted'
      AND (d.channel <> 'fast_apply' OR s.confirmed_at IS NOT NULL)
      AND d.id <> ALL($5)
    ORDER BY (d.id = a.resume_document_id) IS TRUE DESC, d.created_at DESC, d.id DESC
    LIMIT 1) d ON true
  LEFT JOIN LATERAL (
    SELECT p.id, p.status, p.consent_grant_id FROM resume_parses p
    WHERE p.organization_id = a.organization_id AND p.business_unit_id = a.business_unit_id
      AND p.document_id = d.id
    ORDER BY (p.status = 'succeeded') DESC, p.created_at DESC, p.id DESC
    LIMIT 1) p ON true
  LEFT JOIN application_fit_evaluations e
    ON e.organization_id = a.organization_id AND e.business_unit_id = a.business_unit_id
    AND e.application_id = a.id
  WHERE /*tenant*/a.organization_id = $1 AND a.business_unit_id = $2 AND a.job_id = $3"
    };
}

/// `ranked!()` over the whole job, or, with a filter, over one batch of its applications.
macro_rules! ranked_over {
    ($filter:literal) => {
        concat!(
            ranked!(),
            $filter,
            "
), weighted AS (
  SELECT s.*,
    CASE WHEN s.unscored IS NULL AND $12::int[] IS NOT NULL THEN
      ($12::int[])[1] + ($12::int[])[2]
        + CASE WHEN s.seniority_fit IS NULL THEN 0 ELSE ($12::int[])[3] END
    END AS total
  FROM standing s
), ranked AS (
  SELECT application_id, candidate_id, stage_id, created_at,
    CASE WHEN total = 0 THEN 'no_active_component' ELSE unscored END AS reason,
    CASE
      WHEN unscored IS NOT NULL OR total = 0 THEN NULL
      WHEN total IS NULL THEN fit_raw
      ELSE (2 * (($12::int[])[1] * overall_skill_sim + ($12::int[])[2] * recent_skill_sim
            + ($12::int[])[3] * coalesce(seniority_fit, 0)) + total) / (2 * total)
    END AS fit,
    score_halves
  FROM weighted
)
"
        )
    };
}

/// A preview's page: every current score is weighed again before the page is cut.
const PREVIEW: &str = concat!(
    ranked_over!(""),
    "SELECT application_id, candidate_id, stage_id,
  (extract(epoch FROM created_at) * 1000000)::bigint AS created_at, fit,
  (fit * 20 + 1000) / 2000 AS halves
FROM ranked
WHERE reason IS NULL AND ($13::uuid IS NULL OR stage_id = $13)
  AND ($14::int IS NULL OR fit < $14
       OR (fit = $14 AND (created_at, application_id) >
                         (to_timestamp(0) + $15::bigint * interval '1 microsecond', $16::uuid)))
ORDER BY fit DESC, created_at, application_id
LIMIT $17"
);

/// The next evaluations in the stored order that may be current, read from the ranking index.
const STORED_KEYS: &str = "\
SELECT e.application_id, e.fit_raw,
  (extract(epoch FROM e.application_created_at) * 1000000)::bigint AS created_at
FROM application_fit_evaluations e
WHERE /*tenant*/e.organization_id = $1 AND e.business_unit_id = $2 AND e.job_id = $3
  AND e.settings_version = $4 AND e.criteria_digest = $5 AND e.config_digest = ANY($6)
  AND ($7::uuid IS NULL OR EXISTS (
    SELECT 1 FROM applications a
    WHERE a.organization_id = e.organization_id AND a.business_unit_id = e.business_unit_id
      AND a.id = e.application_id AND a.current_stage_id = $7))
  AND e.fit_raw <= coalesce($8::int, 2147483647)
  AND ($8::int IS NULL OR e.fit_raw < $8
       OR (e.application_created_at, e.application_id) >
          (to_timestamp(0) + $9::bigint * interval '1 microsecond', $10::uuid))
ORDER BY e.fit_raw DESC, e.application_created_at, e.application_id
LIMIT $11";

/// Of one batch of [`STORED_KEYS`], the rows whose score is current.
const STORED: &str = concat!(
    ranked_over!(" AND a.id = ANY($14)"),
    "SELECT application_id, candidate_id, stage_id,
  (extract(epoch FROM created_at) * 1000000)::bigint AS created_at, fit, score_halves AS halves
FROM ranked
WHERE reason IS NULL AND ($13::uuid IS NULL OR stage_id = $13)
ORDER BY fit DESC, created_at, application_id"
);

/// The job's next applications by identifier.
const APPLICATION_KEYS: &str = "\
SELECT id FROM applications
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3
  AND ($4::uuid IS NULL OR current_stage_id = $4) AND ($5::uuid IS NULL OR id > $5)
ORDER BY id LIMIT $6";

/// Of one batch of [`APPLICATION_KEYS`], the rows listed as not scored.
const UNSCORED: &str = concat!(
    ranked_over!(" AND a.id = ANY($14)"),
    "SELECT application_id, candidate_id, stage_id, reason
FROM ranked
WHERE reason NOT IN ('parse_pending', 'stale') AND ($13::uuid IS NULL OR stage_id = $13)
ORDER BY application_id"
);

const PENDING: &str = concat!(
    ranked_over!(""),
    "SELECT count(*) FROM ranked
WHERE reason IN ('parse_pending', 'stale') AND ($13::uuid IS NULL OR stage_id = $13)"
);

/// The most applications one batch of a page reads.
const BATCH_MAX: i64 = 5_000;

const CANDIDATES: &str = "\
SELECT id, full_name, email, anonymized_at IS NOT NULL AS anonymized FROM candidates
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = ANY($3)";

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

/// What every statement over `ranked` binds.
struct Inputs {
    organization: Uuid,
    unit: Uuid,
    job: Uuid,
    now: f64,
    previous: Vec<Uuid>,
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
            .bind(&self.previous)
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
    let inputs = inputs(tx, keys, support, unit, job, &facts, query, now).await?;
    // Compiling these statements costs seconds on a large job and repays none of it.
    sqlx::query("SET LOCAL jit = off")
        .execute(tx.conn())
        .await?;
    let limit = usize::from(query.limit);

    let mut rows = match query.weights {
        Some(_) => preview_page(tx, &inputs, query).await?,
        None => stored_page(tx, &inputs, query).await?,
    };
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

    let mut unscored = unscored_page(tx, &inputs, query).await?;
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
        ids.push(row.try_get::<Uuid, _>("candidate_id")?);
    }
    let candidates = sqlx::query(&tenant_sql(CANDIDATES))
        .bind(inputs.organization)
        .bind(inputs.unit)
        .bind(&ids)
        .fetch_all(tx.conn())
        .await?;
    let candidate = |row: &PgRow| -> Result<RankedCandidate, DbError> {
        let id: Uuid = row.try_get("candidate_id")?;
        for found in &candidates {
            if found.try_get::<Uuid, _>("id")? == id {
                return Ok(RankedCandidate {
                    id,
                    full_name: found.try_get("full_name")?,
                    email: found.try_get("email")?,
                    anonymized: found.try_get("anonymized")?,
                });
            }
        }
        Err(DbError::Query("a ranked candidate is gone".into()))
    };

    let items = rows
        .iter()
        .map(|row| {
            let score_halves = u8::try_from(row.try_get::<i32, _>("halves")?).unwrap_or_default();
            Ok(Ranked {
                application: row.try_get("application_id")?,
                candidate: candidate(row)?,
                stage: row.try_get("stage_id")?,
                score_halves,
                tier: tier_of(score_halves.saturating_mul(10)),
            })
        })
        .collect::<Result<_, DbError>>()?;
    let not_scored = unscored
        .iter()
        .map(|row| {
            Ok(Unscored {
                application: row.try_get("application_id")?,
                candidate: candidate(row)?,
                stage: row.try_get("stage_id")?,
                reason: reason(row.try_get("reason")?)?,
            })
        })
        .collect::<Result<_, DbError>>()?;

    Ok(Some(Ok(Ranking {
        settings,
        items,
        not_scored,
        pending_count: u64::try_from(pending).unwrap_or_default(),
        next_cursor,
        not_scored_next_cursor,
    })))
}

/// One row more than the page of a preview, so the caller sees whether another follows.
async fn preview_page(
    tx: &mut TenantTx,
    inputs: &Inputs,
    query: &RankingQuery,
) -> Result<Vec<PgRow>, DbError> {
    let cursor = query.cursor;
    Ok(inputs
        .bind(&tenant_sql(PREVIEW))
        .bind(cursor.map(|c| c.fit))
        .bind(cursor.map(|c| c.created))
        .bind(cursor.map(|c| c.application))
        .bind(i64::from(query.limit) + 1)
        .fetch_all(tx.conn())
        .await?)
}

/// As [`preview_page`], in the stored order: the ranking index is read in batches until the page
/// is full, so that the cost follows the page and not the job.
async fn stored_page(
    tx: &mut TenantTx,
    inputs: &Inputs,
    query: &RankingQuery,
) -> Result<Vec<PgRow>, DbError> {
    let wanted = usize::from(query.limit) + 1;
    let mut after = query.cursor.map(|c| (c.fit, c.created, c.application));
    let mut batch = i64::from(query.limit) + 1;
    let mut found = Vec::new();
    loop {
        let keys = sqlx::query(&tenant_sql(STORED_KEYS))
            .bind(inputs.organization)
            .bind(inputs.unit)
            .bind(inputs.job)
            .bind(inputs.settings_version)
            .bind(&inputs.criteria_digest)
            .bind(&inputs.spaces)
            .bind(inputs.stage)
            .bind(after.map(|a| a.0))
            .bind(after.map(|a| a.1))
            .bind(after.map(|a| a.2))
            .bind(batch)
            .fetch_all(tx.conn())
            .await?;
        let Some(last) = keys.last() else {
            return Ok(found);
        };
        after = Some((
            last.try_get("fit_raw")?,
            last.try_get("created_at")?,
            last.try_get("application_id")?,
        ));
        let ids = keys
            .iter()
            .map(|row| row.try_get("application_id"))
            .collect::<Result<Vec<Uuid>, _>>()?;
        found.extend(
            inputs
                .bind(&tenant_sql(STORED))
                .bind(&ids)
                .fetch_all(tx.conn())
                .await?,
        );
        if found.len() >= wanted || i64::try_from(keys.len()).unwrap_or(batch) < batch {
            found.truncate(wanted);
            return Ok(found);
        }
        batch = (batch * 4).min(BATCH_MAX);
    }
}

/// One row more than the page of applications that are not scored, in batches like
/// [`stored_page`].
async fn unscored_page(
    tx: &mut TenantTx,
    inputs: &Inputs,
    query: &RankingQuery,
) -> Result<Vec<PgRow>, DbError> {
    let wanted = usize::from(query.limit) + 1;
    let mut after = query.not_scored_cursor;
    let mut batch = i64::from(query.limit) + 1;
    let mut found = Vec::new();
    loop {
        let ids: Vec<Uuid> = sqlx::query(&tenant_sql(APPLICATION_KEYS))
            .bind(inputs.organization)
            .bind(inputs.unit)
            .bind(inputs.job)
            .bind(inputs.stage)
            .bind(after)
            .bind(batch)
            .fetch_all(tx.conn())
            .await?
            .iter()
            .map(|row| row.try_get("id"))
            .collect::<Result<_, _>>()?;
        let Some(last) = ids.last().copied() else {
            return Ok(found);
        };
        after = Some(last);
        found.extend(
            inputs
                .bind(&tenant_sql(UNSCORED))
                .bind(&ids)
                .fetch_all(tx.conn())
                .await?,
        );
        if found.len() >= wanted || i64::try_from(ids.len()).unwrap_or(batch) < batch {
            found.truncate(wanted);
            return Ok(found);
        }
        batch = (batch * 4).min(BATCH_MAX);
    }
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

#[expect(
    clippy::too_many_arguments,
    reason = "the arguments of `ranking` and the job it read"
)]
async fn inputs(
    tx: &mut TenantTx,
    keys: &DigestKeys,
    support: &EmbeddingSupport,
    unit: BusinessUnitId,
    job: JobId,
    facts: &JobFacts,
    query: &RankingQuery,
    now: Timestamp,
) -> Result<Inputs, DbError> {
    let organization = tx.organization_id();
    let mut previous = Vec::new();
    for row in sqlx::query(&tenant_sql(ADDRESSED))
        .bind(organization.as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .fetch_all(tx.conn())
        .await?
    {
        // An unconfirmed Fast Apply document has no key yet and is excluded by the query.
        if row.try_get::<&str, _>("channel")? == "fast_apply"
            && row
                .try_get::<Option<&str>, _>("contact_key_kind")?
                .is_none()
        {
            continue;
        }
        let email: Option<String> = row.try_get("email")?;
        let phone: Option<String> = row.try_get("phone")?;
        if !under_current_key(keys, organization, email.as_deref(), phone.as_deref(), &row)? {
            previous.push(row.try_get("id")?);
        }
    }

    let (mut spaces, mut configuration) = (Vec::new(), String::new());
    if let EmbeddingSupport::Configured(configured) = support {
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
        previous,
        settings_version: facts.settings_version,
        criteria_digest: facts.criteria_digest.to_vec(),
        spaces,
        support: match support {
            EmbeddingSupport::Configured(_) => "configured",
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
        for statement in [
            PREVIEW,
            STORED_KEYS,
            STORED,
            APPLICATION_KEYS,
            UNSCORED,
            PENDING,
        ] {
            assert!(!statement.to_uppercase().contains("OFFSET"));
        }
    }
}
