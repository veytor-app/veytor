//! Assessment producers enqueue on the transaction that created the issuance or deadline.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use jiff::Timestamp;
use sqlx::{PgConnection, PgPool};
use underway::{Job, To, task::RetryPolicy};
use uuid::Uuid;

use super::paging::{Cursor, Pace, Pass};
use super::runner::{Due, finalize_due};
use crate::db::DbError;
use crate::ids::OrganizationId;
use crate::pipeline::automations::StageEntryDispatch;
use crate::queue::{
    AssessmentFinalization, AssessmentInvitation, AssessmentQueue, ProtectedAssessmentQueue,
};
use crate::repo::tenant_sql;
use crate::tenancy::{SystemTx, TenantScope, TenantTx};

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
            // Underway checks created_at + delay, with created_at defaulting to now().
            let created_at: i64 = sqlx::query_scalar(
                "SELECT (extract(epoch FROM transaction_timestamp()) * 1000000)::bigint",
            )
            .fetch_one(&mut *connection)
            .await?;
            let delay = jiff::Span::new()
                .try_microseconds((cutoff.as_microsecond() - created_at).max(0))
                .map_err(failed)?;
            self.finalization
                .enqueue_after_using(connection, &input, delay)
                .await
                .map_err(failed)?;
            Ok(())
        })
    }
}

pub async fn organizations(pool: &PgPool) -> Result<Vec<OrganizationId>, DbError> {
    let mut tx = SystemTx::begin(pool).await?;
    let ids: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM organizations ORDER BY id")
        .fetch_all(tx.conn())
        .await?;
    tx.commit().await?;
    Ok(ids.into_iter().map(OrganizationId::from_uuid).collect())
}

/// One pass from the oldest due row.
pub async fn sweep(
    pool: &PgPool,
    org: OrganizationId,
    timeout: Duration,
    stage_entry: Option<&dyn StageEntryDispatch>,
) -> Result<(), DbError> {
    sweep_from(pool, org, timeout, stage_entry, Pace::default(), &mut None).await
}

/// Closes due attempts and invitations, oldest cutoff first, from where `cursor` stopped.
pub async fn sweep_from(
    pool: &PgPool,
    org: OrganizationId,
    timeout: Duration,
    stage_entry: Option<&dyn StageEntryDispatch>,
    pace: Pace,
    cursor: &mut Cursor,
) -> Result<(), DbError> {
    const DUE: &str = "SELECT id, status, at FROM (
        SELECT id, status, (extract(epoch FROM CASE status WHEN 'invited' THEN expires_at
            ELSE deadline_at+interval '30 seconds' END)*1000000)::bigint AS at
        FROM assessment_submissions WHERE /*tenant*/organization_id=$1
        AND ((status='invited' AND expires_at<=clock_timestamp())
          OR (status='started' AND deadline_at+interval '30 seconds'<clock_timestamp()))
        ) due
        WHERE $2::bigint IS NULL OR (at, id) > ($2, $3::uuid)
        ORDER BY at, id LIMIT $4";
    let scope = TenantScope::new(org);
    let mut pass = Pass::new(cursor, pace);
    let mut failed = false;
    'pages: loop {
        let (at, id) = pass.after();
        let mut tx = TenantTx::begin_guarded(pool, &scope, timeout).await?;
        let rows: Vec<(Uuid, String, i64)> = sqlx::query_as(&tenant_sql(DUE))
            .bind(org.as_uuid())
            .bind(at)
            .bind(id)
            .bind(pass.limit())
            .fetch_all(tx.conn())
            .await?;
        tx.commit().await?;
        let read = rows.len();
        for (submission_id, status, at) in rows {
            if pass.spent() {
                break 'pages;
            }
            pass.advance(at, submission_id);
            let job = AssessmentFinalization {
                organization_id: org.as_uuid(),
                submission_id,
            };
            let result = if status == "invited" {
                expire(pool, &scope, submission_id, timeout).await
            } else {
                finalize_due(pool, job, timeout, stage_entry)
                    .await
                    .map(|_| ())
            };
            match result {
                Ok(()) | Err(DbError::LockTimeout) => {}
                Err(_) => failed = true,
            }
        }
        if !pass.turn(read) {
            break;
        }
    }
    if failed {
        return Err(DbError::Query("assessment sweep needs retry".into()));
    }
    Ok(())
}

