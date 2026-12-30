//! What staff do with a job's suggestions (talent pool search spec §§6.7 and 7.5): list them,
//! read what an add would do, add the person to the pipeline, or dismiss them. Every decision
//! locks the candidate, then the job, then the suggestion.

use std::collections::{HashMap, HashSet};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jiff::Timestamp;
use sha2::{Digest as _, Sha256};
use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;

use crate::country_packs::Purpose;
use crate::db::DbError;
use crate::ids::{
    ApplicationId, BusinessUnitId, CandidateId, JobId, RediscoverySuggestionId, UserId,
};
use crate::jobs::accepts_applications;
use crate::pipeline::applications::{self, ApplicationError, Dispatch, Intake};
use crate::pipeline::automations::{StageEntryDispatch, default_stage_label};
use crate::pipeline::stages::Automation;
use crate::privacy::ai_audit::canonical_inputs;
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject, TraceId};
use crate::privacy::guard::active_grants;
use crate::repo::candidates::{Candidate, CreatedBy};
use crate::repo::jobs::Job;
use crate::repo::{self, tenant_sql};
use crate::tenancy::TenantTx;

use super::super::page::{Contact, StoredJustification, in_pool};
use super::job_query;

const SOURCE: &str = "talent_rediscovery";
/// The order of the grants in every check here.
const PURPOSES: [Purpose; 2] = [Purpose::TalentPool, Purpose::AiScoring];

#[derive(Debug, thiserror::Error)]
pub enum StaffError {
    /// Also a suggestion whose consents are no longer those it was made under.
    #[error("rediscovery suggestion not found")]
    NotFound,
    #[error("candidate anonymized")]
    Anonymized,
    #[error("the suggestion is not open to a decision")]
    Conflict,
    #[error("a consent is required")]
    ConsentRequired(Purpose),
    #[error("the add plan changed")]
    PlanChanged(Box<AddPlan>),
    #[error(transparent)]
    Intake(#[from] ApplicationError),
    #[error(transparent)]
    Database(#[from] DbError),
}

impl From<sqlx::Error> for StaffError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error.into())
    }
}

/// The job's latest run, as stored.
pub struct ListedRun {
    pub id: Uuid,
    pub trigger: String,
    pub status: String,
    pub semantic: Option<String>,
    pub failure_code: Option<String>,
    pub created_at: Timestamp,
    pub completed_at: Option<Timestamp>,
}

/// Candidate PII, so it has no `Debug`.
pub struct ListedSuggestion {
    pub id: RediscoverySuggestionId,
    pub job_id: JobId,
    pub candidate_id: CandidateId,
    /// The position in the listed suggestions, never the stored rank.
    pub rank: u32,
    pub contact: Contact,
    pub justification: StoredJustification,
    pub created_at: Timestamp,
}

