//! A `scheduling.calendar_sync` queue for tests: each job is a row written through the caller's
//! connection, so it exists exactly when the caller's transaction commits.

use std::future::Future;
use std::pin::Pin;

use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::db::DbError;
use crate::queue::{CalendarSyncInput, CalendarSyncQueue};

#[derive(Debug, Clone, Copy)]
pub struct RecordingCalendarSyncQueue {
    fails: bool,
}

impl RecordingCalendarSyncQueue {
    /// Creates the table the jobs are recorded in.
    pub async fn create(pool: &PgPool) -> Self {
        sqlx::query("CREATE TABLE test_calendar_sync_jobs (organization_id uuid, event_id uuid)")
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
    pub async fn jobs(&self, pool: &PgPool) -> Vec<CalendarSyncInput> {
        sqlx::query_as::<_, (Uuid, Uuid)>(
            "SELECT organization_id, event_id FROM test_calendar_sync_jobs",
        )
        .fetch_all(pool)
        .await
        .expect("read the jobs")
        .into_iter()
        .map(|(organization_id, event_id)| CalendarSyncInput {
            organization_id,
            event_id,
        })
        .collect()
    }
}

impl CalendarSyncQueue for RecordingCalendarSyncQueue {
    fn enqueue<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a CalendarSyncInput,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>> {
        Box::pin(async move {
            sqlx::query("INSERT INTO test_calendar_sync_jobs VALUES ($1, $2)")
                .bind(input.organization_id)
                .bind(input.event_id)
                .execute(connection)
                .await?;
            if self.fails {
                return Err(DbError::from(sqlx::Error::PoolClosed));
            }
            Ok(())
        })
    }
}
