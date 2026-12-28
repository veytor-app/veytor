//! Confirmation and the commit of an import (migration importer spec §§7.6 and 7.7, ADR 0024
//! A1).
//!
//! Each row is one guarded transaction. It decides the row again with the planner, locks what it
//! names, writes through the functions the staff routes use, and takes the batch lock last,
//! because an erasure takes the candidate first and the batch after it. Under the batch lock it
//! checks that the batch still commits and that the committing user may still import, and claims
//! the row with its outcome, so that a redelivery writes each row once.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;
use jiff::civil::Date;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

use super::model::{
    Batch, BatchFailure, BatchStatus, CommittedAction, KeyConflict, Row, RowAction, RowError,
    RowErrorCode, RowOutcome, RowPlan, RowValues, RowWarningCode,
};
use super::plan::held_keys;
use super::row::destination_now;
use super::{CheckedRow, Existing, UnitRules, finish, last_activity, load_unit_rules, plan};
use crate::ai::Clock;
use crate::auth::UserStatus;
use crate::auth::permissions::{Permissions, UnitPermission};
use crate::candidates::identity::{Digest, DigestKeys};
use crate::candidates::write::{
    self, AfterCommit, CandidateWriteError, Change, Controller, NewCandidate, Writer,
};
use crate::candidates::{Activity, StoredTaxId, ValidCandidate};
use crate::country_packs::{CountryCode, NoticeLocale};
use crate::db::DbError;
use crate::email::EmailSender;
use crate::identity::notice::NoticeLane;
use crate::ids::{
    ApplicationId, BusinessUnitId, CandidateId, ImportBatchId, JobId, OrganizationId,
    PipelineStageId, UserId,
};
use crate::pipeline::applications::{
    self, ApplicationError, Dispatch, Intake, Move, MoveEffects, MoveItem,
};
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject, TraceId};
use crate::privacy::jobs::DeliverNoticeJob;
use crate::privacy::key_notices;
use crate::queue::{NoStageEntry, ResumeQueue};
use crate::repo;
use crate::repo::candidates::CreatedBy;
use crate::repo::imports::{self as store, CommitStart, RowFilter};
use crate::tenancy::{TenantScope, TenantTx};

/// Underway queue that writes the rows of a confirmed import.
pub const COMMIT_QUEUE: &str = "imports.commit";

/// The version of the confirmation text of spec §7.6. A change of the text in either language
/// takes a new number.
pub const CONFIRMATION_VERSION: i32 = 1;

/// The rows one run of the job writes before it queues its continuation.
pub const ROWS_PER_RUN: usize = 200;

/// The payload of `imports.commit`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitJob {
    pub organization_id: Uuid,
    pub batch_id: Uuid,
    /// The preview revision that was confirmed.
    pub revision: i32,
}

/// What the commit needs besides the database.
pub struct CommitSettings {
    pub keys: DigestKeys,
    pub clock: Arc<dyn Clock>,
    pub lock_timeout: Duration,
    pub public_origin: Option<String>,
    /// The sender of key change notices.
    pub email: Option<Arc<dyn EmailSender>>,
    /// Enqueues the privacy notice email in the row's transaction.
    pub deliver_notice: Option<DeliverNoticeJob>,
    /// The code channel of the phone notice.
    pub phone: Option<NoticeLane>,
    pub resumes: Arc<dyn ResumeQueue>,
}