pub struct Rediscovery {
    pub run: Option<ListedRun>,
    pub suggestions: Vec<ListedSuggestion>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanOutcome {
    Runs,
    UnavailableNoEmail,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanAutomation {
    pub id: Uuid,
    /// `send_candidate_email` or `notify_users`.
    pub kind: &'static str,
    pub outcome: PlanOutcome,
}

/// What an add would do now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddPlan {
    pub stage_id: Uuid,
    pub stage_name: String,
    pub automations: Vec<PlanAutomation>,
    pub plan_token: String,
}

struct Suggestion {
    id: RediscoverySuggestionId,
    job: JobId,
    candidate: CandidateId,
    run: Uuid,
    rank: i32,
    suggested: bool,
    /// `[talent_pool, ai_scoring]`, as in [`PURPOSES`].
    grants: [Uuid; 2],
    justification: String,
    created_at: Timestamp,
}

macro_rules! columns {
    () => {
        "id, job_id, candidate_id, run_id, rank, status, talent_pool_grant_id,
         ai_scoring_grant_id, justification::text AS justification,
         (extract(epoch FROM created_at) * 1000000)::bigint AS created_at"
    };
}

const FIND: &str = concat!(
    "SELECT ",
    columns!(),
    " FROM rediscovery_suggestions
     WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3"
);
const FIND_LOCKED: &str = concat!(
    "SELECT ",
    columns!(),
    " FROM rediscovery_suggestions
     WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
     FOR UPDATE"
);
/// The suggestions of a run that are still open and whose candidate has not applied.
const SUGGESTED: &str = concat!(
    "SELECT ",
    columns!(),
    " FROM rediscovery_suggestions AS s
     WHERE /*tenant*/s.organization_id = $1 AND s.business_unit_id = $2 AND s.job_id = $3
       AND s.run_id = $4 AND s.status = 'suggested'
       AND NOT EXISTS (SELECT 1 FROM applications a
           WHERE /*tenant*/a.organization_id = $1 AND a.business_unit_id = $2
             AND a.job_id = $3 AND a.candidate_id = s.candidate_id)
     ORDER BY s.rank"
);

fn micros(value: i64) -> Result<Timestamp, DbError> {
    Timestamp::from_microsecond(value).map_err(|error| DbError::Query(Box::new(error)))
}

fn suggestion(row: &PgRow) -> Result<Suggestion, DbError> {
    Ok(Suggestion {
        id: RediscoverySuggestionId::from_uuid(row.try_get("id")?),
        job: JobId::from_uuid(row.try_get("job_id")?),
        candidate: CandidateId::from_uuid(row.try_get("candidate_id")?),
        run: row.try_get("run_id")?,
        rank: row.try_get("rank")?,
        suggested: row.try_get::<&str, _>("status")? == "suggested",
        grants: [
            row.try_get("talent_pool_grant_id")?,
            row.try_get("ai_scoring_grant_id")?,
        ],
        justification: row.try_get("justification")?,
        created_at: micros(row.try_get("created_at")?)?,
    })
}

async fn find(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: RediscoverySuggestionId,
    lock: bool,
) -> Result<Suggestion, StaffError> {
    let statement = if lock { FIND_LOCKED } else { FIND };
    let row = sqlx::query(&tenant_sql(statement))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(tx.conn())
        .await?
        .ok_or(StaffError::NotFound)?;
    Ok(suggestion(&row)?)
}

/// The job's current run: its latest one made for the criteria and the query it has now.
async fn current_run(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: &Job,
) -> Result<Option<Uuid>, DbError> {
    let query = job_query(tx, unit, job).await?;
    let (criteria, digest) = (query.criteria_digest, query.digest());
    Ok(sqlx::query_scalar(&tenant_sql(
        "SELECT id FROM talent_rediscovery_runs
         WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3
           AND criteria_digest = $4 AND query_digest = $5
         ORDER BY created_at DESC, id DESC
         LIMIT 1",
    ))
    .bind(tx.organization_id().as_uuid())
    .bind(unit.as_uuid())
    .bind(job.id.as_uuid())
    .bind(&criteria[..])
    .bind(&digest[..])
    .fetch_optional(tx.conn())
    .await?)
}

async fn suggested(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    run: Uuid,
) -> Result<Vec<Suggestion>, DbError> {
    let rows = sqlx::query(&tenant_sql(SUGGESTED))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .bind(run)
        .fetch_all(tx.conn())
        .await?;
    rows.iter().map(suggestion).collect()
}

fn listed(found: &Suggestion, rank: u32, candidate: &Candidate) -> ListedSuggestion {
    ListedSuggestion {
        id: found.id,
        job_id: found.job,
        candidate_id: found.candidate,
        rank,
        contact: Contact::of(candidate),
        // An unreadable justification shows nothing.
        justification: serde_json::from_str(&found.justification).unwrap_or_default(),
        created_at: found.created_at,
    }
}

async fn latest_run(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
) -> Result<Option<ListedRun>, DbError> {
    let Some(row) = sqlx::query(&tenant_sql(
        "SELECT id, trigger, status, semantic, failure_code,
             (extract(epoch FROM created_at) * 1000000)::bigint AS created_at,
             (extract(epoch FROM completed_at) * 1000000)::bigint AS completed_at
         FROM talent_rediscovery_runs
         WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND job_id = $3
         ORDER BY created_at DESC, id DESC
         LIMIT 1",
    ))
    .bind(tx.organization_id().as_uuid())
    .bind(unit.as_uuid())
    .bind(job.as_uuid())
    .fetch_optional(tx.conn())
    .await?
    else {
        return Ok(None);
    };
    Ok(Some(ListedRun {
        id: row.try_get("id")?,
        trigger: row.try_get("trigger")?,
        status: row.try_get("status")?,
        semantic: row.try_get("semantic")?,
        failure_code: row.try_get("failure_code")?,
        created_at: micros(row.try_get("created_at")?)?,
        completed_at: row
            .try_get::<Option<i64>, _>("completed_at")?
            .map(micros)
            .transpose()?,
    }))
}

/// The job's latest run and the suggestions of its current run that may be shown: still
/// `suggested`, both consents still the ones they were made under, and no application to the job.
pub async fn list(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    now: Timestamp,
) -> Result<Rediscovery, StaffError> {
    let row = repo::jobs::get(tx, unit, job)
        .await?
        .ok_or(StaffError::NotFound)?;
    let run = latest_run(tx, unit, job).await?;
    let found = match current_run(tx, unit, &row).await? {
        Some(current) => suggested(tx, unit, job, current).await?,
        None => Vec::new(),
    };
    let built: Vec<(CandidateId, [Uuid; 2])> = found
        .iter()
        .map(|found| (found.candidate, found.grants))
        .collect();
    let shown = in_pool(tx, unit, &built, now).await?;
    let ids: Vec<Uuid> = shown.keys().map(|id| id.as_uuid()).collect();
    let candidates: HashMap<CandidateId, Candidate> = repo::candidates::get_many(tx, unit, &ids)
        .await?
        .into_iter()
        .map(|candidate| (candidate.id, candidate))
        .collect();
    let suggestions = (1..)
        .zip(
            found
                .iter()
                .filter_map(|found| Some((found, candidates.get(&found.candidate)?))),
        )
        .map(|(rank, (found, candidate))| listed(found, rank, candidate))
        .collect();
    Ok(Rediscovery { run, suggestions })
}

/// The active grant of each of [`PURPOSES`], read without a lock.
async fn grants_of(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    now: Timestamp,
) -> Result<[Option<Uuid>; 2], DbError> {
    let found = active_grants(tx, unit, &[candidate], &PURPOSES, now).await?;
    let mut grants = [None; 2];
    for (slot, grant) in grants.iter_mut().zip(found.into_values().flatten()) {
        *slot = grant.map(|id| id.as_uuid());
    }
    Ok(grants)
}

/// The stale suggestion of the list, add-plan and dismiss: it does not exist.
async fn require_stored_grants(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    found: &Suggestion,
    now: Timestamp,
) -> Result<(), StaffError> {
    if grants_of(tx, unit, found.candidate, now).await? != found.grants.map(Some) {
        return Err(StaffError::NotFound);
    }
    Ok(())
}

/// What an add asks of the consents, and says which one is missing.
async fn require_add_consents(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    found: &Suggestion,
    now: Timestamp,
) -> Result<(), StaffError> {
    let [pool, scoring] = grants_of(tx, unit, found.candidate, now).await?;
    if pool.is_none() {
        return Err(StaffError::ConsentRequired(Purpose::TalentPool));
    }
    if [pool, scoring] != found.grants.map(Some) {
        return Err(StaffError::ConsentRequired(Purpose::AiScoring));
    }
    Ok(())
}

/// Locks the job and then the suggestion, whose candidate the caller holds `FOR UPDATE`, and
/// answers the job when the suggestion is still open to a decision.
async fn lock_decision(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    found: &Suggestion,
) -> Result<Job, StaffError> {
    let job = repo::jobs::get_for_share(tx, unit, found.job)
        .await?
        .ok_or(StaffError::NotFound)?;
    let locked = find(tx, unit, found.id, true).await?;
    if !locked.suggested || current_run(tx, unit, &job).await? != Some(locked.run) {
        return Err(StaffError::Conflict);
    }
    Ok(job)
}

async fn lock_candidate(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
) -> Result<Candidate, StaffError> {
    repo::candidates::get_for_update(tx, unit, candidate)
        .await?
        .ok_or(StaffError::NotFound)
}

/// The plan of an add under the locks the caller holds. The token binds the suggestion, the actor
/// and what the plan shows; it holds no email and no other key.
async fn plan(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: &Job,
    candidate: &Candidate,
    suggestion: RediscoverySuggestionId,
    actor: UserId,
) -> Result<AddPlan, StaffError> {
    if !accepts_applications(job) {
        return Err(ApplicationError::JobState(job.status).into());
    }
    let stage_id = repo::applications::first_active_stage(tx, unit, job.id)
        .await?
        .ok_or(ApplicationError::PipelineNotReady)?;
    let stage = repo::pipeline::get_stage(tx, unit, job.id, stage_id)
        .await?
        .ok_or(ApplicationError::PipelineNotReady)?;
    let mut encoded = Vec::new();
    let mut automations = Vec::new();
    for automation in &stage.entry_automations_json.0 {
        let (id, kind, outcome) = match automation {
            Automation::SendCandidateEmail { id, .. } if candidate.email.is_none() => {
                (*id, "send_candidate_email", PlanOutcome::UnavailableNoEmail)
            }
            Automation::SendCandidateEmail { id, .. } => {
                (*id, "send_candidate_email", PlanOutcome::Runs)
            }
            Automation::NotifyUsers { id, .. } => (*id, "notify_users", PlanOutcome::Runs),
            Automation::SendAssessment { .. } => {
                return Err(DbError::Query("assessment dispatch is disabled".into()).into());
            }
        };
        let stored =
            serde_json::to_string(automation).map_err(|error| DbError::Query(Box::new(error)))?;
        let outcome_name = match outcome {
            PlanOutcome::Runs => "runs",
            PlanOutcome::UnavailableNoEmail => "unavailable_no_email",
        };
        encoded.extend(canonical_inputs([
            ("automation", stored.as_str()),
            ("outcome", outcome_name),
        ]));
        automations.push(PlanAutomation { id, kind, outcome });
    }
    let mut hasher = Sha256::new();
    hasher.update(b"veytor.rediscovery-add-plan.v1");
    hasher.update(canonical_inputs([
        ("suggestion", suggestion.as_uuid().to_string().as_str()),
        ("actor", actor.as_uuid().to_string().as_str()),
        ("stage", stage_id.to_string().as_str()),
    ]));
    hasher.update(encoded);
    let stage_name = stage.name.unwrap_or_else(|| {
        let key = stage.default_key.unwrap_or_default();
        default_stage_label(&key).to_owned()
    });
    Ok(AddPlan {
        stage_id,
        stage_name,
        automations,
        plan_token: URL_SAFE_NO_PAD.encode(hasher.finalize()),
    })
}

/// What adding the suggestion would do now. It writes nothing.
pub async fn add_plan(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: RediscoverySuggestionId,
    actor: UserId,
    now: Timestamp,
) -> Result<AddPlan, StaffError> {
    let found = find(tx, unit, id, false).await?;
    // Before the lock, so that a stale and an unknown suggestion answer the same under
    // contention; again under it, because the consents may have changed while it waited.
    require_stored_grants(tx, unit, &found, now).await?;
    let candidate = lock_candidate(tx, unit, found.candidate).await?;
    require_stored_grants(tx, unit, &found, now).await?;
    let job = lock_decision(tx, unit, &found).await?;
    plan(tx, unit, &job, &candidate, id, actor).await
}

pub struct Add<'a> {
    pub suggestion: RediscoverySuggestionId,
    pub actor: UserId,
    pub plan_token: &'a str,
    pub trace_id: Option<TraceId>,
    pub at: Timestamp,
}

