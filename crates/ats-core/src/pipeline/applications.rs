//! Transactional application intake and the hold lifecycle (ADR 0008 §3).

use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use uuid::Uuid;

use crate::candidates::{self, Activity};
use crate::country_packs::CountryCode;
use crate::db::DbError;
use crate::ids::{ApplicationId, BusinessUnitId, CandidateId, JobId, JobOfferId, PipelineStageId};
use crate::ids::{AssessmentSubmissionId, ReferralLinkId};
use crate::jobs::{JobStatus, accepts_applications};
use crate::pipeline::automations::{self, StageEntryDispatch, StageEntryPurpose};
use crate::pipeline::events::{self, EventKind, NewEvent};
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject, TraceId};
use crate::repo;
use crate::repo::applications::{NewApplication, NewTransition, Transitions};
use crate::repo::candidates::{Candidate, CreatedBy};
use crate::tenancy::TenantTx;

#[derive(Debug, thiserror::Error)]
pub enum ApplicationError {
    #[error(transparent)]
    Database(#[from] DbError),
    #[error("pipeline resource not found")]
    NotFound,
    #[error("candidate anonymized")]
    Anonymized,
    #[error("job does not accept applications")]
    JobState(JobStatus),
    #[error("job has no active pipeline stage")]
    PipelineNotReady,
    #[error("candidate already has an application for this job")]
    Exists(ApplicationId),
    #[error("invalid bulk move items")]
    InvalidItems,
    #[error("source and target stages are the same")]
    SameStage,
    #[error("an application belongs to a different job")]
    WrongJob,
    #[error("the target stage is outside the job")]
    WrongTarget,
    #[error("the target stage is archived")]
    ArchivedTarget,
    #[error("an application has changed stages")]
    Stale(Vec<StaleMove>),
    /// A live offer holds the application, so it cannot be rejected (offers spec §7.15).
    #[error("a live offer holds an application")]
    OfferLive(Vec<(ApplicationId, JobOfferId)>),
}

/// Staff intake enqueues automations; held intake waits for release.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dispatch {
    Enqueue,
    Hold,
    /// No automation runs for this write and none waits: the application is not held, so no
    /// release runs them later. A later move runs those of the stage it enters.
    Skip,
}

pub struct Intake {
    pub job: JobId,
    pub candidate: CandidateId,
    pub created_by: CreatedBy,
    pub dispatch: Dispatch,
    /// Where the application came from: `staff`, or the source of the submission it confirms.
    pub source: &'static str,
    /// The link a `referral` source credits, and `None` for every other source.
    pub referral_link: Option<ReferralLinkId>,
    pub trace_id: Option<TraceId>,
    pub at: Timestamp,
}

pub async fn create(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    input: Intake,
    queue: &dyn StageEntryDispatch,
) -> Result<ApplicationId, ApplicationError> {
    create_with_activity(tx, unit, input, Activity::Now, queue).await
}

