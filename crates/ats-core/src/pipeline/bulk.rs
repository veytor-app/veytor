//! The one implementation of a move's locks, checks and writes (ADR 0021 A4). The single move,
//! the bulk route and the review of a spam cluster all go through it.
//!
//! [`lock`] takes the candidate and application locks, and [`move_locked`] checks every item
//! under them before it writes anything, so one refused item refuses the whole call.

use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use uuid::Uuid;

use crate::db::DbError;
use crate::ids::{
    ApplicationId, BusinessUnitId, CandidateId, JobId, JobOfferId, PipelineStageId,
    StageTransitionId,
};
use crate::pipeline::applications::{
    ApplicationError, Dispatch, MoveEffects, MovePrincipal, StaleMove, activity_time,
    move_timestamp, record_activities,
};
use crate::pipeline::automations::{self, StageEntryDispatch, StageEntryPurpose};
use crate::pipeline::events::{self, EventKind, NewEvent};
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject, TraceId};
use crate::repo;
use crate::repo::applications::{MoveRow, Transitions};
use crate::repo::candidates::Candidate;
use crate::tenancy::TenantTx;

/// The most items one call of [`move_locked`] takes.
pub const MAX_ITEMS: usize = 500;

/// The locks of one transaction on applications and their candidates. Only this module builds it.
pub struct LockedApplications {
    transaction: Uuid,
    unit: BusinessUnitId,
    candidates: BTreeMap<Uuid, Candidate>,
    rows: Vec<MoveRow>,
}

/// Report the current stage and revision for each selection that no longer matches.
/// A move also refuses an item already at its destination.
fn stale_items<'a>(
    rows: impl Iterator<Item = &'a MoveRow>,
    expected: impl Fn(Uuid) -> Option<(PipelineStageId, i64, Option<PipelineStageId>)>,
) -> Vec<StaleMove> {
    rows.filter_map(|row| {
        let (stage, revision, target) = expected(row.id)?;
        let stale = (stage.as_uuid(), revision) != (row.current_stage_id, row.revision)
            || target.is_some_and(|to| to.as_uuid() == row.current_stage_id);
        stale.then_some(StaleMove {
            application: ApplicationId::from_uuid(row.id),
            current_stage: PipelineStageId::from_uuid(row.current_stage_id),
            revision: row.revision,
        })
    })
    .collect()
}

impl LockedApplications {
    /// Compare the selection with the application locks, even for items that need no move.
    pub(crate) fn stale_selections(
        &self,
        expected: impl Fn(Uuid) -> Option<(PipelineStageId, i64)>,
    ) -> Vec<StaleMove> {
        stale_items(self.rows.iter(), |id| {
            expected(id).map(|(stage, revision)| (stage, revision, None))
        })
    }
}

pub struct BulkItem {
    pub application: ApplicationId,
    pub from_stage: PipelineStageId,
    /// The revision the caller read.
    pub expected_revision: i64,
    pub to_stage: PipelineStageId,
}

pub struct BulkMove {
    pub items: Vec<BulkItem>,
    pub moved_by: MovePrincipal,
    pub audit_actor: Actor,
    pub trace_id: Option<TraceId>,
    pub at: Timestamp,
}

#[derive(Debug)]
pub struct BulkMoveOutcome {
    /// One per job, in ascending job ID order.
    pub bulk_move_ids: Vec<Uuid>,
}

/// Every item the locks show cannot move.
#[derive(Debug, Default)]
pub struct RefusedItems {
    pub anonymized: Vec<ApplicationId>,
    pub stale: Vec<StaleMove>,
    pub offer_live: Vec<(ApplicationId, JobOfferId)>,
}

