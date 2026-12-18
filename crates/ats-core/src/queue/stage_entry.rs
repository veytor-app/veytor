//! The fixed stage-entry producer and recovery operations in protected mode, and the
//! equivalent legacy recovery query for the existing Underway Job adapter.

use std::future::Future;
use std::pin::Pin;

use sqlx::PgConnection;

use super::{StageEntryInput, StageEntryQueue, StageEntryRecovery};
use crate::db::DbError;

/// Protected producers must have obtained the appropriate typed permit from their trusted
/// tenant operation before enqueue. The adapter does not mint authorization.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProtectedStageEntryQueue;

impl StageEntryQueue for ProtectedStageEntryQueue {
    fn enqueue<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a StageEntryInput,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>> {
        Box::pin(async move {
            sqlx::query("SELECT queue_runtime.enqueue_stage_entry($1, $2)")
                .bind(input.organization_id)
                .bind(input.transition_id)
                .execute(connection)
                .await?;
            Ok(())
        })
    }
}

impl StageEntryRecovery for ProtectedStageEntryQueue {
    fn recovery_eligible<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a StageEntryInput,
    ) -> Pin<Box<dyn Future<Output = Result<bool, DbError>> + Send + 'a>> {
        Box::pin(async move {
            Ok(
                sqlx::query_scalar("SELECT queue_runtime.stage_entry_recovery_eligible($1, $2)")
                    .bind(input.organization_id)
                    .bind(input.transition_id)
                    .fetch_one(connection)
                    .await?,
            )
        })
    }
}

/// Recovery query for the single-role Underway layout. Protected startup must select
/// [`ProtectedStageEntryQueue`] instead.
#[derive(Debug, Clone, Copy, Default)]
pub struct LegacyStageEntryRecovery;

impl StageEntryRecovery for LegacyStageEntryRecovery {
    fn recovery_eligible<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a StageEntryInput,
    ) -> Pin<Box<dyn Future<Output = Result<bool, DbError>> + Send + 'a>> {
        Box::pin(async move {
            Ok(sqlx::query_scalar(
                "SELECT NOT EXISTS (SELECT 1 FROM underway.task t
                 WHERE t.task_queue_name = 'pipeline.stage_entry'
                 AND t.input -> 'step_input' = jsonb_build_object('organization_id', $1::uuid, 'transition_id', $2::uuid)
                 AND (t.state = 'pending' OR (t.state = 'in_progress'
                      AND t.last_heartbeat_at IS NOT NULL
                      AND (t.last_heartbeat_at + t.heartbeat > clock_timestamp()
                           OR (SELECT count(*) FROM underway.task_attempt a
                               WHERE a.task_queue_name = t.task_queue_name AND a.task_id = t.id)
                               < (t.retry_policy).max_attempts))))",
            )
            .bind(input.organization_id)
            .bind(input.transition_id)
            .fetch_one(connection)
            .await?)
        })
    }
}
