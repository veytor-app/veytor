//! Ordinary durable queue contracts shared by tenant producers and workers.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::db::DbError;

/// Decode the separate 32-byte queue producer credential.
pub fn parse_producer_key(value: &str) -> Option<[u8; 32]> {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    if value.len() != 43 {
        return None;
    }
    let mut key = [0; 32];
    URL_SAFE_NO_PAD.decode_slice(value, &mut key).ok()?;
    Some(key)
}

pub mod cutover;
mod protected;
mod resumes;
mod stage_entry;
mod webhooks;
mod worker;
pub use protected::{
    OrdinaryQueue, PROTECTED_QUEUE_SQL, ProtectedQueueRuntime, QUEUE_AUTHORITY_SQL, QueueLease,
};
pub use resumes::{
    EVALUATE_FIT_QUEUE, EXPLAIN_FIT_QUEUE, Enqueued, EnqueuedIfAbsent, EvaluateFitInput,
    ExplainFitInput, Liveness, PARSE_RESUME_QUEUE, PURGE_AI_DERIVED_QUEUE, ParseResumeInput,
    PurgeAiDerivedInput, RECOVER_RESCORE_QUEUE, RECOVER_RESUMES_QUEUE, REEVALUATE_FIT_QUEUE,
    RESCORE_APPLICATION_QUEUE, RESCORE_JOB_QUEUE, RESCORE_ORGANIZATION_QUEUE, RecoverResumesInput,
    ReevaluateFitInput, RescoreJobInput, RescoreOrganizationInput, ResumeQueue, purge_retry_policy,
};
pub use stage_entry::{
    LegacyStageEntryRecovery, ProtectedAssessmentQueue, ProtectedStageEntryQueue,
    StageEntryProducer, StageEntryPurpose,
};

/// Underway queue for ordinary stage-entry automation runs (ADR 0008 §2).
pub const STAGE_ENTRY_QUEUE: &str = "pipeline.stage_entry";

/// Canonical stage-entry work identity. No candidate data is carried in the queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageEntryInput {
    pub organization_id: Uuid,
    pub transition_id: Uuid,
}

/// Transactional stage-entry producer. The caller retains ownership of its tenant transaction.
pub trait StageEntryQueue: Send + Sync {
    fn enqueue<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a StageEntryInput,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>>;

    /// [`Self::enqueue`] for every input. The production queues override it with statements whose
    /// number does not grow with the inputs.
    fn enqueue_all<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        inputs: &'a [StageEntryInput],
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>> {
        Box::pin(async move {
            for input in inputs {
                self.enqueue(&mut *connection, input).await?;
            }
            Ok(())
        })
    }
}

/// Read-only recovery eligibility for a single tenant's typed transition.
pub trait StageEntryRecovery: Send + Sync {
    fn recovery_eligible<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a StageEntryInput,
    ) -> Pin<Box<dyn Future<Output = Result<bool, DbError>> + Send + 'a>>;
}

/// The producer of a write that runs no automation
/// ([`crate::pipeline::applications::Dispatch::Skip`]): it is never called, and refuses if it is.
pub struct NoStageEntry;

impl StageEntryQueue for NoStageEntry {
    fn enqueue<'a>(
        &'a self,
        _connection: &'a mut PgConnection,
        _input: &'a StageEntryInput,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>> {
        Box::pin(async { Err(DbError::Query("this write runs no automation".into())) })
    }
}

impl StageEntryRecovery for NoStageEntry {
    fn recovery_eligible<'a>(
        &'a self,
        _connection: &'a mut PgConnection,
        _input: &'a StageEntryInput,
    ) -> Pin<Box<dyn Future<Output = Result<bool, DbError>> + Send + 'a>> {
        Box::pin(async { Ok(false) })
    }
}

impl crate::pipeline::automations::StageEntryDispatch for NoStageEntry {}

/// The identity of one outbound screening message to deliver (async screening spec §7.8). No
/// recipient and no body are carried in the queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageDeliveryInput {
    pub organization_id: Uuid,
    pub message_id: Uuid,
}

/// Transactional producer of `messaging.deliver`. The caller keeps its tenant transaction.
pub trait MessageDeliveryQueue: Send + Sync {
    fn enqueue<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a MessageDeliveryInput,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>>;

    /// Whether a `messaging.deliver` task of this message is pending, running, or retrying.
    fn is_live<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a MessageDeliveryInput,
    ) -> Pin<Box<dyn Future<Output = Result<bool, DbError>> + Send + 'a>>;
}

/// Identity of an assessment issuance. Delivery derives the credential at handoff.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssessmentInvitation {
    pub organization_id: Uuid,
    pub submission_id: Uuid,
    pub signing_generation: i64,
    pub link_version: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssessmentFinalization {
    pub organization_id: Uuid,
    pub submission_id: Uuid,
}

pub trait AssessmentQueue: Send + Sync {
    /// Check the exact issuance using the same queue layout as the producer.
    fn recovery_eligible<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: AssessmentInvitation,
    ) -> Pin<Box<dyn Future<Output = Result<bool, DbError>> + Send + 'a>>;

    fn invite<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: AssessmentInvitation,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>>;

    fn finalize<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: AssessmentFinalization,
        cutoff: jiff::Timestamp,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>>;
}

/// The identity of one email of an offer to deliver (offers spec §7.8). No address, no link, and
/// no body are carried in the queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct OfferEmailInput {
    pub organization_id: Uuid,
    pub email_id: Uuid,
}

/// Transactional producer of `offers.email`. The caller keeps its tenant transaction.
pub trait OfferEmailQueue: Send + Sync {
    fn enqueue<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a OfferEmailInput,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>>;
}