/// Why a job has to run again. Its text is fixed.
#[derive(Debug, thiserror::Error)]
pub enum Retry {
    #[error("the database failed")]
    Db(#[from] DbError),
    #[error("a row could not be written")]
    Application(#[from] ApplicationError),
    #[error("the data of a row changed twice while it was written")]
    Raced,
}

/// What [`request`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Requested {
    Started,
    /// The confirmation is missing or of an older text.
    ConfirmationRequired,
    /// The preview creates and merges nothing.
    NothingToCommit,
    NotFound,
    /// The batch is not `previewed` at the expected revision. The transaction is rolled back.
    Stale(BatchStatus),
    /// Another batch of the unit is committing. The transaction must be rolled back.
    InProgress,
}

pub struct Confirmation {
    pub batch: ImportBatchId,
    pub expected_preview_revision: i32,
    pub confirmation_version: Option<i32>,
    pub by: UserId,
    pub trace_id: Option<TraceId>,
    pub at: Timestamp,
}

/// Confirms a preview: `previewed` to `committing`, with `import.confirmed` and the job, in the
/// caller's guarded transaction. The caller has checked the permissions of §7.2 and commits
/// only after [`Requested::Started`].
pub async fn request(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    input: Confirmation,
) -> Result<Requested, DbError> {
    if input.confirmation_version != Some(CONFIRMATION_VERSION) {
        return Ok(Requested::ConfirmationRequired);
    }
    let Some(batch) = store::get(tx, unit, input.batch).await? else {
        return Ok(Requested::NotFound);
    };
    let expected = Some(input.expected_preview_revision);
    if batch.status != BatchStatus::Previewed
        || batch.preview_revision != expected
        || expected != Some(batch.mapping_revision)
    {
        return Ok(Requested::Stale(batch.status));
    }
    if batch
        .summary
        .preview
        .as_ref()
        .is_none_or(|preview| preview.create + preview.merge == 0)
    {
        return Ok(Requested::NothingToCommit);
    }
    let started = store::start_commit(
        tx,
        unit,
        input.batch,
        input.expected_preview_revision,
        input.by,
        CONFIRMATION_VERSION,
        input.at,
    )
    .await?;
    match started {
        CommitStart::Started => {}
        CommitStart::Stale => return Ok(Requested::Stale(batch.status)),
        CommitStart::InProgress => return Ok(Requested::InProgress),
    }
    repo::audit_logs::append(
        tx,
        &NewAuditEntry {
            business_unit_id: Some(unit),
            actor: Actor::User(input.by),
            subject: Subject::Import(input.batch),
            event: AuditEvent::ImportConfirmed {
                version: CONFIRMATION_VERSION,
            },
            trace_id: input.trace_id,
            occurred_at: input.at,
        },
    )
    .await?;
    enqueue(
        tx,
        CommitJob {
            organization_id: tx.organization_id().as_uuid(),
            batch_id: input.batch.as_uuid(),
            revision: input.expected_preview_revision,
        },
    )
    .await?;
    Ok(Requested::Started)
}

async fn enqueue(tx: &mut TenantTx, job: CommitJob) -> Result<(), DbError> {
    crate::talent::queue::enqueue(tx.conn(), COMMIT_QUEUE, &job, Duration::ZERO).await
}

/// The batch one run commits.
struct Run {
    scope: TenantScope,
    organization: OrganizationId,
    unit: BusinessUnitId,
    id: ImportBatchId,
    job: CommitJob,
}

/// What happens after a row besides its own write.
#[derive(Clone, Copy, PartialEq, Eq)]
enum After {
    Next,
    /// The run's last row, with more rows left: queue the continuation with it.
    Continue,
    /// The batch's last row: complete the batch with it.
    Complete,
}

/// How a row's transaction ended.
enum Attempt {
    /// Committed, with what is left to send.
    Written(Sent),
    /// Another delivery wrote the row.
    Claimed,
    /// The batch has to end with this status.
    Halt(BatchStatus, Option<BatchFailure>),
    /// The batch no longer commits.
    Gone,
    /// What the row read changed under it: decide it again.
    Redo,
}

struct Sent {
    /// The candidate the row created or gave a phone, whose notice by phone gets a turn.
    notice_by_phone: Option<CandidateId>,
    after: AfterCommit,
}

/// `imports.commit`: writes up to [`ROWS_PER_RUN`] rows without an outcome, in line order.
pub async fn run(pool: &PgPool, settings: &CommitSettings, job: CommitJob) -> Result<(), Retry> {
    let organization = OrganizationId::from_uuid(job.organization_id);
    let scope = TenantScope::new(organization);
    let id = ImportBatchId::from_uuid(job.batch_id);
    let mut tx = TenantTx::begin_read_committed(pool, &scope).await?;
    let Some(unit) = store::unit_of(&mut tx, id).await? else {
        return Ok(());
    };
    let Some(batch) = store::get(&mut tx, unit, id).await? else {
        return Ok(());
    };
    if !commits(&batch, job) {
        return Ok(());
    }
    let pending = RowFilter {
        pending: true,
        ..RowFilter::default()
    };
    let limit = u32::try_from(ROWS_PER_RUN + 1).unwrap_or(u32::MAX);
    let rows = store::rows(&mut tx, unit, id, pending, 0, limit).await?;
    tx.commit().await?;
    let run = Run {
        scope,
        organization,
        unit,
        id,
        job,
    };
    if let Some((status, failure)) = halted(&batch, settings.clock.now()) {
        return end(pool, settings, &run, status, failure).await;
    }
    if rows.is_empty() {
        return end(pool, settings, &run, BatchStatus::Completed, None).await;
    }
    for (index, row) in rows.iter().take(ROWS_PER_RUN).enumerate() {
        let after = if index + 1 == rows.len() {
            After::Complete
        } else if index + 1 == ROWS_PER_RUN {
            After::Continue
        } else {
            After::Next
        };
        let mut attempt = write_row(pool, settings, &run, row, after).await?;
        if matches!(attempt, Attempt::Redo) {
            attempt = write_row(pool, settings, &run, row, after).await?;
        }
        match attempt {
            Attempt::Written(sent) => send(pool, settings, &run, sent).await,
            Attempt::Claimed => {}
            Attempt::Halt(status, failure) => {
                return end(pool, settings, &run, status, failure).await;
            }
            Attempt::Gone => return Ok(()),
            Attempt::Redo => return Err(Retry::Raced),
        }
    }
    Ok(())
}

fn commits(batch: &Batch, job: CommitJob) -> bool {
    batch.status == BatchStatus::Committing && batch.preview_revision == Some(job.revision)
}

/// The end that the batch itself calls for.
fn halted(batch: &Batch, now: Timestamp) -> Option<(BatchStatus, Option<BatchFailure>)> {
    if batch.stop_requested_at.is_some() {
        Some((BatchStatus::Cancelled, None))
    } else if now >= batch.expires_at {
        Some((BatchStatus::Failed, Some(BatchFailure::JobFailed)))
    } else {
        None
    }
}

async fn end(
    pool: &PgPool,
    settings: &CommitSettings,
    run: &Run,
    status: BatchStatus,
    failure: Option<BatchFailure>,
) -> Result<(), Retry> {
    let mut tx = TenantTx::begin_guarded(pool, &run.scope, settings.lock_timeout).await?;
    let Some(batch) = store::get(&mut tx, run.unit, run.id).await? else {
        return Ok(());
    };
    if commits(&batch, run.job) {
        finish(&mut tx, &batch, status, failure, settings.clock.now()).await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Whether the committing user is still active and holds the three permissions in a unit that
/// is not archived (§7.2). An archived unit answers them `404`.
async fn may_commit(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    user: UserId,
) -> Result<bool, DbError> {
    if repo::business_units::is_archived(tx, unit).await? {
        return Ok(false);
    }
    let Some(stored) = repo::users::get(tx, user).await? else {
        return Ok(false);
    };
    if stored.status != UserStatus::Active {
        return Ok(false);
    }
    let memberships = repo::memberships::for_user(tx, user).await?;
    let permissions = Permissions::for_user(stored.org_role, &memberships);
    Ok([
        UnitPermission::ImportsManage,
        UnitPermission::CandidatesManage,
        UnitPermission::ApplicationsManage,
    ]
    .into_iter()
    .all(|permission| permissions.has_in(unit, permission)))
}

/// A row's decision against the data as it is now.
struct Decision {
    action: CommittedAction,
    plan: RowPlan,
}

fn decide(row: &Row, plan: RowPlan, expected: Option<CandidateId>) -> Decision {
    let action = match (plan.action, row.preview_action) {
        (RowAction::Skip, _) => CommittedAction::Skipped,
        (RowAction::Create, RowAction::Create) => CommittedAction::Created,
        (RowAction::Merge, RowAction::Merge) if plan.target_candidate_id == expected => {
            CommittedAction::Merged
        }
        _ => CommittedAction::Error,
    };
    Decision { action, plan }
}

/// What the decision and the locks depend on.
fn same(a: &Decision, b: &Decision) -> bool {
    a.action == b.action && a.plan.target_candidate_id == b.plan.target_candidate_id
}

struct Read {
    rules: UnitRules,
    existing: Existing,
    decision: Decision,
}

/// The planner on what the database holds now.
async fn read(
    tx: &mut TenantTx,
    settings: &CommitSettings,
    run: &Run,
    batch: &Batch,
    row: &Row,
    values: &RowValues,
    expected: Option<CandidateId>,
) -> Result<Option<Read>, DbError> {
    let (Some(mapping), Some(mapping_digest)) = (&batch.mapping, &batch.mapping_digest) else {
        return Ok(None);
    };
    let code_channel = settings
        .phone
        .as_ref()
        .is_some_and(|lane| lane.channel.is_configured(run.organization));
    let Some(rules) = load_unit_rules(tx, run.unit, mapping, code_channel).await? else {
        return Ok(None);
    };
    let checked = CheckedRow {
        line: row.line,
        values: values.clone(),
        errors: Vec::new(),
        destination_errors: destination_now(values, &rules.jobs),
        // Only a row that named a locale can have been warned that it differs.
        locale_given: row
            .preview_warnings
            .iter()
            .any(|warning| warning.code == RowWarningCode::LocaleDiffers),
    };
    let existing = store::load_existing(
        tx,
        run.unit,
        run.id,
        &batch.file_digest,
        mapping_digest,
        std::slice::from_ref(&checked),
    )
    .await?;
    let digest = |kind: &str, value: &str| -> Digest {
        settings.keys.tax_id_digest(run.organization, kind, value)
    };
    let planned = plan(
        std::slice::from_ref(&checked),
        &existing,
        &rules.plan_rules(mapping, settings.clock.now(), &digest),
    );
    Ok(planned.into_iter().next().map(|planned| Read {
        decision: decide(row, planned, expected),
        rules,
        existing,
    }))
}

/// The candidate the preview joined the row to: a stored one, or the one an earlier line made.
async fn expected_target(
    tx: &mut TenantTx,
    run: &Run,
    row: &Row,
) -> Result<Option<CandidateId>, DbError> {
    let Some(line) = row.target_line else {
        return Ok(row.target_candidate_id);
    };
    let earlier = store::rows(
        tx,
        run.unit,
        run.id,
        RowFilter::default(),
        line.saturating_sub(1),
        1,
    )
    .await?;
    Ok(earlier
        .first()
        .filter(|earlier| earlier.line == line)
        .and_then(|earlier| earlier.candidate_id))
}

fn refusal(errors: Vec<RowError>, warnings: &Row) -> RowOutcome {
    RowOutcome {
        action: CommittedAction::Error,
        errors,
        warnings: warnings.preview_warnings.clone(),
        candidate_id: None,
        application_id: None,
        applications_added: 0,
        keys_added: 0,
    }
}

/// The outcome of a row that would no longer do what its preview showed. `holders` names who
/// holds its keys now, so that the erasure of one of them finds the batch.
fn changed(holders: Vec<KeyConflict>) -> RowOutcome {
    RowOutcome {
        action: CommittedAction::Error,
        errors: vec![RowError {
            code: RowErrorCode::PreviewChanged,
            field: None,
            conflicts: holders,
            candidate_id: None,
            holder_line: None,
        }],
        warnings: Vec::new(),
        candidate_id: None,
        application_id: None,
        applications_added: 0,
        keys_added: 0,
    }
}

/// Locks, in ascending ID order, every candidate the row names. `false` when one is erased.
async fn lock_candidates(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    named: &BTreeSet<Uuid>,
    written: Option<CandidateId>,
) -> Result<bool, DbError> {
    for &id in named {
        let id = CandidateId::from_uuid(id);
        if !store::lock_named_candidate(tx, unit, id, written == Some(id)).await? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The job and the stages an application of the row writes to, locked before the number lock
/// that a candidate write takes (ADR 0024 A1). Returns the first active stage.
async fn lock_destination(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    job: JobId,
    target: PipelineStageId,
) -> Result<Option<Uuid>, DbError> {
    if repo::jobs::get_for_scoring(tx, unit, job).await?.is_none() {
        return Ok(None);
    }
    let Some(first) = repo::applications::first_active_stage(tx, unit, job).await? else {
        return Ok(None);
    };
    for stage in BTreeSet::from([first, target.as_uuid()]) {
        if repo::applications::lock_target(tx, unit, stage)
            .await?
            .is_none()
        {
            return Ok(None);
        }
    }
    Ok(Some(first))
}

async fn write_row(
    pool: &PgPool,
    settings: &CommitSettings,
    run: &Run,
    row: &Row,
    after: After,
) -> Result<Attempt, Retry> {
    let mut tx = TenantTx::begin_guarded(pool, &run.scope, settings.lock_timeout).await?;
    let attempt = in_row(&mut tx, settings, run, row, after).await?;
    if matches!(attempt, Attempt::Written(_)) {
        tx.commit().await?;
    } else {
        tx.rollback().await?;
    }
    Ok(attempt)
}

async fn in_row(
    tx: &mut TenantTx,
    settings: &CommitSettings,
    run: &Run,
    row: &Row,
    after: After,
) -> Result<Attempt, Retry> {
    let now = settings.clock.now();
    let Some(batch) = store::get(tx, run.unit, run.id).await? else {
        return Ok(Attempt::Gone);
    };
    if !commits(&batch, run.job) {
        return Ok(Attempt::Gone);
    }
    if let Some((status, failure)) = halted(&batch, now) {
        return Ok(Attempt::Halt(status, failure));
    }
    let (Some(by), Some(values)) = (batch.committed_by, row.values.as_ref()) else {
        return Ok(Attempt::Gone);
    };

    let (outcome, after_commit, notice_by_phone) = if row.preview_action == RowAction::Error {
        let outcome = refusal(row.preview_errors.clone(), row);
        let named = outcome.candidate_ids().into_iter().collect();
        if !lock_candidates(tx, run.unit, &named, None).await? {
            return Ok(Attempt::Redo);
        }
        (outcome, AfterCommit::default(), None)
    } else {
        match apply(tx, settings, run, &batch, row, values, by, now).await? {
            Some(applied) => applied,
            None => return Ok(Attempt::Redo),
        }
    };

    // The batch is locked last.
    let Some(locked) = store::lock(tx, run.unit, run.id).await? else {
        return Ok(Attempt::Gone);
    };
    if !commits(&locked, run.job) {
        return Ok(Attempt::Gone);
    }
    if let Some((status, failure)) = halted(&locked, now) {
        return Ok(Attempt::Halt(status, failure));
    }
    if !may_commit(tx, run.unit, by).await? {
        return Ok(Attempt::Halt(
            BatchStatus::Failed,
            Some(BatchFailure::PermissionRevoked),
        ));
    }
    if !store::record_outcome(tx, run.unit, run.id, row, &outcome).await? {
        return Ok(Attempt::Claimed);
    }
    match after {
        After::Next => {}
        After::Continue => enqueue(tx, run.job).await?,
        After::Complete => {
            finish(tx, &locked, BatchStatus::Completed, None, now).await?;
        }
    }
    Ok(Attempt::Written(Sent {
        notice_by_phone,
        after: after_commit,
    }))
}

/// What a decided row wrote, what is left to send, and who is owed a turn of the phone notice.
type Applied = (RowOutcome, AfterCommit, Option<CandidateId>);

/// Decides a row that the preview would not refuse, and writes it. `None` to decide it again.
#[allow(clippy::too_many_arguments)]
async fn apply(
    tx: &mut TenantTx,
    settings: &CommitSettings,
    run: &Run,
    batch: &Batch,
    row: &Row,
    values: &RowValues,
    by: UserId,
    now: Timestamp,
) -> Result<Option<Applied>, Retry> {
    let unit = run.unit;
    let expected = expected_target(tx, run, row).await?;
    let Some(before) = read(tx, settings, run, batch, row, values, expected).await? else {
        return Ok(None);
    };
    let action = before.decision.action;

    // The unit comes before the candidates.
    let controller = if action == CommittedAction::Created {
        repo::business_units::retention_for_share(tx, unit).await?
    } else {
        repo::business_units::get(tx, unit)
            .await?
            .map(|unit| (unit.country_code, unit.retention_days))
    };
    let Some((country, retention_days)) = controller else {
        return Ok(None);
    };
    let named: BTreeSet<Uuid> = before
        .existing
        .candidates
        .iter()
        .map(|candidate| candidate.id.as_uuid())
        .collect();
    let written = before
        .decision
        .plan
        .target_candidate_id
        .filter(|_| action == CommittedAction::Merged);
    if !lock_candidates(tx, unit, &named, written).await? {
        return Ok(None);
    }
    let destination = values
        .job_id
        .zip(values.stage_id)
        .filter(|_| matches!(action, CommittedAction::Created | CommittedAction::Merged));
    let first_stage = match destination {
        Some((job, stage)) => match lock_destination(tx, unit, job, stage).await? {
            Some(first) => Some(first),
            None => return Ok(None),
        },
        None => None,
    };
    // Read again under the locks.
    let Some(locked) = read(tx, settings, run, batch, row, values, expected).await? else {
        return Ok(None);
    };
    let held: BTreeSet<Uuid> = locked
        .existing
        .candidates
        .iter()
        .map(|candidate| candidate.id.as_uuid())
        .collect();
    if !same(&before.decision, &locked.decision) || !held.is_subset(&named) {
        return Ok(None);
    }
    let Decision { action, plan } = locked.decision;

    if action == CommittedAction::Error {
        let holders = held_keys(values, &locked.existing);
        return Ok(Some((changed(holders), AfterCommit::default(), None)));
    }
    let mut outcome = RowOutcome {
        action,
        errors: Vec::new(),
        warnings: plan.warnings.clone(),
        candidate_id: plan.target_candidate_id,
        application_id: None,
        applications_added: 0,
        keys_added: 0,
    };
    if action == CommittedAction::Skipped {
        return Ok(Some((outcome, AfterCommit::default(), None)));
    }

    let code_channel = locked.rules.code_channel;
    let writer = Writer {
        keys: &settings.keys,
        unit,
        actor: Actor::User(by),
        trace_id: None,
        at: now,
        code_channel,
        email: settings.email.is_some(),
        public_origin: settings.public_origin.as_deref(),
        deliver_notice: settings.deliver_notice.as_ref(),
    };
    let controller = Controller {
        country_code: &country,
        retention_days,
    };
    let mut after_commit = AfterCommit::default();
    let mut phone_added = false;
    let candidate = if action == CommittedAction::Created {
        let Some(fields) = new_fields(values) else {
            return Err(Retry::Db(DbError::Query(
                "an import row to create holds no complete values".into(),
            )));
        };
        let activity = values
            .last_activity_on
            .as_deref()
            .and_then(|date| date.parse::<Date>().ok())
            .map_or(Activity::Now, |date| Activity::At(last_activity(date, now)));
        let input = NewCandidate {
            fields: &fields,
            preferences: None,
            controller,
            created_by: CreatedBy::User(by),
            activity,
        };
        match write::create(tx, &writer, input).await {
            Ok(done) => {
                after_commit = done.after_commit;
                done.candidate.id
            }
            Err(error) => return decide_again(error),
        }
    } else {
        let Some(id) = plan.target_candidate_id else {
            return Ok(None);
        };
        let Some(current) = repo::candidates::get_for_update(tx, unit, id).await? else {
            return Ok(None);
        };
        let Some(stored) = current.fields() else {
            return Ok(None);
        };
        let (fields, added) = with_missing_keys(&stored, values);
        if added > 0 {
            let change = Change {
                current: &current,
                stored: &stored,
                fields: &fields,
                preferences: None,
                controller,
                activity: Activity::Keep,
                resumes: Some(settings.resumes.as_ref()),
            };
            match write::update(tx, &writer, change).await {
                Ok(done) => after_commit = done.after_commit,
                Err(error) => return decide_again(error),
            }
            outcome.keys_added = added;
            phone_added = stored.phone.is_none() && fields.phone.is_some();
        }
        id
    };
    outcome.candidate_id = Some(candidate);

    let applied = locked
        .existing
        .candidates
        .iter()
        .find(|held| held.id == candidate)
        .is_some_and(|held| {
            values
                .job_id
                .is_some_and(|job| held.applications.contains_key(&job))
        });
    if let (Some((job, stage)), Some(first)) = (destination, first_stage)
        && !applied
    {
        match add_application(tx, unit, candidate, (job, first, stage), by, now).await {
            Ok(id) => {
                outcome.application_id = Some(id);
                outcome.applications_added = 1;
            }
            Err(
                ApplicationError::Exists(_)
                | ApplicationError::JobState(_)
                | ApplicationError::ArchivedTarget,
            ) => return Ok(None),
            Err(error) => return Err(error.into()),
        }
    }
    let notice_by_phone = (action == CommittedAction::Created || phone_added).then_some(candidate);
    Ok(Some((outcome, after_commit, notice_by_phone)))
}

/// A lost race for a key is decided again; anything else is the job's retry.
fn decide_again<T>(error: CandidateWriteError) -> Result<Option<T>, Retry> {
    match error {
        CandidateWriteError::Database(error) => Err(error.into()),
        CandidateWriteError::KeyHeld(_)
        | CandidateWriteError::KeyRaced
        | CandidateWriteError::NotFound
        | CandidateWriteError::ResumeStored => Ok(None),
    }
}

/// Creates the application in the first active stage and moves it to the mapped one, as a person
/// would, without automations.
async fn add_application(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    (job, first, stage): (JobId, Uuid, PipelineStageId),
    by: UserId,
    now: Timestamp,
) -> Result<ApplicationId, ApplicationError> {
    let intake = Intake {
        job,
        candidate,
        created_by: CreatedBy::User(by),
        dispatch: Dispatch::Skip,
        source: "staff",
        referral_link: None,
        trace_id: None,
        at: now,
    };
    let id =
        applications::create_with_activity(tx, unit, intake, Activity::Keep, &NoStageEntry).await?;
    if stage.as_uuid() != first {
        let rows = repo::applications::move_rows(tx, unit, &[id.as_uuid()], false).await?;
        let revision = rows.first().ok_or(ApplicationError::NotFound)?.revision;
        let movement = Move {
            job: None,
            to_stage: stage,
            items: vec![MoveItem {
                application: id,
                from_stage: PipelineStageId::from_uuid(first),
                expected_revision: revision,
            }],
            moved_by: CreatedBy::User(by),
            trace_id: None,
            at: now,
            candidate_message_provenance: None,
        };
        let effects = MoveEffects {
            dispatch: Dispatch::Skip,
            activity: Activity::Keep,
        };
        applications::move_stage_with(tx, unit, movement, effects, Actor::User(by), &NoStageEntry)
            .await?;
    }
    Ok(id)
}

/// The record a row creates, from its normalized values.
fn new_fields(values: &RowValues) -> Option<ValidCandidate> {
    Some(ValidCandidate {
        full_name: values.full_name.clone()?,
        email: values.email.clone(),
        phone: values.phone.clone(),
        tax_id: tax_id(values),
        linkedin_url: values.linkedin_url.clone(),
        postal_code: None,
        country: values.country_code.as_deref().and_then(CountryCode::parse),
        locale: values.locale.as_deref().and_then(NoticeLocale::parse)?,
    })
}

fn tax_id(values: &RowValues) -> Option<StoredTaxId> {
    let tax = values.tax_id.as_ref()?;
    let digest = Digest::from_bytes(&hex::decode(&tax.digest).ok()?)?;
    Some(StoredTaxId {
        kind: tax.kind.clone(),
        digest,
    })
}

/// The stored fields with each key of the row that the candidate lacks, and how many those are.
/// Nothing stored changes.
fn with_missing_keys(stored: &ValidCandidate, values: &RowValues) -> (ValidCandidate, u32) {
    let mut fields = stored.clone();
    let mut added = BTreeMap::new();
    if fields.email.is_none() && values.email.is_some() {
        fields.email.clone_from(&values.email);
        added.insert("email", ());
    }
    if fields.phone.is_none() && values.phone.is_some() {
        fields.phone.clone_from(&values.phone);
        added.insert("phone", ());
    }
    if fields.linkedin_url.is_none() && values.linkedin_url.is_some() {
        fields.linkedin_url.clone_from(&values.linkedin_url);
        added.insert("linkedin_url", ());
    }
    if fields.tax_id.is_none()
        && let Some(tax) = tax_id(values)
    {
        fields.tax_id = Some(tax);
        added.insert("tax_id", ());
    }
    (fields, u32::try_from(added.len()).unwrap_or(u32::MAX))
}

/// The first turn of the notices, after the row's commit. Their sweeps cover a crash here.
async fn send(pool: &PgPool, settings: &CommitSettings, run: &Run, sent: Sent) {
    if let Some(sender) = &settings.email {
        for (id, message) in sent.after.key_notices {
            if key_notices::send(
                pool,
                run.organization,
                settings.clock.as_ref(),
                sender.as_ref(),
                id,
                message,
                settings.lock_timeout,
            )
            .await
            .is_err()
            {
                tracing::warn!("key change notice outcome awaits audit recovery");
            }
        }
    }
    if let (Some(lane), Some(candidate)) = (&settings.phone, sent.notice_by_phone)
        && lane.channel.is_configured(run.organization)
        && crate::identity::notice::process_candidate(pool, lane, run.organization, candidate)
            .await
            .is_err()
    {
        tracing::warn!("privacy notice by phone awaits its sweep");
    }
}
