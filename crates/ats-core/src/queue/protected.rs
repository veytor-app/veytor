//! Restricted serving adapter for the fixed ordinary queue operations.

use std::time::Duration;

use serde_json::Value;
use sqlx::{PgPool, postgres::types::PgInterval};
use uuid::Uuid;

use crate::db::DbError;

/// The migration identity installs these definitions only in protected deployments.
pub const PROTECTED_QUEUE_SQL: &str = include_str!("protected.sql");
/// The independent authority administrator installs these definitions in its separate database.
pub const QUEUE_AUTHORITY_SQL: &str = include_str!("authority.sql");

/// Ordinary queues; assessment admission and maintenance have separate contracts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrdinaryQueue {
    Noop,
    PurgeRateWindows,
    DeleteObjects,
    SweepOrganization,
    RetentionSweep,
    RecoverKeyNotices,
    DeliverNotice,
    DeleteDueObjects,
    EnqueueDueDeletions,
    StageEntry,
    MessageDelivery,
    ScreeningTurn,
    ScreeningExpireSweep,
    WebhooksDispatch,
    WebhooksRecovery,
    WebhooksRetention,
    AssessmentInvitation,
    AssessmentFinalize,
    AssessmentSweep,
    AssessmentOverdue,
}

impl OrdinaryQueue {
    /// Every ordinary queue a protected worker registers at startup.
    pub const ALL: [Self; 16] = [
        Self::Noop,
        Self::PurgeRateWindows,
        Self::DeleteObjects,
        Self::SweepOrganization,
        Self::RetentionSweep,
        Self::RecoverKeyNotices,
        Self::DeliverNotice,
        Self::DeleteDueObjects,
        Self::EnqueueDueDeletions,
        Self::StageEntry,
        Self::MessageDelivery,
        Self::ScreeningTurn,
        Self::ScreeningExpireSweep,
        Self::WebhooksDispatch,
        Self::WebhooksRecovery,
        Self::WebhooksRetention,
    ];

    /// Registered only by an explicitly enabled assessment runtime.
    pub const ASSESSMENTS: [Self; 4] = [
        Self::AssessmentInvitation,
        Self::AssessmentFinalize,
        Self::AssessmentSweep,
        Self::AssessmentOverdue,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Noop => "system.noop",
            Self::PurgeRateWindows => "llm.purge_rate_windows",
            Self::DeleteObjects => "privacy.delete_objects",
            Self::SweepOrganization => "privacy.sweep_organization",
            Self::RetentionSweep => "privacy.retention_sweep",
            Self::RecoverKeyNotices => "privacy.recover_key_notices",
            Self::DeliverNotice => "privacy.deliver_notice",
            Self::DeleteDueObjects => "storage.delete_due_objects",
            Self::EnqueueDueDeletions => "storage.enqueue_due_deletions",
            Self::MessageDelivery => "messaging.deliver",
            Self::ScreeningTurn => "screening.turn",
            Self::ScreeningExpireSweep => "screening.expire_sweep",
            Self::StageEntry => super::STAGE_ENTRY_QUEUE,
            Self::WebhooksDispatch => crate::webhooks::DISPATCH_QUEUE,
            Self::WebhooksRecovery => "webhooks.recovery",
            Self::WebhooksRetention => "webhooks.retention",
            Self::AssessmentInvitation => "assessments.invitation_email",
            Self::AssessmentFinalize => "assessments.finalize",
            Self::AssessmentSweep => "assessments.sweep",
            Self::AssessmentOverdue => "assessments.overdue",
        }
    }
}

/// One active attempt, identified by queue, canonical organization, task, attempt number and
/// an unguessable token. A completed or expired lease cannot mutate a replacement attempt.
#[derive(Clone)]
pub struct QueueLease {
    pub(super) queue: OrdinaryQueue,
    pub(super) organization: Option<Uuid>,
    pub(super) task: Uuid,
    pub(super) attempt: i32,
    pub(super) token: Uuid,
    pub(super) input: Value,
    pub(super) execution_budget: Duration,
    pub(super) heartbeat: Duration,
}

impl std::fmt::Debug for QueueLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QueueLease")
            .field("queue", &self.queue)
            .field("task", &self.task)
            .field("attempt", &self.attempt)
            .finish_non_exhaustive()
    }
}

impl QueueLease {
    /// A lease for the deterministic adapter; protected leases come only from the database.
    pub(crate) fn synthetic(
        queue: OrdinaryQueue,
        task: Uuid,
        attempt: i32,
        input: Value,
        execution_budget: Duration,
        heartbeat: Duration,
    ) -> Self {
        Self {
            queue,
            organization: None,
            task,
            attempt,
            token: Uuid::new_v4(),
            input,
            execution_budget,
            heartbeat,
        }
    }

    pub const fn attempt(&self) -> i32 {
        self.attempt
    }

    pub fn input(&self) -> &Value {
        &self.input
    }

    pub const fn execution_budget(&self) -> Duration {
        self.execution_budget
    }

    pub const fn heartbeat(&self) -> Duration {
        self.heartbeat
    }

    pub const fn task_id(&self) -> Uuid {
        self.task
    }
}

#[derive(Debug, thiserror::Error)]
#[error("the protected queue returned an invalid lease")]
struct InvalidLease;

#[derive(Debug, thiserror::Error)]
#[error("the protected queue is not ready")]
struct QueueNotReady;