impl RefusedItems {
    fn is_empty(&self) -> bool {
        self.anonymized.is_empty() && self.stale.is_empty() && self.offer_live.is_empty()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum BulkMoveRefusal {
    /// A refusal of the call itself, not of particular items.
    #[error(transparent)]
    Move(#[from] ApplicationError),
    #[error("an item cannot move")]
    Items(RefusedItems),
}

impl From<DbError> for BulkMoveRefusal {
    fn from(error: DbError) -> Self {
        Self::Move(error.into())
    }
}

/// The public move answers with the first kind of refusal, in the order it has always checked.
impl From<BulkMoveRefusal> for ApplicationError {
    fn from(refusal: BulkMoveRefusal) -> Self {
        match refusal {
            BulkMoveRefusal::Move(error) => error,
            BulkMoveRefusal::Items(items) if !items.anonymized.is_empty() => Self::Anonymized,
            BulkMoveRefusal::Items(items) if !items.stale.is_empty() => Self::Stale(items.stale),
            BulkMoveRefusal::Items(items) => Self::OfferLive(items.offer_live),
        }
    }
}

/// Locks the candidates of `applications` `FOR UPDATE` in ascending ID order, then the
/// applications `FOR UPDATE` in ascending ID order (ADR 0008 §3).
pub async fn lock(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    applications: &[ApplicationId],
) -> Result<LockedApplications, ApplicationError> {
    let ids: BTreeSet<_> = applications.iter().map(|id| id.as_uuid()).collect();
    let ids: Vec<_> = ids.into_iter().collect();
    // Candidate IDs are immutable. This read acquires no application locks.
    let located = repo::applications::move_rows(tx, unit, &ids, false).await?;
    if located.len() != ids.len() {
        return Err(ApplicationError::NotFound);
    }
    let candidates = lock_candidates(tx, unit, &located).await?;
    lock_rows(tx, unit, &ids, candidates).await
}

/// The first half of [`lock`], for a caller that already read the applications.
pub(super) async fn lock_candidates(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    located: &[MoveRow],
) -> Result<BTreeMap<Uuid, Candidate>, ApplicationError> {
    let ids: BTreeSet<_> = located.iter().map(|row| row.candidate_id).collect();
    let ids: Vec<_> = ids.into_iter().collect();
    let locked = repo::candidates::get_many_for_update(tx, unit, &ids).await?;
    if locked.len() != ids.len() {
        return Err(ApplicationError::NotFound);
    }
    Ok(locked
        .into_iter()
        .map(|candidate| (candidate.id.as_uuid(), candidate))
        .collect())
}

/// The second half of [`lock`]; `ids` are distinct.
pub(super) async fn lock_rows(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    ids: &[Uuid],
    candidates: BTreeMap<Uuid, Candidate>,
) -> Result<LockedApplications, ApplicationError> {
    let rows = repo::applications::move_rows(tx, unit, ids, true).await?;
    if rows.len() != ids.len() {
        return Err(ApplicationError::NotFound);
    }
    Ok(LockedApplications {
        transaction: tx.identity(),
        unit,
        candidates,
        rows,
    })
}

/// Moves 1 to [`MAX_ITEMS`] locked applications, of one job or several, with one bulk move per
/// job. It writes nothing when it refuses.
pub async fn move_locked(
    tx: &mut TenantTx,
    locked: LockedApplications,
    movement: BulkMove,
    queue: &dyn StageEntryDispatch,
) -> Result<BulkMoveOutcome, BulkMoveRefusal> {
    let request = Request {
        movement,
        effects: MoveEffects {
            dispatch: Dispatch::Enqueue,
            activity: crate::candidates::Activity::Now,
        },
        provenance: None,
        bulk: true,
    };
    let applied = apply(tx, locked, request, queue).await?;
    Ok(BulkMoveOutcome {
        bulk_move_ids: applied.bulk_move_ids,
    })
}

pub(super) struct Request {
    pub movement: BulkMove,
    pub effects: MoveEffects,
    pub provenance: Option<String>,
    /// Whether the moves of each job carry a bulk move ID.
    pub bulk: bool,
}

/// What one job's move to one stage writes.
struct Group<'a> {
    job: JobId,
    to: Uuid,
    rows: Vec<&'a MoveRow>,
}

pub(super) struct Applied {
    pub bulk_move_ids: Vec<Uuid>,
    pub transitions: Vec<StageTransitionId>,
}

pub(super) async fn apply(
    tx: &mut TenantTx,
    locked: LockedApplications,
    request: Request,
    queue: &dyn StageEntryDispatch,
) -> Result<Applied, BulkMoveRefusal> {
    let Request {
        movement,
        effects,
        provenance,
        bulk,
    } = request;
    let unit = locked.unit;
    let expected: BTreeMap<_, _> = movement
        .items
        .iter()
        .map(|item| (item.application.as_uuid(), item))
        .collect();
    let rows: Vec<_> = locked
        .rows
        .iter()
        .filter(|row| expected.contains_key(&row.id))
        .collect();
    if locked.transaction != tx.identity()
        || !(1..=MAX_ITEMS).contains(&movement.items.len())
        || expected.len() != movement.items.len()
        || rows.len() != expected.len()
    {
        return Err(ApplicationError::InvalidItems.into());
    }

    let mut refused = RefusedItems {
        anonymized: rows
            .iter()
            .filter(|row| locked.candidates[&row.candidate_id].anonymized_at.is_some())
            .map(|row| ApplicationId::from_uuid(row.id))
            .collect(),
        ..RefusedItems::default()
    };
    refused.stale = stale_items(rows.iter().copied(), |id| {
        let item = expected[&id];
        Some((item.from_stage, item.expected_revision, Some(item.to_stage)))
    });
    // Read under the application locks and before the stage lock (offers spec §7.15).
    let targets: BTreeSet<_> = movement
        .items
        .iter()
        .map(|item| item.to_stage.as_uuid())
        .collect();
    let mut rejections = Vec::new();
    for &target in &targets {
        if repo::applications::is_rejected_stage(tx, unit, target).await? {
            rejections.extend(
                rows.iter()
                    .filter(|row| expected[&row.id].to_stage.as_uuid() == target)
                    .map(|row| row.id),
            );
        }
    }
    if !rejections.is_empty() {
        rejections.sort_unstable();
        refused.offer_live = crate::offers::holding(tx, unit, &rejections).await?;
    }
    if !refused.is_empty() {
        return Err(BulkMoveRefusal::Items(refused));
    }

    let mut stages = BTreeMap::new();
    for &target in &targets {
        match repo::applications::lock_target(tx, unit, target).await? {
            None => return Err(ApplicationError::NotFound.into()),
            Some(stage) => stages.insert(target, stage),
        };
    }
    // One bulk move per job, so a call names one target stage for each.
    let mut job_targets = BTreeMap::new();
    if rows.iter().any(|row| {
        let to = expected[&row.id].to_stage;
        job_targets
            .insert(row.job_id, to)
            .is_some_and(|other| other != to)
    }) {
        return Err(ApplicationError::InvalidItems.into());
    }
    let mut groups = BTreeMap::new();
    for row in rows {
        let to = expected[&row.id].to_stage.as_uuid();
        let (target_job, archived) = stages[&to];
        if target_job != row.job_id {
            return Err(ApplicationError::WrongTarget.into());
        }
        if archived {
            return Err(ApplicationError::ArchivedTarget.into());
        }
        groups
            .entry((row.job_id, to))
            .or_insert_with(|| Group {
                job: JobId::from_uuid(row.job_id),
                to,
                rows: Vec::new(),
            })
            .rows
            .push(row);
    }

    let principal = movement.moved_by.transition_json();
    let mut bulk_move_ids = Vec::new();
    let mut by_application = BTreeMap::new();
    let mut activity = BTreeMap::new();
    for Group { job, to, rows } in groups.into_values() {
        // Derive one timestamp under the application locks so each transition follows its
        // predecessor at PostgreSQL's microsecond precision, even when the clock stands still.
        let ids: Vec<_> = rows.iter().map(|row| row.id).collect();
        let latest = repo::applications::latest_transition_micros(tx, unit, job, &ids).await?;
        let at = move_timestamp(movement.at, latest)?;
        let bulk_move = bulk.then(Uuid::new_v4);
        bulk_move_ids.extend(bulk_move);
        let mut moved_stage_ids = vec![to];
        for row in &rows {
            if !moved_stage_ids.contains(&row.current_stage_id) {
                moved_stage_ids.push(row.current_stage_id);
            }
        }
        // Set-based writes: the number of statements does not grow with the number of
        // applications.
        let left: Vec<_> = rows
            .iter()
            .map(|row| (row.id, row.current_stage_id))
            .collect();
        repo::applications::move_to(tx, unit, job, &ids, to, at).await?;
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
        // The insert follows lock order. Keep each ID with its application before filtering held rows.
        by_application.extend(rows.iter().zip(&transitions).map(|(row, &id)| (row.id, id)));
        let released: Vec<_> = rows
            .iter()
            .zip(&transitions)
            .filter(|(row, _)| !row.automations_held)
            .map(|(_, transition)| *transition)
            .collect();
        if effects.dispatch == Dispatch::Enqueue {
            automations::enqueue(tx, queue, unit, &released, at, StageEntryPurpose::Move).await?;
        }
        if provenance
            .as_deref()
            .is_some_and(crate::offers::is_shared_provenance)
        {
            repo::stage_automation_runs::skip_shared(tx, unit, &released, at).await?;
        }
        if let Some(at) = activity_time(effects.activity, at) {
            for row in &rows {
                record_latest(&mut activity, row.candidate_id, at);
            }
        }
        let entries: Vec<_> = rows
            .iter()
            .map(|row| NewAuditEntry {
                business_unit_id: Some(unit),
                actor: movement.audit_actor,
                subject: Subject::Candidate(CandidateId::from_uuid(row.candidate_id)),
                event: AuditEvent::ApplicationStageMoved {
                    application_id: row.id,
                    job_id: job,
                    from_stage_id: row.current_stage_id,
                    to_stage_id: to,
                    bulk_move_id: bulk_move,
                },
                trace_id: movement.trace_id.clone(),
                occurred_at: at,
            })
            .collect();
        repo::audit_logs::append_all(tx, &entries).await?;
        // One event for the whole move of a job, single or bulk (ADR 0009 §2).
        events::record(
            tx,
            unit,
            job,
            NewEvent::new(EventKind::ApplicationsMoved)
                .stages(moved_stage_ids)
                .applications(ids),
        )
        .await?;
    }
    // One candidate can appear in several jobs. Persist its latest activity once, regardless
    // of job order. record_activities also respects the candidate's locked last activity.
    if !activity.is_empty() {
        let updates = activity
            .into_iter()
            .map(|(id, at)| (&locked.candidates[&id], at));
        record_activities(tx, unit, updates).await?;
    }
    let transitions = movement
        .items
        .iter()
        .map(|item| by_application[&item.application.as_uuid()])
        .collect();
    Ok(Applied {
        bulk_move_ids,
        transitions,
    })
}

fn record_latest(activity: &mut BTreeMap<Uuid, Timestamp>, candidate: Uuid, at: Timestamp) {
    activity
        .entry(candidate)
        .and_modify(|last| *last = (*last).max(at))
        .or_insert(at);
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn each_candidate_keeps_the_latest_activity_in_any_job_order(
            moves in prop::collection::vec((0u8..5, -10_000_000i64..10_000_000), 1..=100),
        ) {
            let mut activity = BTreeMap::new();
            for &(id, at) in &moves {
                record_latest(&mut activity, Uuid::from_u128(id.into()), Timestamp::from_microsecond(at).unwrap());
            }
            for id in 0u8..5 {
                let latest = moves.iter().filter(|(key, _)| *key == id)
                    .map(|(_, time)| *time).max();
                let saved = activity.get(&Uuid::from_u128(id.into())).map(|at| at.as_microsecond());
                prop_assert_eq!(saved, latest);
            }
        }
    }
}