async fn expire(
    pool: &PgPool,
    scope: &TenantScope,
    submission: Uuid,
    timeout: Duration,
) -> Result<(), DbError> {
    let mut tx = TenantTx::begin_guarded(pool, scope, timeout).await?;
    const LOCK: &str = "SELECT c.id FROM assessment_submissions s JOIN candidates c
        ON c.organization_id=s.organization_id AND c.business_unit_id=s.business_unit_id AND c.id=s.candidate_id
        WHERE /*tenant*/s.organization_id=$1 AND s.id=$2 FOR UPDATE OF c";
    sqlx::query(&tenant_sql(LOCK))
        .bind(scope.organization_id().as_uuid())
        .bind(submission)
        .fetch_optional(tx.conn())
        .await?;
    const EXPIRE: &str = "UPDATE assessment_submissions SET status='expired', finalized_at=clock_timestamp(),
        updated_at=clock_timestamp(), claimed_until=NULL, claim_token=NULL, frozen_delivery=NULL,
        invitation_email=CASE WHEN invitation_email IN ('pending','sending') THEN 'failed' ELSE invitation_email END
        WHERE /*tenant*/organization_id=$1 AND id=$2 AND status='invited' AND expires_at<=clock_timestamp()";
    sqlx::query(&tenant_sql(EXPIRE))
        .bind(scope.organization_id().as_uuid())
        .bind(submission)
        .execute(tx.conn())
        .await?;
    tx.commit().await
}

/// The system monitor returns only deployment-wide aggregates. The join scopes each
/// submission to its organization and the statement uses one snapshot and clock sample.
pub async fn overdue(pool: &PgPool) -> Result<(Timestamp, i64, i64), DbError> {
    let mut tx = SystemTx::begin_read_committed(pool).await?;
    const OVERDUE: &str = "WITH deadlines AS (
        SELECT CASE s.status
            WHEN 'invited' THEN s.expires_at
            WHEN 'started' THEN s.deadline_at + interval '30 seconds'
        END AS cutoff
        FROM organizations o
        JOIN assessment_submissions s ON s.organization_id = o.id
        WHERE s.status IN ('invited', 'started')
    )
    SELECT (extract(epoch FROM statement_timestamp()) * 1000000)::bigint,
           count(*),
           coalesce(floor(extract(epoch FROM statement_timestamp() - min(cutoff))), 0)::bigint
    FROM deadlines WHERE cutoff < statement_timestamp() - interval '15 minutes'";
    let (time, count, oldest): (i64, i64, i64) =
        sqlx::query_as(OVERDUE).fetch_one(tx.conn()).await?;
    tx.commit().await?;
    Ok((crate::repo::from_micros(time), count, oldest))
}

impl Producer {
    pub async fn run_finalization(
        &self,
        pool: &PgPool,
        job: AssessmentFinalization,
        timeout: Duration,
        stage_entry: Option<&dyn StageEntryDispatch>,
    ) -> Result<(), DbError> {
        if let Due::Defer { retry_at, .. } = finalize_due(pool, job, timeout, stage_entry).await? {
            let mut tx = TenantTx::begin_guarded(
                pool,
                &TenantScope::new(OrganizationId::from_uuid(job.organization_id)),
                timeout,
            )
            .await?;
            self.finalize(tx.conn(), job, retry_at).await?;
            tx.commit().await?;
        }
        Ok(())
    }
}

impl ProtectedAssessmentQueue {
    /// An acknowledged lease must have either a terminal submission or a durable replacement.
    pub async fn run_finalization(
        &self,
        pool: &PgPool,
        job: AssessmentFinalization,
        timeout: Duration,
        stage_entry: Option<&dyn StageEntryDispatch>,
    ) -> Result<(), DbError> {
        let Due::Defer { cutoff, .. } = finalize_due(pool, job, timeout, stage_entry).await? else {
            return Ok(());
        };
        let scope = TenantScope::new(OrganizationId::from_uuid(job.organization_id));
        let mut tx = TenantTx::begin_guarded(pool, &scope, timeout).await?;
        // A concurrent submit may have completed between admission and this transaction.
        const STARTED: &str = "SELECT id FROM assessment_submissions
            WHERE /*tenant*/organization_id=$1 AND id=$2 AND status='started' FOR SHARE";
        let started = sqlx::query_scalar::<_, Uuid>(&tenant_sql(STARTED))
            .bind(job.organization_id)
            .bind(job.submission_id)
            .fetch_optional(tx.conn())
            .await;
        let result = match started {
            Ok(Some(_)) => self.defer_finalization(tx.conn(), job, cutoff).await,
            Ok(None) => Ok(()),
            Err(error) => Err(error.into()),
        };
        if let Err(error) = result {
            tx.rollback().await?;
            return Err(error);
        }
        tx.commit().await
    }
}