#[derive(sqlx::FromRow)]
struct LeaseRow {
    task_id: Uuid,
    payload: Value,
    attempt_number: i32,
    token: Uuid,
    execution_timeout: PgInterval,
    heartbeat: PgInterval,
}

fn duration(interval: PgInterval) -> Result<Duration, DbError> {
    let invalid = || DbError::Query(Box::new(InvalidLease));
    if interval.months != 0 || interval.days < 0 || interval.microseconds < 0 {
        return Err(invalid());
    }
    Duration::from_secs(u64::try_from(interval.days).map_err(|_| invalid())? * 86_400)
        .checked_add(Duration::from_micros(
            u64::try_from(interval.microseconds).map_err(|_| invalid())?,
        ))
        .filter(|duration| !duration.is_zero())
        .ok_or_else(invalid)
}

/// Fixed SQL operations using the authenticated login of the serving pool. All access checks,
/// lock order and clock samples belong to the database; caller-supplied queue scope never
/// confers authorization.
#[derive(Debug, Clone)]
pub struct ProtectedQueueRuntime {
    pool: PgPool,
}

impl ProtectedQueueRuntime {
    /// A runtime is made available only after verifying the configured installation and its
    /// current independent approval on the actual authenticated serving connection.
    pub async fn connect(pool: PgPool, installation: Uuid) -> Result<Self, DbError> {
        let ready: bool = sqlx::query_scalar("SELECT queue_runtime.ready($1)")
            .bind(installation)
            .fetch_one(&pool)
            .await?;
        if !ready {
            return Err(DbError::Query(Box::new(QueueNotReady)));
        }
        Ok(Self { pool })
    }

    pub async fn register(&self, queue: OrdinaryQueue) -> Result<(), DbError> {
        sqlx::query("SELECT queue_runtime.register($1)")
            .bind(queue.name())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// Register all four queues atomically, outside ordinary startup.
    pub async fn register_assessments(&self) -> Result<(), DbError> {
        let mut tx = self.pool.begin().await?;
        for queue in OrdinaryQueue::ASSESSMENTS {
            sqlx::query("SELECT queue_runtime.register($1)")
                .bind(queue.name())
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// A scheduler tick. The database decides whether the fixed cadence is due.
    pub async fn schedule_assessment(&self, queue: OrdinaryQueue) -> Result<bool, DbError> {
        Ok(
            sqlx::query_scalar("SELECT queue_runtime.schedule_assessment($1)")
                .bind(queue.name())
                .fetch_one(&self.pool)
                .await?,
        )
    }

    pub async fn claim(
        &self,
        queue: OrdinaryQueue,
        organization: Option<Uuid>,
    ) -> Result<Option<QueueLease>, DbError> {
        self.acquire(
            "SELECT * FROM queue_runtime.claim($1, $2)",
            queue,
            organization,
        )
        .await
    }

    pub async fn reclaim(
        &self,
        queue: OrdinaryQueue,
        organization: Option<Uuid>,
    ) -> Result<Option<QueueLease>, DbError> {
        self.acquire(
            "SELECT * FROM queue_runtime.reclaim($1, $2)",
            queue,
            organization,
        )
        .await
    }

    async fn acquire(
        &self,
        statement: &str,
        queue: OrdinaryQueue,
        organization: Option<Uuid>,
    ) -> Result<Option<QueueLease>, DbError> {
        let mut tx = self.pool.begin().await?;
        let Some(row) = sqlx::query_as::<_, LeaseRow>(statement)
            .bind(queue.name())
            .bind(organization)
            .fetch_optional(&mut *tx)
            .await?
        else {
            tx.commit().await?;
            return Ok(None);
        };
        let canonical_organization = row
            .payload
            .get("organization_id")
            .map(|value| {
                serde_json::from_value::<Uuid>(value.clone())
                    .map_err(|_| DbError::Query(Box::new(InvalidLease)))
            })
            .transpose()?;
        let lease = QueueLease {
            queue,
            organization: canonical_organization,
            task: row.task_id,
            attempt: row.attempt_number,
            token: row.token,
            input: row.payload,
            execution_budget: duration(row.execution_timeout)?,
            heartbeat: duration(row.heartbeat)?,
        };
        tx.commit().await?;
        Ok(Some(lease))
    }

    pub async fn renew(&self, lease: &QueueLease) -> Result<bool, DbError> {
        self.change("SELECT queue_runtime.renew($1,$2,$3,$4,$5)", lease)
            .await
    }

    pub async fn complete(&self, lease: &QueueLease) -> Result<bool, DbError> {
        self.change("SELECT queue_runtime.complete($1,$2,$3,$4,$5)", lease)
            .await
    }

    pub async fn fail(&self, lease: &QueueLease) -> Result<bool, DbError> {
        self.change("SELECT queue_runtime.fail($1,$2,$3,$4,$5)", lease)
            .await
    }

    pub async fn defer(&self, lease: &QueueLease) -> Result<bool, DbError> {
        self.change("SELECT queue_runtime.defer($1,$2,$3,$4,$5)", lease)
            .await
    }

    async fn change(&self, statement: &str, lease: &QueueLease) -> Result<bool, DbError> {
        Ok(sqlx::query_scalar(statement)
            .bind(lease.queue.name())
            .bind(lease.organization)
            .bind(lease.task)
            .bind(lease.attempt)
            .bind(lease.token)
            .fetch_one(&self.pool)
            .await?)
    }
}