/// Adds the suggested person to the job's pipeline, only as the plan of `plan_token` said.
pub async fn add(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    input: Add<'_>,
    queue: &dyn StageEntryDispatch,
) -> Result<ApplicationId, StaffError> {
    let found = find(tx, unit, input.suggestion, false).await?;
    require_add_consents(tx, unit, &found, input.at).await?;
    let candidate = lock_candidate(tx, unit, found.candidate).await?;
    if candidate.anonymized_at.is_some() {
        return Err(StaffError::Anonymized);
    }
    require_add_consents(tx, unit, &found, input.at).await?;
    let job = lock_decision(tx, unit, &found).await?;
    let current = plan(tx, unit, &job, &candidate, found.id, input.actor).await?;
    if current.plan_token != input.plan_token {
        return Err(StaffError::PlanChanged(Box::new(current)));
    }
    let application = applications::create(
        tx,
        unit,
        Intake {
            job: found.job,
            candidate: found.candidate,
            created_by: CreatedBy::User(input.actor),
            dispatch: Dispatch::Enqueue,
            source: SOURCE,
            referral_link: None,
            trace_id: input.trace_id.clone(),
            at: input.at,
        },
        queue,
    )
    .await?;
    if candidate.email.is_none() {
        repo::stage_automation_runs::skip_no_email(tx, unit, application.as_uuid(), input.at)
            .await?;
    }
    decide(
        tx,
        unit,
        &found,
        "added",
        Some(application),
        input.actor,
        input.at,
    )
    .await?;
    audit(
        tx,
        unit,
        found.candidate,
        input.actor,
        AuditEvent::RediscoverySuggestionAdded {
            suggestion_id: found.id,
            application_id: application.as_uuid(),
            candidate_id: found.candidate,
        },
        input.trace_id,
        input.at,
    )
    .await?;
    Ok(application)
}

