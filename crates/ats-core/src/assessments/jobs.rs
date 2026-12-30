//! Assessment producers enqueue on the transaction that created the issuance or deadline.

use std::future::Future;
use std::pin::Pin;

use jiff::Timestamp;
use sqlx::{PgConnection, PgPool};
use underway::{Job, To, task::RetryPolicy};

use crate::db::DbError;
use crate::queue::{AssessmentFinalization, AssessmentInvitation, AssessmentQueue};

pub const INVITATION: &str = "assessments.invitation_email";
pub const FINALIZE: &str = "assessments.finalize";

pub struct Producer {
    invitation: Job<AssessmentInvitation, ()>,
    finalization: Job<AssessmentFinalization, ()>,
}

fn failed(error: impl std::error::Error + Send + Sync + 'static) -> DbError {
    DbError::Query(Box::new(error))
}

impl Producer {
    pub async fn build(pool: PgPool) -> Result<Self, DbError> {
        let invitation = Job::builder()
            .step(|_, _: AssessmentInvitation| async move { To::done() })
            .retry_policy(
                RetryPolicy::builder()
                    .max_attempts(8)
                    .initial_interval_ms(30_000)
                    .max_interval_ms(900_000)
                    .backoff_coefficient(2.0)
                    .build(),
            )
            .name(INVITATION)
            .pool(pool.clone())
            .build()
            .await
            .map_err(failed)?;
        let finalization = Job::builder()
            .step(|_, _: AssessmentFinalization| async move { To::done() })
            .name(FINALIZE)
            .pool(pool)
            .build()
            .await
            .map_err(failed)?;
        Ok(Self {
            invitation,
            finalization,
        })
    }
}

impl AssessmentQueue for Producer {
    fn recovery_eligible<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        job: AssessmentInvitation,
    ) -> Pin<Box<dyn Future<Output = Result<bool, DbError>> + Send + 'a>> {
        Box::pin(async move {
            const AVAILABLE: &str = "SELECT NOT EXISTS (
                SELECT 1 FROM underway.task t WHERE t.task_queue_name = $1
                    AND t.input -> 'step_input' = $2::jsonb
                    AND (t.state = 'pending' OR (t.state = 'in_progress'
                        AND t.last_heartbeat_at IS NOT NULL
                        AND (t.last_heartbeat_at + t.heartbeat > clock_timestamp()
                            OR (SELECT count(*) FROM underway.task_attempt a
                                WHERE a.task_queue_name = t.task_queue_name AND a.task_id = t.id)
                                < (t.retry_policy).max_attempts))))";
            let available: bool = sqlx::query_scalar(AVAILABLE)
                .bind(INVITATION)
                .bind(sqlx::types::Json(job))
                .fetch_one(connection)
                .await?;
            Ok(available)
        })
    }

    fn invite<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: AssessmentInvitation,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>> {
        Box::pin(async move {
            self.invitation
                .enqueue_using(connection, &input)
                .await
                .map_err(failed)?;
            Ok(())
        })
    }

    fn finalize<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: AssessmentFinalization,
        cutoff: Timestamp,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>> {
        Box::pin(async move {
            let now: i64 = sqlx::query_scalar(
                "SELECT (extract(epoch FROM clock_timestamp()) * 1000000)::bigint",
            )
            .fetch_one(&mut *connection)
            .await?;
            let delay = jiff::Span::new()
                .try_microseconds((cutoff.as_microsecond() - now).max(0))
                .map_err(failed)?;
            self.finalization
                .enqueue_after_using(connection, &input, delay)
                .await
                .map_err(failed)?;
            Ok(())
        })
    }
}
