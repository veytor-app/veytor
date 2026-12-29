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
use crate::safe_cause::{SafeCause, purge_failed};
use crate::tenancy::{SystemTx, TenantScope, TenantTx};

/// How many submissions one transaction deletes, so that the locks are short.
const BATCH: i64 = 50;

/// The name of the submission purge in the log.
const PURGE: &str = "expired_applications";

const ORGANIZATIONS: &str = "SELECT DISTINCT organization_id FROM application_submissions
WHERE confirmed_at IS NULL AND created_at <= to_timestamp($1::float8 / 1000000)
ORDER BY organization_id";

/// A submission that a confirmation or an erasure holds is left for the next run.
const EXPIRED: &str = "SELECT id, business_unit_id, job_id FROM application_submissions
WHERE /*tenant*/organization_id = $1 AND confirmed_at IS NULL
  AND created_at <= to_timestamp($2::float8 / 1000000)
  AND id > $3 AND ($4::uuid IS NULL OR id = $4)
ORDER BY id LIMIT $5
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
/// A failure does not stop the rest: each statement of [`ENDED`] has its own transaction, a
/// submission that cannot be deleted is left for the next run while the others go on
/// ([`organization_expired`]), and so is an organization that the database does not serve. Every
/// failure is logged where it happens, and the first one is returned at the end.
pub async fn expired(pool: &PgPool, now: Timestamp) -> Result<u64, DbError> {
    let oldest = now.checked_sub(CONFIRMABLE_FOR).unwrap_or(Timestamp::MIN);
    let mut failure = None;
    for statement in ENDED {
        if let Err(error) = ended(pool, statement, now).await {
            purge_failed("ended_confirmation_records", None, None, &error);
            failure.get_or_insert(error);
        }
    }
    let organizations = match organizations(pool, oldest).await {
        Ok(organizations) => organizations,
        Err(error) => {
            purge_failed(PURGE, None, None, &error);
            return Err(failure.unwrap_or(error));
        }
    };

    let mut deleted = 0;
    for organization in organizations {
        let scope = TenantScope::new(OrganizationId::from_uuid(organization));
        if let Err(error) = organization_expired(pool, &scope, oldest, now, &mut deleted).await {
            failure.get_or_insert(error);
        }
    }
    match failure {
        None => Ok(deleted),
        Some(error) => Err(error),
    }
}

async fn organizations(pool: &PgPool, oldest: Timestamp) -> Result<Vec<Uuid>, DbError> {
    let mut system = SystemTx::begin(pool).await?;
    let organizations = sqlx::query_scalar(ORGANIZATIONS)
        .bind(micros(oldest))
        .fetch_all(system.conn())
        .await?;
    system.commit().await?;
    Ok(organizations)
}

/// Deletes the expired submissions of one organization, in batches in ID order, and adds how
/// many to `deleted`. The submissions of a batch that fails are deleted one by one, so that one
/// which cannot be deleted does not keep the others. Returns the first failure.
async fn organization_expired(
    pool: &PgPool,
    scope: &TenantScope,
    oldest: Timestamp,
    now: Timestamp,
    deleted: &mut u64,
) -> Result<(), DbError> {
    let organization = Some(scope.organization_id().as_uuid());
    let mut failure = None;
    let mut after = Uuid::nil();
    loop {
        let mut ids = Vec::new();
        match batch(pool, scope, oldest, now, after, None, &mut ids).await {
            Ok(batch) => *deleted += batch,
            Err(error) => {
                purge_failed(PURGE, organization, None, &error);
                let stop = stops_the_organization(&error);
                failure.get_or_insert(error);
                if stop {
                    break;
                }
                for &id in &ids {
                    let mut selected = Vec::new();
                    let one = batch(
                        pool,
                        scope,
                        oldest,
                        now,
                        Uuid::nil(),
                        Some(id),
                        &mut selected,
                    );
                    match one.await {
                        Ok(one) => *deleted += one,
                        Err(error) => {
                            purge_failed(PURGE, organization, Some(id), &error);
                            if stops_the_organization(&error) {
                                return failure.map_or(Ok(()), Err);
                            }
                        }
                    }
                }
            }
        }
        match ids.last() {
            Some(&last) if ids.len() as i64 == BATCH => after = last,
            _ => break,
        }
    }
    failure.map_or(Ok(()), Err)
}

/// Whether `error` is the fault of no single row: the database is out of reach or ends the
/// session (SQLSTATE classes `08` and `57P`), a lock or the time ran out.
fn stops_the_organization(error: &DbError) -> bool {
    matches!(
        error,
        DbError::Unavailable(_) | DbError::LockTimeout | DbError::BudgetExceeded
    ) || SafeCause::of(error)
        .sqlstate
        .is_some_and(|code| code.starts_with("08") || code.starts_with("57P"))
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

/// Deletes, in one transaction, the next expired submissions after `after`, or the one named by
/// `only`. `selected` gets the IDs it took, also when the transaction then fails.
async fn batch(
    pool: &PgPool,
    scope: &TenantScope,
    oldest: Timestamp,
    now: Timestamp,
    after: Uuid,
    only: Option<Uuid>,
    selected: &mut Vec<Uuid>,
) -> Result<u64, DbError> {
    let mut tx = TenantTx::begin_read_committed(pool, scope).await?;
    let organization = tx.organization_id().as_uuid();
    let rows = sqlx::query(&tenant_sql(EXPIRED))
        .bind(organization)
        .bind(micros(oldest))
        .bind(after)
        .bind(only)
        .bind(BATCH)
        .fetch_all(tx.conn())
        .await?;
    for row in &rows {
        selected.push(row.try_get("id")?);
    }
    let mut dropped = Vec::with_capacity(rows.len());
    for row in &rows {
        let unit = BusinessUnitId::from_uuid(row.try_get("business_unit_id")?);
        let job = row
            .try_get::<Option<Uuid>, _>("job_id")?
            .map(JobId::from_uuid);
        dispose::unconfirmed(&mut tx, row.try_get("id")?, now).await?;
        dropped.push((unit, job));
    }
    // Every counter in job order, then the audit rows: two replicas lock the counters they share
    // in one order, and none waits for one while it holds the audit chain.
    let mut counters: Vec<_> = dropped
        .iter()
        .filter_map(|&(unit, job)| job.map(|job| (unit, job)))
        .collect();
    counters.sort_by_key(|(_, job)| job.as_uuid());
    for (unit, job) in counters {
        count_drop(&mut tx, unit, job, IntakeDropReason::Expired, now).await?;
    }
    for &(unit, job) in &dropped {
        let reason = IntakeDropReason::Expired.as_str();
        let (subject, event) = match job {
            Some(job) => (
                Subject::Job(job),
                AuditEvent::ApplicationSubmissionDropped {
                    job_id: job,
                    reason,
                },
            ),
            None => (
                Subject::BusinessUnit(unit),
                AuditEvent::TalentPoolSubmissionDropped { reason },
            ),
        };
        repo::audit_logs::append(
            &mut tx,
            &NewAuditEntry {
                business_unit_id: Some(unit),
                actor: Actor::System,
                subject,
                event,
                trace_id: None,
                occurred_at: now,
            },
        )
        .await?;
    }
    tx.commit().await?;
    Ok(dropped.len() as u64)
}