/// [`create`], with what it does to the candidate's last activity.
pub async fn create_with_activity(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    input: Intake,
    activity: Activity,
    queue: &dyn StageEntryDispatch,
) -> Result<ApplicationId, ApplicationError> {
    let candidate = repo::candidates::get_for_update(tx, unit, input.candidate)
        .await?
        .ok_or(ApplicationError::NotFound)?;
    if candidate.anonymized_at.is_some() {
        return Err(ApplicationError::Anonymized);
    }
    let job = repo::jobs::get_for_share(tx, unit, input.job)
        .await?
        .ok_or(ApplicationError::NotFound)?;
    if !accepts_applications(&job) {
        return Err(ApplicationError::JobState(job.status));
    }
    let stage = repo::applications::first_active_stage(tx, unit, input.job)
        .await?
        .ok_or(ApplicationError::PipelineNotReady)?;
    let actor = input.created_by.actor();
    let creator = actor.to_json();
    let id = repo::applications::insert(
        tx,
        unit,
        &NewApplication {
            candidate: input.candidate,
            job: input.job,
            stage,
            at: input.at,
            creator: creator.clone(),
            held: matches!(input.dispatch, Dispatch::Hold),
            source: input.source,
            referral_link: input.referral_link,
        },
    )
    .await?
    .map_err(|id| ApplicationError::Exists(ApplicationId::from_uuid(id)))?;
    let transition = repo::applications::append_transition(
        tx,
        unit,
        NewTransition {
            job: input.job,
            application: id,
            from: None,
            to: stage,
            actor: &creator,
            at: input.at,
            bulk_move: None,
        },
    )
    .await?;
    if matches!(input.dispatch, Dispatch::Enqueue) {
        automations::enqueue(
            tx,
            queue,
            unit,
            &[transition],
            input.at,
            StageEntryPurpose::Create,
        )
        .await?;
    }
    if let Some(at) = activity_time(activity, input.at) {
        record_activity(tx, unit, &candidate, at).await?;
    }
    repo::audit_logs::append(
        tx,
        &NewAuditEntry {
            business_unit_id: Some(unit),
            actor,
            subject: Subject::Candidate(input.candidate),
            event: AuditEvent::ApplicationCreated {
                application_id: id,
                job_id: input.job,
                source: input.source,
            },
            trace_id: input.trace_id,
            occurred_at: input.at,
        },
    )
    .await?;
    events::record(
        tx,
        unit,
        input.job,
        NewEvent::new(EventKind::ApplicationCreated)
            .stages([stage])
            .applications([id]),
    )
    .await?;
    Ok(ApplicationId::from_uuid(id))
}

/// Releases held automations once. The update takes the application lock after the candidate
/// shared lock, so it orders correctly against moves and erasure.
pub async fn release(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    application: ApplicationId,
    at: Timestamp,
    queue: &dyn StageEntryDispatch,
) -> Result<bool, ApplicationError> {
    let candidate = repo::applications::candidate_of(tx, unit, application.as_uuid())
        .await?
        .ok_or(ApplicationError::NotFound)?;
    let candidate = repo::candidates::get_for_share(tx, unit, candidate)
        .await?
        .ok_or(ApplicationError::NotFound)?;
    let rows = repo::applications::move_rows(tx, unit, &[application.as_uuid()], true).await?;
    let row = rows.first().ok_or(ApplicationError::NotFound)?;
    let released = repo::applications::release(tx, unit, application.as_uuid(), at).await?;
    if released {
        // The card's unconfirmed flag changed: an open board refetches it (spec §7.10).
        events::record(
            tx,
            unit,
            JobId::from_uuid(row.job_id),
            NewEvent::new(EventKind::CandidatesChanged).applications([row.id]),
        )
        .await?;
    }
    if released && candidate.anonymized_at.is_none() {
        let history =
            repo::applications::history(tx, unit, JobId::from_uuid(row.job_id), row.id).await?;
        if let Some(creation) = history
            .first()
            .filter(|latest| latest.from_stage_id.is_none())
        {
            repo::applications::lock_target(tx, unit, creation.to_stage_id).await?;
            automations::enqueue(
                tx,
                queue,
                unit,
                &[creation.id],
                at,
                StageEntryPurpose::Release,
            )
            .await?;
        }
    }
    Ok(released)
}

/// The activity a write at `now` records, `None` to record none.
fn activity_time(activity: Activity, now: Timestamp) -> Option<Timestamp> {
    match activity {
        Activity::Now => Some(now),
        Activity::At(at) => Some(at),
        Activity::Keep => None,
    }
}

pub(crate) async fn record_activity(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: &Candidate,
    at: Timestamp,
) -> Result<(), ApplicationError> {
    record_activities(tx, unit, &[candidate], at).await
}

