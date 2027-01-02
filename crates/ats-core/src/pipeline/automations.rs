//! Durable stage-entry automation runs (ADR 0008 §2).

use std::{
    future::Future,
    pin::Pin,
    time::{Duration, Instant},
};

use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::db::DbError;
use crate::ids::{BusinessUnitId, StageTransitionId};
use crate::repo;
use crate::tenancy::{TenantScope, TenantTx};

use crate::ai::Clock;
use crate::auth::UserStatus;
use crate::auth::permissions::{Permissions, UnitPermission};
use crate::email::{EmailError, EmailSender, IdempotencyKey, Mailbox, OutboundEmail};
use crate::ids::{OrganizationId, UserId};
use crate::pipeline::stages::Automation;
use crate::privacy::audit::{Actor, AuditEvent, AutomationEmailOutcome, NewAuditEntry, Subject};
use crate::repo::stage_automation_runs::{self as runs, Run, Work};

pub use crate::queue::{
    StageEntryInput, StageEntryPolicy, StageEntryProducer, StageEntryPurpose, StageEntryQueue,
    StageEntryRecovery,
};

pub const STAGE_ENTRY_JOB: &str = crate::queue::STAGE_ENTRY_QUEUE;

/// Preserve the database error classification across the Underway job wrapper.
pub fn queue_error(error: underway::job::Error) -> DbError {
    match error {
        underway::job::Error::Database(error)
        | underway::job::Error::Queue(underway::queue::Error::Database(error))
        | underway::job::Error::Task(underway::task::Error::Database(error)) => error.into(),
        other => DbError::Query(Box::new(other)),
    }
}

/// Enqueues one run of `job` for each input, with one multi-row insert.
///
/// Underway batches tasks but not jobs, so this builds the job state that `Job::enqueue` would:
/// the first step, with a new job run ID. Returns those IDs, in the order of the inputs.
pub async fn enqueue_job(
    connection: &mut PgConnection,
    job: &underway::Job<StageEntryInput, ()>,
    inputs: &[StageEntryInput],
) -> Result<Vec<Uuid>, DbError> {
    type State = <underway::Job<StageEntryInput, ()> as underway::Task>::Input;
    let ids: Vec<_> = inputs.iter().map(|_| Uuid::new_v4()).collect();
    let states = inputs
        .iter()
        .zip(&ids)
        .map(|(input, id)| {
            serde_json::from_value::<State>(serde_json::json!({
                "step_input": input,
                "step_index": 0,
                "job_id": id,
            }))
        })
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| DbError::Query(Box::new(error)))?;
    job.queue()
        .enqueue_multi(connection, job, &states)
        .await
        .map_err(|error| queue_error(underway::job::Error::Queue(error)))?;
    Ok(ids)
}

/// The producer side of a stage-entry queue: enqueue, recovery eligibility and, for the
/// protected layout, the single-use permit that the trusted domain operation records after its
/// own authorization checks and immediately before the enqueue on the same transaction.
pub trait StageEntryDispatch: StageEntryQueue + StageEntryRecovery {
    /// Records the permit for `purpose`. The single-role layout needs none.
    fn authorize<'a>(
        &'a self,
        _connection: &'a mut PgConnection,
        _input: &'a StageEntryInput,
        _purpose: StageEntryPurpose,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }

    /// [`Self::authorize`] for every input. A layout that records permits overrides it to do so
    /// in one statement.
    fn authorize_all<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        inputs: &'a [StageEntryInput],
        purpose: StageEntryPurpose,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>> {
        Box::pin(async move {
            for input in inputs {
                self.authorize(&mut *connection, input, purpose).await?;
            }
            Ok(())
        })
    }
}

/// Inserts the runs of the transitions and enqueues one task for each transition.
pub(crate) async fn enqueue(
    tx: &mut TenantTx,
    queue: &dyn StageEntryDispatch,
    unit: BusinessUnitId,
    transitions: &[StageTransitionId],
    at: jiff::Timestamp,
    purpose: StageEntryPurpose,
) -> Result<(), DbError> {
    if transitions.is_empty() {
        return Ok(());
    }
    repo::stage_automation_runs::insert(tx, unit, transitions, at).await?;
    let inputs: Vec<_> = transitions
        .iter()
        .map(|transition| StageEntryInput {
            organization_id: tx.organization_id().as_uuid(),
            transition_id: transition.as_uuid(),
        })
        .collect();
    queue.authorize_all(tx.conn(), &inputs, purpose).await?;
    queue.enqueue_all(tx.conn(), &inputs).await
}

