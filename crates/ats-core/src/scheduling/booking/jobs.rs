//! The producers of the jobs that run after a booking commits (ADR 0023 A6). They live here
//! because erasure and a reconnect enqueue [`CALENDAR_SYNC_JOB`] in their own transactions.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use sqlx::{PgConnection, PgPool};
use underway::task::RetryPolicy;
use underway::{Job, To};

use crate::db::DbError;
use crate::queue::{
    CalendarSyncInput, CalendarSyncQueue, SchedulingMessageInput, SchedulingMessageQueue,
    SchedulingReminderInput, SchedulingReminderQueue,
};

/// Queue name of the job that writes, deletes, and purges provider events.
pub const CALENDAR_SYNC_JOB: &str = "scheduling.calendar_sync";
/// Queue name of the job that sends the candidate's four interview messages.
pub const CONFIRMATION_JOB: &str = "scheduling.confirmation";
/// Queue name of the job that sends one reminder.
pub const REMINDER_JOB: &str = "scheduling.reminder";

/// The row's own budget of 5 attempts decides when a reminder ends; the spare task attempts
/// cover a run that found the row claimed.
pub fn reminder_retry_policy() -> RetryPolicy {
    RetryPolicy::builder()
        .max_attempts(8)
        .initial_interval_ms(30_000)
        .max_interval_ms(900_000)
        .backoff_coefficient(2.0)
        .build()
}

/// The row's own budget of 5 attempts decides when a sync ends; the spare task attempts cover a
/// run that found the row claimed.
pub fn calendar_sync_retry_policy() -> RetryPolicy {
    RetryPolicy::builder()
        .max_attempts(8)
        .initial_interval_ms(30_000)
        .max_interval_ms(900_000)
        .backoff_coefficient(2.0)
        .build()
}

/// A change message has no columns, so its 5 attempts are the task's.
pub fn message_retry_policy() -> RetryPolicy {
    RetryPolicy::builder()
        .max_attempts(5)
        .initial_interval_ms(30_000)
        .max_interval_ms(900_000)
        .backoff_coefficient(2.0)
        .build()
}

/// A calendar sync queue that can also run a job later: the second lookup of an ambiguous create.
pub trait CalendarSyncScheduler: CalendarSyncQueue {
    fn enqueue_after<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a CalendarSyncInput,
        delay: Duration,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>>;
}

/// Microseconds since the transaction started.
const TRANSACTION_AGE: &str =
    "SELECT (extract(epoch FROM clock_timestamp() - now()) * 1000000)::bigint";

fn failed(error: impl std::error::Error + Send + Sync + 'static) -> DbError {
    DbError::Query(Box::new(error))
}

/// `scheduling.calendar_sync` on the caller's transaction. Its job is never started: it only
/// gives each task its queue and retry policy.
#[derive(Clone)]
pub struct CalendarSyncProducer {
    job: Job<CalendarSyncInput, ()>,
}

impl CalendarSyncProducer {
    pub async fn build(pool: PgPool) -> Result<Self, DbError> {
        let job = Job::builder()
            .step(|_, _: CalendarSyncInput| async move { To::done() })
            .retry_policy(calendar_sync_retry_policy())
            .name(CALENDAR_SYNC_JOB)
            .pool(pool)
            .build()
            .await
            .map_err(failed)?;
        Ok(Self { job })
    }
}

impl CalendarSyncQueue for CalendarSyncProducer {
    fn enqueue<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a CalendarSyncInput,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>> {
        Box::pin(async move {
            self.job
                .enqueue_using(connection, input)
                .await
                .map_err(failed)?;
            Ok(())
        })
    }
}

impl CalendarSyncScheduler for CalendarSyncProducer {
    fn enqueue_after<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a CalendarSyncInput,
        delay: Duration,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>> {
        Box::pin(async move {
            let delay = jiff::Span::new()
                .try_seconds(i64::try_from(delay.as_secs()).unwrap_or(i64::MAX))
                .map_err(failed)?;
            self.job
                .enqueue_after_using(connection, input, delay)
                .await
                .map_err(failed)?;
            Ok(())
        })
    }
}

/// `scheduling.confirmation` on the caller's transaction.
#[derive(Clone)]
pub struct MessageProducer {
    job: Job<SchedulingMessageInput, ()>,
}

impl MessageProducer {
    pub async fn build(pool: PgPool) -> Result<Self, DbError> {
        let job = Job::builder()
            .step(|_, _: SchedulingMessageInput| async move { To::done() })
            .retry_policy(message_retry_policy())
            .name(CONFIRMATION_JOB)
            .pool(pool)
            .build()
            .await
            .map_err(failed)?;
        Ok(Self { job })
    }
}

impl SchedulingMessageQueue for MessageProducer {
    fn enqueue<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a SchedulingMessageInput,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>> {
        Box::pin(async move {
            self.job
                .enqueue_using(connection, input)
                .await
                .map_err(failed)?;
            Ok(())
        })
    }
}

/// `scheduling.reminder` on the caller's transaction.
#[derive(Clone)]
pub struct ReminderProducer {
    job: Job<SchedulingReminderInput, ()>,
}

impl ReminderProducer {
    pub async fn build(pool: PgPool) -> Result<Self, DbError> {
        let job = Job::builder()
            .step(|_, _: SchedulingReminderInput| async move { To::done() })
            .retry_policy(reminder_retry_policy())
            .name(REMINDER_JOB)
            .pool(pool)
            .build()
            .await
            .map_err(failed)?;
        Ok(Self { job })
    }
}

impl SchedulingReminderQueue for ReminderProducer {
    fn enqueue_after<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a SchedulingReminderInput,
        delay: Duration,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>> {
        Box::pin(async move {
            // The queue counts the delay from the start of the transaction, which may have
            // waited for locks since: the wait is added. Zero still means at once.
            let delay = if delay.is_zero() {
                delay
            } else {
                let waited: i64 = sqlx::query_scalar(TRANSACTION_AGE)
                    .fetch_one(&mut *connection)
                    .await
                    .map_err(failed)?;
                delay + Duration::from_micros(waited.unsigned_abs())
            };
            // Whole seconds, rounded up: a reminder never runs before it is due.
            let seconds = delay.as_secs() + u64::from(delay.subsec_nanos() > 0);
            let delay = jiff::Span::new()
                .try_seconds(i64::try_from(seconds).unwrap_or(i64::MAX))
                .map_err(failed)?;
            self.job
                .enqueue_after_using(connection, input, delay)
                .await
                .map_err(failed)?;
            Ok(())
        })
    }
}