/// The identity of one booked interview whose provider event to write (interview scheduling spec
/// §7.6 step 3). No name, title, or address is carried in the queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CalendarSyncInput {
    pub organization_id: Uuid,
    pub event_id: Uuid,
}

/// Transactional producer of `scheduling.calendar_sync`. The caller keeps its tenant transaction.
pub trait CalendarSyncQueue: Send + Sync {
    fn enqueue<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a CalendarSyncInput,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>>;
}

/// Which of its texts an interview message to the candidate is (interview scheduling spec §7.9).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SchedulingMessage {
    Confirmation,
    Rescheduled,
    Cancelled,
    CancelledByTeam,
    /// A notice to the link's creator: an event could not be written to the calendar.
    SyncFailed,
    /// A notice to the interviewer: an event of an erased candidate is still in the calendar.
    ManualCleanup,
    /// A notice to the interviewer: an event may still be in the calendar.
    Unverified,
}

/// One interview message to deliver to the candidate. The job reads the event, the recipient,
/// and the channel itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchedulingMessageInput {
    pub organization_id: Uuid,
    pub event_id: Uuid,
    pub message: SchedulingMessage,
}

/// Transactional producer of the candidate's interview messages. The caller keeps its tenant
/// transaction.
pub trait SchedulingMessageQueue: Send + Sync {
    fn enqueue<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a SchedulingMessageInput,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>>;
}

/// The identity of one scheduling invitation to deliver (interview scheduling spec §7.4). The
/// job reads the link, the recipient, and the version itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchedulingInvitationInput {
    pub organization_id: Uuid,
    pub link_id: Uuid,
}

/// Transactional producer of `scheduling.invitation`. The caller keeps its tenant transaction.
pub trait SchedulingInvitationQueue: Send + Sync {
    fn enqueue<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a SchedulingInvitationInput,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>>;
}

/// The identity of one screening turn to handle (async screening spec §7.9). The job runs for
/// the latest counted message of the turn only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreeningTurnInput {
    pub organization_id: Uuid,
    pub session_id: Uuid,
    pub turn: i32,
    pub trigger_message_id: Uuid,
}

/// Transactional producer of `screening.turn`, which the implementation delays by the debounce.
pub trait ScreeningTurnQueue: Send + Sync {
    fn enqueue<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a ScreeningTurnInput,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>>;
}

/// Execution and retry policy for an entire stage-entry task. Recipient deliveries keep their
/// own independent attempt limit in the pipeline domain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StageEntryPolicy {
    execution_budget: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the stage-entry send deadline cannot be represented as a queue execution budget")]
pub struct InvalidStageEntryDeadline;

impl StageEntryPolicy {
    const MAX_ATTEMPTS: i32 = 6;
    const INITIAL_RETRY_SECONDS: u64 = 30;
    const MAX_RETRY_SECONDS: u64 = 900;
    const MAX_RECIPIENTS: u32 = 100;
    const CLAIM_MARGIN: Duration = Duration::from_secs(30);
    const TRANSITION_SETUP: Duration = Duration::from_secs(60);

    pub fn new(
        send_deadline: Duration,
        lock_timeout: Duration,
    ) -> Result<Self, InvalidStageEntryDeadline> {
        if send_deadline.is_zero() {
            return Err(InvalidStageEntryDeadline);
        }
        // Each recipient may need claim, audit evidence, and fenced result transactions.
        // Include the claim margin and eight lock waits, plus transition setup.
        let lock_budget = lock_timeout
            .checked_mul(8)
            .ok_or(InvalidStageEntryDeadline)?;
        let execution_budget = send_deadline
            .checked_add(Self::CLAIM_MARGIN)
            .and_then(|duration| duration.checked_add(lock_budget))
            .and_then(|duration| duration.checked_mul(Self::MAX_RECIPIENTS))
            .and_then(|duration| duration.checked_add(Self::TRANSITION_SETUP))
            .filter(|duration| duration.as_micros() <= i64::MAX as u128)
            .ok_or(InvalidStageEntryDeadline)?;
        Ok(Self { execution_budget })
    }

    pub const fn max_attempts(self) -> i32 {
        Self::MAX_ATTEMPTS
    }

    /// Delay after the numbered attempt fails. Underway charges attempts starting at one.
    pub fn retry_delay(self, attempt: u32) -> Duration {
        let seconds = Self::INITIAL_RETRY_SECONDS
            .saturating_mul(2_u64.saturating_pow(attempt.saturating_sub(1)))
            .min(Self::MAX_RETRY_SECONDS);
        Duration::from_secs(seconds)
    }

    pub const fn execution_budget(self) -> Duration {
        self.execution_budget
    }

    pub fn retry_policy(self) -> underway::task::RetryPolicy {
        underway::task::RetryPolicy::builder()
            .max_attempts(Self::MAX_ATTEMPTS)
            .initial_interval_ms((Self::INITIAL_RETRY_SECONDS * 1000) as i32)
            .max_interval_ms((Self::MAX_RETRY_SECONDS * 1000) as i32)
            .backoff_coefficient(2.0)
            .build()
    }
}

pub use webhooks::ProtectedWebhookQueue;
pub use worker::{
    AssessmentHandler, AssessmentWork, DeterministicQueue, QueueBackend, QueueHandler, RunOutcome,
    run_assessment, run_one,
};

/// The reminder a `scheduling.reminder` job sends (ADR 0023 A6). IDs only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchedulingReminderInput {
    pub organization_id: Uuid,
    pub reminder_id: Uuid,
}

/// Enqueues a reminder on the caller's transaction, to run after `delay`.
pub trait SchedulingReminderQueue: Send + Sync {
    fn enqueue_after<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a SchedulingReminderInput,
        delay: std::time::Duration,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>>;
}