const MAX_ATTEMPTS: i32 = 5;
const CLAIM_MARGIN: Duration = Duration::from_secs(30);
const RECOVERY_AGE: Duration = Duration::from_secs(15 * 60);

pub struct Delivery<'a> {
    /// Present only when the worker can issue an assessment link.
    pub assessments: Option<&'a dyn crate::queue::AssessmentQueue>,
    pub sender: Option<&'a dyn EmailSender>,
    pub clock: &'a dyn Clock,
    pub public_origin: Option<&'a str>,
    pub lock_timeout: Duration,
    pub send_deadline: Duration,
    /// Monotonic time, independent of the wall clock used for stored timestamps.
    pub monotonic: &'a (dyn Fn() -> Instant + Sync),
}

#[derive(Debug, thiserror::Error)]
pub enum DeliveryError {
    #[error("stage entry delivery needs a retry")]
    Retry,
    #[error(transparent)]
    Database(#[from] DbError),
}

/// Recheck the same unit permissions used when an automation is saved.
pub async fn recipient_can_read(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: UserId,
) -> Result<bool, DbError> {
    let Some(user) = repo::users::get(tx, id).await? else {
        return Ok(false);
    };
    if user.status != UserStatus::Active {
        return Ok(false);
    }
    let memberships = repo::memberships::for_user(tx, id).await?;
    let permissions = Permissions::for_user(user.org_role, &memberships);
    Ok(permissions.has_in(unit, UnitPermission::ApplicationsRead)
        && permissions.has_in(unit, UnitPermission::CandidatesPiiRead))
}

/// Each run has its own claim and result transaction. One failure never starves later runs.
pub async fn run_transition(
    pool: &PgPool,
    delivery: &Delivery<'_>,
    input: StageEntryInput,
) -> Result<(), DeliveryError> {
    let scope = TenantScope::new(OrganizationId::from_uuid(input.organization_id));
    let mut tx = TenantTx::begin_guarded(pool, &scope, delivery.lock_timeout).await?;
    let work = runs::work(&mut tx, input.transition_id).await?;
    tx.commit().await?;
    let mut unfinished = false;
    for item in work {
        if !matches!(
            deliver_one(pool, &scope, delivery, input.transition_id, &item).await,
            Ok(true)
        ) {
            unfinished = true;
        }
    }
    if unfinished {
        return Err(DeliveryError::Retry);
    }
    Ok(())
}

async fn deliver_one(
    pool: &PgPool,
    scope: &TenantScope,
    delivery: &Delivery<'_>,
    transition: Uuid,
    work: &Work,
) -> Result<bool, DbError> {
    let mut tx = TenantTx::begin_guarded(pool, scope, delivery.lock_timeout).await?;
    if work.has_recipient {
        // Team role, membership and deactivation writes hold this same lock.
        // Take it before candidate/run locks, and hold it through the claim commit.
        repo::organizations::lock(&mut tx).await?;
    }
    let candidate = if work.assessment {
        repo::candidates::get_for_update(&mut tx, work.business_unit_id, work.candidate_id).await?
    } else {
        repo::candidates::get_for_share(&mut tx, work.business_unit_id, work.candidate_id).await?
    }
    .ok_or_else(|| DbError::Query("automation candidate missing".into()))?;
    if work.assessment {
        // Match staff issuance's candidate → application → run order.
        const APPLICATION: &str = "SELECT id FROM applications WHERE /*tenant*/organization_id=$1
            AND business_unit_id=$2 AND id=$3 AND candidate_id=$4 FOR SHARE";
        sqlx::query(&repo::tenant_sql(APPLICATION))
            .bind(tx.organization_id().as_uuid())
            .bind(work.business_unit_id.as_uuid())
            .bind(work.application_id)
            .bind(work.candidate_id.as_uuid())
            .fetch_one(tx.conn())
            .await?;
    }
    let source = runs::source_result(&mut tx, work, transition, candidate.email.as_deref()).await?;
    let Some(run) = runs::lock_deliverable(&mut tx, work.id).await? else {
        // A void or another delivery can finish the run after the work list was read.
        return Ok(!runs::unfinished(&mut tx, work.id).await?);
    };
    if source.is_some_and(|(voided, _)| voided) {
        runs::end_locked(
            &mut tx,
            work.id,
            "skipped",
            Some("result_voided"),
            delivery.clock.now(),
        )
        .await?;
        tx.commit().await?;
        return Ok(true);
    }
    if source.is_some_and(|(_, matches)| !matches)
        || (work.assessment && delivery.assessments.is_none())
    {
        tx.commit().await?;
        return Ok(true);
    }
    let skip = if candidate.anonymized_at.is_some() {
        Some("candidate_erased")
    } else if runs::latest(&mut tx, work).await? != Some(transition) {
        Some("stage_left")
    } else {
        match run.automation_json.0 {
            Automation::SendCandidateEmail { .. } if candidate.email.is_none() => Some("no_email"),
            Automation::NotifyUsers { .. } => {
                let recipient = run.recipient_user_id.map(UserId::from_uuid);
                match recipient {
                    Some(id) if recipient_can_read(&mut tx, work.business_unit_id, id).await? => {
                        None
                    }
                    _ => Some("no_recipient"),
                }
            }
            Automation::SendAssessment { .. } | Automation::SendCandidateEmail { .. } => None,
        }
    };
    if let Some(reason) = skip {
        runs::end_locked(
            &mut tx,
            work.id,
            "skipped",
            Some(reason),
            delivery.clock.now(),
        )
        .await?;
        tx.commit().await?;
        return Ok(true);
    }
    if let Automation::SendAssessment {
        template_id,
        passing_score,
        advance_to_stage_id,
        expires_in_days,
        ..
    } = run.automation_json.0
    {
        use crate::assessments::{
            staff::{self, AutomationSend, SendSettings, StaffError},
            templates::TemplateError,
        };
        let queue = delivery
            .assessments
            .ok_or_else(|| DbError::Query("assessment producer missing".into()))?;
        let request = AutomationSend {
            unit: work.business_unit_id,
            application: work.application_id,
            run: work.id,
            transition,
            settings: SendSettings {
                template: crate::ids::AssessmentTemplateId::from_uuid(template_id),
                time_limit_minutes: None,
                passing_score,
                advance_to_stage_id,
                expires_in_days: Some(expires_in_days),
            },
        };
        let outcome = match staff::send_automation(&mut tx, queue, request).await {
            Ok(_) => None,
            Err(StaffError::AlreadySent(_)) => Some("already_sent"),
            Err(StaffError::Template(TemplateError::Archived | TemplateError::NotFound)) => {
                Some("template_archived")
            }
            Err(StaffError::Template(TemplateError::Blocked(_))) => Some("compliance_blocked"),
            Err(StaffError::Held | StaffError::Invalid(_, _)) => Some("stage_left"),
            Err(
                StaffError::Database(error) | StaffError::Template(TemplateError::Database(error)),
            ) => return Err(error),
            Err(error) => return Err(DbError::Query(Box::new(error))),
        };
        let status = if outcome.is_some() { "skipped" } else { "sent" };
        runs::end_locked(&mut tx, work.id, status, outcome, delivery.clock.now()).await?;
        tx.commit().await?;
        return Ok(true);
    }
    if run.attempts >= MAX_ATTEMPTS {
        runs::end_locked(
            &mut tx,
            work.id,
            "failed",
            Some("send_failed"),
            delivery.clock.now(),
        )
        .await?;
        tx.commit().await?;
        return Ok(true);
    }

    let message = render_email(&mut tx, delivery, work, &run, &candidate).await?;
    // Measure conservatively from before the claim statement, including commit latency.
    let claimed_at = (delivery.monotonic)();
    let (token, remaining) =
        runs::claim(&mut tx, work.id, delivery.send_deadline + CLAIM_MARGIN).await?;
    tx.commit().await?;
    let claim_budget = Duration::from_secs_f64(remaining.max(0.0));
    if (delivery.monotonic)()
        .saturating_duration_since(claimed_at)
        .saturating_add(delivery.send_deadline)
        >= claim_budget
    {
        return Ok(false);
    }

    let sent = match (delivery.sender, message) {
        (Some(sender), Ok(message)) => matches!(
            tokio::time::timeout(delivery.send_deadline, sender.send(message)).await,
            Ok(Ok(_))
        ),
        _ => false,
    };
    if sent {
        // Audit evidence commits independently of the fenced result update.
        loop {
            match record_send(pool, scope, delivery, transition, work, token).await {
                Err(DbError::LockTimeout)
                    if (delivery.monotonic)()
                        .saturating_duration_since(claimed_at)
                        .saturating_add(delivery.lock_timeout)
                        < claim_budget =>
                {
                    continue;
                }
                result => {
                    result?;
                    break;
                }
            }
        }
    }
    let mut tx = TenantTx::begin_guarded(pool, scope, delivery.lock_timeout).await?;
    let finished = runs::finish(&mut tx, work.id, token, sent, delivery.clock.now()).await?;
    tx.commit().await?;
    Ok(finished)
}

async fn record_send(
    pool: &PgPool,
    scope: &TenantScope,
    delivery: &Delivery<'_>,
    transition: Uuid,
    work: &Work,
    token: Uuid,
) -> Result<(), DbError> {
    let mut tx = TenantTx::begin_guarded(pool, scope, delivery.lock_timeout).await?;
    let candidate =
        repo::candidates::get_for_share(&mut tx, work.business_unit_id, work.candidate_id)
            .await?
            .ok_or_else(|| DbError::Query("automation candidate missing".into()))?;
    let outcome = if candidate.anonymized_at.is_some() {
        AutomationEmailOutcome::SentAfterErasure
    } else if runs::owns_claim(&mut tx, work.id, token).await? {
        AutomationEmailOutcome::Sent
    } else {
        AutomationEmailOutcome::SentSuperseded
    };
    repo::audit_logs::append(
        &mut tx,
        &NewAuditEntry {
            business_unit_id: Some(work.business_unit_id),
            actor: Actor::System,
            subject: Subject::Candidate(work.candidate_id),
            event: AuditEvent::AutomationEmailSent {
                run_id: work.id,
                transition_id: transition,
                automation_id: work.automation_id,
                outcome,
            },
            trace_id: None,
            occurred_at: delivery.clock.now(),
        },
    )
    .await?;
    tx.commit().await
}

/// The `en-US` label of a default stage, for server-side text (spec `pipeline-and-scorecards`
/// §3). A key without a label stays as it is.
pub(crate) fn default_stage_label(key: &str) -> &str {
    match key {
        "applied" => "Applied",
        "screening" => "Screening",
        "interview" => "Interview",
        "offer" => "Offer",
        "hired" => "Hired",
        "rejected" => "Rejected",
        other => other,
    }
}

async fn render_email(
    tx: &mut TenantTx,
    delivery: &Delivery<'_>,
    work: &Work,
    run: &Run,
    candidate: &repo::candidates::Candidate,
) -> Result<Result<OutboundEmail, EmailError>, DbError> {
    let job = repo::jobs::get(tx, work.business_unit_id, work.job_id)
        .await?
        .ok_or_else(|| DbError::Query("automation job missing".into()))?;
    let candidate_name = candidate.full_name.as_deref().unwrap_or("");
    let job_title = &job.content.title;
    let (address, subject, body) = match &run.automation_json.0 {
        Automation::SendAssessment { .. } => {
            return Err(DbError::Query(
                "assessments have no stage-entry email".into(),
            ));
        }
        Automation::SendCandidateEmail { subject, body, .. } => {
            let unit = repo::business_units::get(tx, work.business_unit_id)
                .await?
                .ok_or_else(|| DbError::Query("automation business unit missing".into()))?;
            let organization = repo::organizations::current(tx)
                .await?
                .ok_or_else(|| DbError::Query("automation organization missing".into()))?;
            let company_name = unit
                .branding_config
                .display_name
                .as_deref()
                .unwrap_or(&organization.name);
            (
                candidate.email.clone().unwrap_or_default(),
                substitute(subject, candidate_name, job_title, company_name),
                substitute(body, candidate_name, job_title, company_name),
            )
        }
        Automation::NotifyUsers { message, .. } => {
            let Some(recipient) = run.recipient_user_id else {
                return Ok(Err(EmailError::InvalidAddress));
            };
            let user = repo::users::get(tx, UserId::from_uuid(recipient))
                .await?
                .ok_or_else(|| DbError::Query("automation recipient missing".into()))?;
            let stage =
                repo::pipeline::get_stage(tx, work.business_unit_id, work.job_id, work.to_stage_id)
                    .await?
                    .ok_or_else(|| DbError::Query("automation stage missing".into()))?;
            let stage_name = stage
                .name
                .as_deref()
                .or_else(|| stage.default_key.as_deref().map(default_stage_label))
                .unwrap_or("");
            let Some(origin) = delivery.public_origin else {
                return Ok(Err(EmailError::NotConfigured));
            };
            let origin = origin.trim_end_matches('/');
            (
                user.email,
                format!("Application entered {stage_name}"),
                format!(
                    "{candidate_name} entered {stage_name} for {job_title}.\n\n{}\n\n{origin}/jobs/{}/pipeline?application_id={}",
                    message.as_deref().unwrap_or(""),
                    work.job_id,
                    work.application_id
                ),
            )
        }
    };
    // Candidate names and titles are plain text; fold controls before constructing a header.
    let subject: String = subject
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .take(crate::email::MAX_SUBJECT_CHARS)
        .collect();
    Ok(Mailbox::new(&address).and_then(|recipient| {
        OutboundEmail::new(
            vec![recipient],
            subject,
            body,
            IdempotencyKey::new(&work.id.to_string())?,
        )
    }))
}

fn substitute(mut template: &str, candidate: &str, job: &str, company: &str) -> String {
    let mut output = String::new();
    while let Some((prefix, rest)) = template.split_once("{{") {
        output.push_str(prefix);
        let Some((key, remaining)) = rest.split_once("}}") else {
            output.push_str("{{");
            output.push_str(rest);
            return output;
        };
        match key {
            "candidate_name" => output.push_str(candidate),
            "job_title" => output.push_str(job),
            "company_name" => output.push_str(company),
            _ => {
                output.push_str("{{");
                output.push_str(key);
                output.push_str("}}");
            }
        }
        template = remaining;
    }
    output.push_str(template);
    output
}

/// Recover lost jobs without reading candidate data under system scope.
pub async fn recover(
    pool: &PgPool,
    clock: &dyn Clock,
    queue: &dyn StageEntryDispatch,
    lock_timeout: Duration,
) -> Result<(), DbError> {
    let cutoff = clock
        .now()
        .checked_sub(RECOVERY_AGE)
        .map_err(|_| DbError::Query("automation recovery timestamp out of range".into()))?;
    let mut failed = false;
    for organization_id in runs::organizations_due(pool, cutoff).await? {
        if recover_organization(pool, queue, lock_timeout, cutoff, organization_id)
            .await
            .is_err()
        {
            failed = true;
        }
    }
    if failed {
        return Err(DbError::Query("automation recovery incomplete".into()));
    }
    Ok(())
}

async fn recover_organization(
    pool: &PgPool,
    queue: &dyn StageEntryDispatch,
    lock_timeout: Duration,
    cutoff: jiff::Timestamp,
    organization_id: Uuid,
) -> Result<(), DbError> {
    let scope = TenantScope::new(OrganizationId::from_uuid(organization_id));
    let mut tx = TenantTx::begin_guarded(pool, &scope, lock_timeout).await?;
    for transition_id in runs::due(&mut tx, cutoff).await? {
        let input = StageEntryInput {
            organization_id,
            transition_id,
        };
        if !queue.recovery_eligible(tx.conn(), &input).await? {
            continue;
        }
        queue
            .authorize(tx.conn(), &input, StageEntryPurpose::Recovery)
            .await?;
        queue.enqueue(tx.conn(), &input).await?;
    }
    tx.commit().await
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    proptest! {
        #[test]
        fn placeholder_values_are_never_interpreted_as_templates(
            candidate in ".*", title in ".*", company in ".*",
        ) {
            let template = "{{candidate_name}} / {{job_title}} / {{company_name}}";
            prop_assert_eq!(
                substitute(template, &candidate, &title, &company),
                format!("{candidate} / {title} / {company}")
            );
        }
    }

    #[test]
    fn a_claim_outlasts_the_provider_deadline() {
        assert_eq!(CLAIM_MARGIN, Duration::from_secs(30));
    }
}
