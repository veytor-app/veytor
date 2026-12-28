//! A queue of the candidate's interview messages for tests: each job is a row written through
//! the caller's connection, so it exists exactly when the caller's transaction commits.

use std::future::Future;
use std::pin::Pin;

use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::db::DbError;
use crate::queue::{SchedulingMessage, SchedulingMessageInput, SchedulingMessageQueue};

#[derive(Debug, Clone, Copy)]
pub struct RecordingSchedulingMessageQueue {
    fails: bool,
}

impl RecordingSchedulingMessageQueue {
    /// Creates the table the jobs are recorded in.
    pub async fn create(pool: &PgPool) -> Self {
        sqlx::query(
            "CREATE TABLE test_scheduling_message_jobs
                 (organization_id uuid, event_id uuid, message text)",
        )
        .execute(pool)
        .await
        .expect("create the job table");
        Self { fails: false }
    }

    /// The same queue, which records a job and then fails: the hook for a test that the
    /// caller's transaction rolls back as a whole.
    pub fn failing(self) -> Self {
        Self { fails: true }
    }

    /// The committed jobs.
    pub async fn jobs(&self, pool: &PgPool) -> Vec<SchedulingMessageInput> {
        sqlx::query_as::<_, (Uuid, Uuid, String)>(
            "SELECT organization_id, event_id, message FROM test_scheduling_message_jobs",
        )
        .fetch_all(pool)
        .await
        .expect("read the jobs")
        .into_iter()
        .map(
            |(organization_id, event_id, message)| SchedulingMessageInput {
                organization_id,
                event_id,
                message: serde_json::from_value(message.into()).expect("a known message"),
            },
        )
        .collect()
    }
}

impl SchedulingMessageQueue for RecordingSchedulingMessageQueue {
    fn enqueue<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a SchedulingMessageInput,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>> {
        Box::pin(async move {
            let message = match input.message {
                SchedulingMessage::Confirmation => "confirmation",
                SchedulingMessage::Rescheduled => "rescheduled",
                SchedulingMessage::Cancelled => "cancelled",
                SchedulingMessage::CancelledByTeam => "cancelled_by_team",
                SchedulingMessage::SyncFailed => "sync_failed",
                SchedulingMessage::ManualCleanup => "manual_cleanup",
                SchedulingMessage::Unverified => "unverified",
            };
            sqlx::query("INSERT INTO test_scheduling_message_jobs VALUES ($1, $2, $3)")
                .bind(input.organization_id)
                .bind(input.event_id)
                .bind(message)
                .execute(connection)
                .await?;
            if self.fails {
                return Err(DbError::from(sqlx::Error::PoolClosed));
            }
            Ok(())
        })
    }
}