async fn record_activities(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    locked: &[&Candidate],
    at: Timestamp,
) -> Result<(), ApplicationError> {
    // The candidates are already locked. Read the controller without taking a unit lock, since
    // changing the retention policy locks the unit before updating its candidates.
    let controller = repo::business_units::get(tx, unit)
        .await?
        .ok_or(ApplicationError::NotFound)?;
    let country = CountryCode::parse(&controller.country_code)
        .ok_or_else(|| DbError::Query("invalid business-unit country".into()))?;
    let activities: Vec<_> = locked
        .iter()
        .map(|candidate| {
            let profile = candidates::effective_profile(country, candidate.country);
            let at = at.max(candidate.last_activity_at);
            repo::applications::Activity {
                candidate: candidate.id,
                at,
                retention_until: candidates::retention_until(
                    at,
                    candidates::retention_days(&profile, controller.retention_days),
                ),
            }
        })
        .collect();
    repo::applications::set_activity(tx, unit, &activities).await?;
    Ok(())
}

pub struct MoveItem {
    pub application: ApplicationId,
    pub from_stage: PipelineStageId,
    /// The revision the caller read.
    pub expected_revision: i64,
}

/// Transition provenance is distinct from the compliance audit actor.
/// An assessment move records its submission ID only in the transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MovePrincipal {
    Existing(CreatedBy),
    Assessment(AssessmentSubmissionId),
}

impl From<CreatedBy> for MovePrincipal {
    fn from(principal: CreatedBy) -> Self {
        Self::Existing(principal)
    }
}

impl MovePrincipal {
    fn audit_actor(self) -> Actor {
        match self {
            Self::Existing(principal) => principal.actor(),
            Self::Assessment(_) => Actor::System,
        }
    }

    fn transition_json(self) -> serde_json::Value {
        match self {
            Self::Existing(principal) => principal.actor().to_json(),
            Self::Assessment(id) => serde_json::json!({"kind": "assessment", "id": id}),
        }
    }
}

pub struct Move {
    /// Supplied by the bulk route. A single move derives the job from the application.
    pub job: Option<JobId>,
    pub to_stage: PipelineStageId,
    pub items: Vec<MoveItem>,
    pub moved_by: MovePrincipal,
    pub trace_id: Option<TraceId>,
    pub at: Timestamp,
    /// Set only by the accept of an offer: the link provenance of the answer. When it is a
    /// shared form, the stage's candidate emails are not sent (offers spec §7.8).
    pub candidate_message_provenance: Option<String>,
}

#[derive(Debug)]
pub struct StaleMove {
    pub application: ApplicationId,
    pub current_stage: PipelineStageId,
    pub revision: i64,
}

pub struct Moved {
    pub bulk_move: Option<Uuid>,
    pub applications: Vec<ApplicationId>,
}

/// Moves applications in one transaction. The caller owns the guarded transaction and commits
/// only after this operation and its response assembly succeed.
pub async fn move_stage(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    input: Move,
    queue: &dyn StageEntryDispatch,
) -> Result<Moved, ApplicationError> {
    let audit_actor = input.moved_by.audit_actor();
    move_stage_audited(tx, unit, input, audit_actor, queue).await
}

/// What a move does beside the move itself.
#[derive(Debug, Clone, Copy)]
pub struct MoveEffects {
    /// Only [`Dispatch::Enqueue`] runs the automations of the target stage.
    pub dispatch: Dispatch,
    pub activity: Activity,
}

/// [`move_stage`], with the actor its audit rows name. It says more than `moved_by` when a
/// person moves through `/mcp` (ADR 0020 B6).
pub async fn move_stage_audited(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    input: Move,
    audit_actor: Actor,
    queue: &dyn StageEntryDispatch,
) -> Result<Moved, ApplicationError> {
    let effects = MoveEffects {
        dispatch: Dispatch::Enqueue,
        activity: Activity::Now,
    };
    move_stage_with(tx, unit, input, effects, audit_actor, queue).await
}