/// Dismisses the suggestion, and answers it as it was listed.
pub async fn dismiss(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: RediscoverySuggestionId,
    actor: UserId,
    trace_id: Option<TraceId>,
    now: Timestamp,
) -> Result<ListedSuggestion, StaffError> {
    let found = find(tx, unit, id, false).await?;
    require_stored_grants(tx, unit, &found, now).await?;
    let candidate = lock_candidate(tx, unit, found.candidate).await?;
    require_stored_grants(tx, unit, &found, now).await?;
    lock_decision(tx, unit, &found).await?;
    let rank = position(tx, unit, &found, now).await?;
    decide(tx, unit, &found, "dismissed", None, actor, now).await?;
    audit(
        tx,
        unit,
        found.candidate,
        actor,
        AuditEvent::RediscoverySuggestionDismissed {
            suggestion_id: found.id,
            candidate_id: found.candidate,
        },
        trace_id,
        now,
    )
    .await?;
    Ok(listed(&found, rank, &candidate))
}

/// The place of `found` among the suggestions the list would show. It locks no other candidate:
/// this transaction holds one `FOR UPDATE`, out of the order in which a run locks many.
async fn position(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    found: &Suggestion,
    now: Timestamp,
) -> Result<u32, DbError> {
    let before: Vec<Suggestion> = suggested(tx, unit, found.job, found.run)
        .await?
        .into_iter()
        .filter(|other| other.rank < found.rank)
        .collect();
    let ids: Vec<CandidateId> = before.iter().map(|other| other.candidate).collect();
    let grants = active_grants(tx, unit, &ids, &PURPOSES, now).await?;
    let shown: HashSet<CandidateId> = before
        .iter()
        .filter(|other| {
            grants.get(&other.candidate).is_some_and(|active| {
                active
                    .iter()
                    .map(|grant| grant.map(|id| id.as_uuid()))
                    .eq(other.grants.map(Some))
            })
        })
        .map(|other| other.candidate)
        .collect();
    Ok(1 + u32::try_from(shown.len()).unwrap_or_default())
}

