//! The purge of expired submissions (career-site-and-fast-apply §5.7): an unconfirmed submission
//! older than 48 hours goes with its credentials and its upload, and its job counts it. The
//! confirmation sessions and email allowances that ended go with it.

use jiff::Timestamp;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use super::codes::CONFIRMABLE_FOR;
use super::dispose;
use super::{IntakeDropReason, count_drop};
use crate::db::DbError;
use crate::ids::{BusinessUnitId, JobId, OrganizationId};
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject};
use crate::repo::{self, micros, tenant_sql};
use crate::tenancy::{SystemTx, TenantScope, TenantTx};

/// How many submissions one transaction deletes, so that the locks are short.
const BATCH: i64 = 50;

const ORGANIZATIONS: &str = "SELECT DISTINCT organization_id FROM application_submissions
WHERE confirmed_at IS NULL AND created_at <= to_timestamp($1::float8 / 1000000)
ORDER BY organization_id";

/// A submission that a confirmation or an erasure holds is left for the next run.
const EXPIRED: &str = "SELECT id, business_unit_id, job_id FROM application_submissions
WHERE /*tenant*/organization_id = $1 AND confirmed_at IS NULL
  AND created_at <= to_timestamp($2::float8 / 1000000)
ORDER BY id LIMIT $3
FOR UPDATE SKIP LOCKED";

const ENDED: [&str; 3] = [
    "DELETE FROM application_confirmation_sessions
     WHERE expires_at <= to_timestamp($1::float8 / 1000000) OR revoked_at IS NOT NULL",
    "DELETE FROM confirmation_email_windows
     WHERE day < (to_timestamp($1::float8 / 1000000) AT TIME ZONE 'UTC')::date",
    "DELETE FROM confirmation_email_days
     WHERE day < (to_timestamp($1::float8 / 1000000) AT TIME ZONE 'UTC')::date",
];

/// System scope: deletes what expired before `now`. Returns how many submissions it deleted.
///
/// A failure does not stop the rest: each statement of [`ENDED`] has its own transaction, and an
/// organization whose batch fails is left for the next run while the others go on. The first
/// failure is returned at the end.
pub async fn expired(pool: &PgPool, now: Timestamp) -> Result<u64, DbError> {
    let oldest = now.checked_sub(CONFIRMABLE_FOR).unwrap_or(Timestamp::MIN);
    let mut failure = None;
    for statement in ENDED {
        if let Err(error) = ended(pool, statement, now).await {
            failure.get_or_insert(error);
        }
    }
    let mut system = SystemTx::begin(pool).await?;
    let organizations: Vec<Uuid> = sqlx::query_scalar(ORGANIZATIONS)
        .bind(micros(oldest))
        .fetch_all(system.conn())
        .await?;
    system.commit().await?;

    let mut deleted = 0;
    for organization in organizations {
        let scope = TenantScope::new(OrganizationId::from_uuid(organization));
        loop {
            match batch(pool, &scope, oldest, now).await {
                Ok(batch) => {
                    deleted += batch;
                    if batch < BATCH.unsigned_abs() {
                        break;
                    }
                }
                Err(error) => {
                    failure.get_or_insert(error);
                    break;
                }
            }
        }
    }
    match failure {
        None => Ok(deleted),
        Some(error) => Err(error),
    }
}

async fn ended(pool: &PgPool, statement: &'static str, now: Timestamp) -> Result<(), DbError> {
    let mut system = SystemTx::begin(pool).await?;
    sqlx::query(statement)
        .bind(micros(now))
        .execute(system.conn())
        .await?;
    system.commit().await?;
    Ok(())
}

async fn batch(
    pool: &PgPool,
    scope: &TenantScope,
    oldest: Timestamp,
    now: Timestamp,
) -> Result<u64, DbError> {
    let mut tx = TenantTx::begin_read_committed(pool, scope).await?;
    let organization = tx.organization_id().as_uuid();
    let rows = sqlx::query(&tenant_sql(EXPIRED))
        .bind(organization)
        .bind(micros(oldest))
        .bind(BATCH)
        .fetch_all(tx.conn())
        .await?;
    let mut dropped = Vec::with_capacity(rows.len());
    for row in &rows {
        let unit = BusinessUnitId::from_uuid(row.try_get("business_unit_id")?);
        let job = JobId::from_uuid(row.try_get("job_id")?);
        dispose::unconfirmed(&mut tx, row.try_get("id")?, now).await?;
        dropped.push((unit, job));
    }
    // Every counter in job order, then the audit rows: two replicas lock the counters they share
    // in one order, and none waits for one while it holds the audit chain.
    let mut counters = dropped.clone();
    counters.sort_by_key(|(_, job)| job.as_uuid());
    for (unit, job) in counters {
        count_drop(&mut tx, unit, job, IntakeDropReason::Expired, now).await?;
    }
    for &(unit, job) in &dropped {
        repo::audit_logs::append(
            &mut tx,
            &NewAuditEntry {
                business_unit_id: Some(unit),
                actor: Actor::System,
                subject: Subject::Job(job),
                event: AuditEvent::ApplicationSubmissionDropped {
                    job_id: job,
                    reason: IntakeDropReason::Expired.as_str(),
                },
                trace_id: None,
                occurred_at: now,
            },
        )
        .await?;
    }
    tx.commit().await?;
    Ok(dropped.len() as u64)
}