/// [`move_stage_audited`], with the choice of its [`MoveEffects`].
pub async fn move_stage_with(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    input: Move,
    effects: MoveEffects,
    audit_actor: Actor,
    queue: &dyn StageEntryDispatch,
) -> Result<Moved, ApplicationError> {
    if !(1..=100).contains(&input.items.len()) || (input.job.is_none() && input.items.len() != 1) {
        return Err(ApplicationError::InvalidItems);
    }
    let expected: BTreeMap<_, _> = input
        .items
        .iter()
        .map(|item| {
            (
                item.application.as_uuid(),
                (item.from_stage.as_uuid(), item.expected_revision),
            )
        })
        .collect();
    if expected.len() != input.items.len() {
        return Err(ApplicationError::InvalidItems);
    }
    if input.job.is_none()
        && expected
            .values()
            .any(|(stage, _)| *stage == input.to_stage.as_uuid())
    {
        return Err(ApplicationError::SameStage);
    }
    let ids: Vec<_> = expected.keys().copied().collect();
    // Candidate and job IDs are immutable. This first read acquires no application locks.
    let located = repo::applications::move_rows(tx, unit, &ids, false).await?;
    if located.len() != ids.len() {
        return Err(ApplicationError::NotFound);
    }
    if let Some(job) = input.job {
        repo::jobs::get(tx, unit, job)
            .await?
            .ok_or(ApplicationError::NotFound)?;
    }
    let job = input
        .job
        .unwrap_or_else(|| JobId::from_uuid(located[0].job_id));
    if located.iter().any(|row| row.job_id != job.as_uuid()) {
        return Err(ApplicationError::WrongJob);
    }

    let candidates: BTreeSet<_> = located.iter().map(|row| row.candidate_id).collect();
    let candidates: Vec<_> = candidates.into_iter().collect();
    let locked = repo::candidates::get_many_for_update(tx, unit, &candidates).await?;
    if locked.len() != candidates.len() {
        return Err(ApplicationError::NotFound);
    }
    if locked.iter().any(|c| c.anonymized_at.is_some()) {
        return Err(ApplicationError::Anonymized);
    }
    let locked_candidates: BTreeMap<_, _> = locked
        .into_iter()
        .map(|candidate| (candidate.id.as_uuid(), candidate))
        .collect();
    let applications = repo::applications::move_rows(tx, unit, &ids, true).await?;
    if applications.len() != ids.len() {
        return Err(ApplicationError::NotFound);
    }
    let stale: Vec<_> = applications
        .iter()
        .filter(|row| {
            expected[&row.id] != (row.current_stage_id, row.revision)
                || row.current_stage_id == input.to_stage.as_uuid()
        })
        .map(|row| StaleMove {
            application: ApplicationId::from_uuid(row.id),
            current_stage: PipelineStageId::from_uuid(row.current_stage_id),
            revision: row.revision,
        })
        .collect();
    if !stale.is_empty() {
        return Err(ApplicationError::Stale(stale));
    }
    // Read under the application locks and before the stage lock (offers spec §7.15).
    if repo::applications::is_rejected_stage(tx, unit, input.to_stage.as_uuid()).await? {
        let held = crate::offers::holding(tx, unit, &ids).await?;
        if !held.is_empty() {
            return Err(ApplicationError::OfferLive(held));
        }
    }
    match repo::applications::lock_target(tx, unit, input.to_stage.as_uuid()).await? {
        None => return Err(ApplicationError::NotFound),
        Some((target_job, _)) if target_job != job.as_uuid() => {
            return Err(ApplicationError::WrongTarget);
        }
        Some((_, true)) => return Err(ApplicationError::ArchivedTarget),
        Some((_, false)) => {}
    }

    // Derive one timestamp under the application locks so each transition follows its
    // predecessor at PostgreSQL's microsecond precision, even when the clock stands still.
    let latest = repo::applications::latest_transition_micros(tx, unit, job, &ids).await?;
    let at = move_timestamp(input.at, latest)?;
    let bulk_move = input.job.map(|_| Uuid::new_v4());
    let principal = input.moved_by.transition_json();
    let mut moved_stage_ids = vec![input.to_stage.as_uuid()];
    for row in &applications {
        if !moved_stage_ids.contains(&row.current_stage_id) {
            moved_stage_ids.push(row.current_stage_id);
        }
    }
    // Set-based writes: the number of statements does not grow with the number of applications.
    let moved_application_ids: Vec<_> = applications.iter().map(|row| row.id).collect();
    let left: Vec<_> = applications
        .iter()
        .map(|row| (row.id, row.current_stage_id))
        .collect();
    let to = input.to_stage.as_uuid();
    repo::applications::move_to(tx, unit, job, &moved_application_ids, to, at).await?;
    let transitions = repo::applications::append_transitions(
        tx,
        unit,
        Transitions {
            job,
            applications: &left,
            to,
            actor: &principal,
            at,
            bulk_move,
        },
    )
    .await?;
    let released: Vec<_> = applications
        .iter()
        .zip(&transitions)
        .filter(|(row, _)| !row.automations_held)
        .map(|(_, transition)| *transition)
        .collect();
    if effects.dispatch == Dispatch::Enqueue {
        automations::enqueue(tx, queue, unit, &released, at, StageEntryPurpose::Move).await?;
    }
    if input
        .candidate_message_provenance
        .as_deref()
        .is_some_and(crate::offers::is_shared_provenance)
    {
        repo::stage_automation_runs::skip_shared(tx, unit, &released, at).await?;
    }
    let moved_candidates: Vec<_> = applications
        .iter()
        .map(|row| &locked_candidates[&row.candidate_id])
        .collect();
    if let Some(at) = activity_time(effects.activity, at) {
        record_activities(tx, unit, &moved_candidates, at).await?;
    }
    let entries: Vec<_> = applications
        .iter()
        .zip(&moved_candidates)
        .map(|(row, candidate)| NewAuditEntry {
            business_unit_id: Some(unit),
            actor: audit_actor,
            subject: Subject::Candidate(candidate.id),
            event: AuditEvent::ApplicationStageMoved {
                application_id: row.id,
                job_id: job,
                from_stage_id: row.current_stage_id,
                to_stage_id: to,
                bulk_move_id: bulk_move,
            },
            trace_id: input.trace_id.clone(),
            occurred_at: at,
        })
        .collect();
    repo::audit_logs::append_all(tx, &entries).await?;
    // One event for the whole move, single or bulk (ADR 0009 §2).
    events::record(
        tx,
        unit,
        job,
        NewEvent::new(EventKind::ApplicationsMoved)
            .stages(moved_stage_ids)
            .applications(moved_application_ids),
    )
    .await?;
    Ok(Moved {
        bulk_move,
        applications: input
            .items
            .into_iter()
            .map(|item| item.application)
            .collect(),
    })
}

fn move_timestamp(clock: Timestamp, latest: Option<i64>) -> Result<Timestamp, DbError> {
    let clock = clock.as_microsecond();
    let at = match latest {
        Some(latest) if latest >= clock => latest
            .checked_add(1)
            .ok_or_else(|| DbError::Query("pipeline transition time exhausted".into()))?,
        _ => clock,
    };
    Timestamp::from_microsecond(at)
        .map_err(|_| DbError::Query("pipeline transition time out of range".into()))
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    proptest! {
        #[test]
        fn move_time_is_the_earliest_microsecond_allowed_by_clock_and_history(
            clock in -10_000_000i64..10_000_000,
            prior_transitions in prop::collection::vec(-10_000_000i64..10_000_000, 0..=100),
        ) {
            let latest = prior_transitions.iter().copied().max();
            let at = move_timestamp(Timestamp::from_microsecond(clock).unwrap(), latest)
                .unwrap()
                .as_microsecond();
            prop_assert!(at >= clock);
            prop_assert!(prior_transitions.iter().all(|prior| at > *prior));
            if at > clock {
                prop_assert!(prior_transitions.contains(&(at - 1)));
            }
        }
    }
}
