//! A queue of reminder jobs for tests: each job is a row written through the caller's
//! connection, so it exists exactly when the caller's transaction commits.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::db::DbError;
use crate::queue::{SchedulingReminderInput, SchedulingReminderQueue};

#[derive(Debug, Clone, Copy)]
pub struct RecordingSchedulingReminderQueue;

impl RecordingSchedulingReminderQueue {
    /// Creates the table the jobs are recorded in.
    pub async fn create(pool: &PgPool) -> Self {
        sqlx::query(
            "CREATE TABLE test_scheduling_reminder_jobs
                 (organization_id uuid, reminder_id uuid, delay_seconds bigint)",
        )
        .execute(pool)
        .await
        .expect("create the job table");
        Self
    }

    /// The committed jobs with their delays.
    pub async fn jobs(&self, pool: &PgPool) -> Vec<(SchedulingReminderInput, Duration)> {
        sqlx::query_as::<_, (Uuid, Uuid, i64)>(
            "SELECT organization_id, reminder_id, delay_seconds
             FROM test_scheduling_reminder_jobs ORDER BY delay_seconds, reminder_id",
        )
        .fetch_all(pool)
        .await
        .expect("read the jobs")
        .into_iter()
        .map(|(organization_id, reminder_id, seconds)| {
            (
                SchedulingReminderInput {
                    organization_id,
                    reminder_id,
                },
                Duration::from_secs(seconds.unsigned_abs()),
            )
        })
        .collect()
    }
}

impl SchedulingReminderQueue for RecordingSchedulingReminderQueue {
    fn enqueue_after<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a SchedulingReminderInput,
        delay: Duration,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>> {
        Box::pin(async move {
            sqlx::query("INSERT INTO test_scheduling_reminder_jobs VALUES ($1, $2, $3)")
                .bind(input.organization_id)
                .bind(input.reminder_id)
                .bind(i64::try_from(delay.as_secs()).unwrap_or(i64::MAX))
                .execute(connection)
                .await?;
            Ok(())
        })
    }
}