async fn decide(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    found: &Suggestion,
    status: &str,
    application: Option<ApplicationId>,
    actor: UserId,
    at: Timestamp,
) -> Result<(), StaffError> {
    let changed = sqlx::query(&tenant_sql(
        "UPDATE rediscovery_suggestions
         SET status = $4, application_id = $5, decided_by = $6, decided_at = $7::text::timestamptz
         WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
           AND status = 'suggested'",
    ))
    .bind(tx.organization_id().as_uuid())
    .bind(unit.as_uuid())
    .bind(found.id.as_uuid())
    .bind(status)
    .bind(application.map(ApplicationId::as_uuid))
    .bind(actor.as_uuid())
    .bind(at.to_string())
    .execute(tx.conn())
    .await?
    .rows_affected();
    if changed == 0 {
        return Err(StaffError::Conflict);
    }
    Ok(())
}

async fn audit(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    actor: UserId,
    event: AuditEvent,
    trace_id: Option<TraceId>,
    at: Timestamp,
) -> Result<(), DbError> {
    repo::audit_logs::append(
        tx,
        &NewAuditEntry {
            business_unit_id: Some(unit),
            actor: Actor::User(actor),
            subject: Subject::Candidate(candidate),
            event,
            trace_id,
            occurred_at: at,
        },
    )
    .await?;
    Ok(())
}
