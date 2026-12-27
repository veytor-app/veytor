//! The production [`UsageStore`]: counters in PostgreSQL, shared by every API and worker
//! process and kept across restarts (Board decision D2).
//!
//! Every check-and-increment is one `INSERT … ON CONFLICT … DO UPDATE … WHERE … RETURNING`
//! statement. It increments only when the result stays within the limit, and returns no row
//! otherwise. Under concurrency PostgreSQL locks the conflicting row and evaluates the `WHERE`
//! against its latest committed version, so two calls can never both take the last slot.
//! Settlement is one `UPDATE … RETURNING`. There is no read-then-write. Sums are computed in
//! `numeric` and saturate at the `bigint` maximum, so no reported usage can overflow a counter.
//!
//! Instants are bound as whole UTC seconds (`to_timestamp`); every window starts on a whole
//! second.

use jiff::Timestamp;
use sqlx::PgPool;
use sqlx::Row;
use uuid::Uuid;

use crate::ai::BoxFuture;
use crate::ai::usage::{BudgetCounter, UsageRecord, UsageStore};
use crate::db::DbError;
use crate::safe_cause::purge_failed;

const TAKE_RATE_SLOT: &str = "\
INSERT INTO llm_rate_windows AS w (organization_id, window_start, calls)
SELECT $1, to_timestamp($2), 1 WHERE $3 >= 1
ON CONFLICT (organization_id, window_start) DO UPDATE
    SET calls = w.calls + 1
    WHERE w.calls < $3
RETURNING w.calls";

const RESERVE: &str = "\
WITH budget AS (
    SELECT COALESCE(
        (SELECT monthly_token_budget FROM llm_token_budget_overrides WHERE organization_id = $1),
        $4::bigint
    ) AS tokens
)
INSERT INTO llm_token_budgets AS b (organization_id, window_start, used_tokens, reserved_tokens)
SELECT $1, to_timestamp($2), 0, $3 FROM budget WHERE $3 <= budget.tokens
ON CONFLICT (organization_id, window_start) DO UPDATE
    SET reserved_tokens = b.reserved_tokens + EXCLUDED.reserved_tokens
    WHERE b.used_tokens::numeric + b.reserved_tokens + EXCLUDED.reserved_tokens
        <= (SELECT tokens FROM budget)
RETURNING b.used_tokens, b.reserved_tokens";

const SETTLE: &str = "\
UPDATE llm_token_budgets
SET reserved_tokens = GREATEST(reserved_tokens - $3, 0),
    used_tokens = LEAST(used_tokens::numeric + $4, 9223372036854775807)::bigint
WHERE organization_id = $1 AND window_start = to_timestamp($2)
RETURNING used_tokens, reserved_tokens";

const BUDGET_COUNTER: &str = "\
SELECT used_tokens, reserved_tokens FROM llm_token_budgets
WHERE organization_id = $1 AND window_start = to_timestamp($2)";

const SET_OVERRIDE: &str = "\
INSERT INTO llm_token_budget_overrides (organization_id, monthly_token_budget) VALUES ($1, $2)
ON CONFLICT (organization_id) DO UPDATE SET monthly_token_budget = EXCLUDED.monthly_token_budget";

const REMOVE_OVERRIDE: &str = "DELETE FROM llm_token_budget_overrides WHERE organization_id = $1";

const INSERT_RECORD: &str = "\
INSERT INTO llm_usage_records (
    id, organization_id, purpose, operation, provider, model, input_tokens, output_tokens,
    attempts, truncated_inputs, duration_ms, outcome, request_id, occurred_at
) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, to_timestamp($14::float8 / 1000000))";

const PURGE_RATE_WINDOWS: &str =
    "DELETE FROM llm_rate_windows WHERE window_start < to_timestamp($1)";

/// Counters and usage records in PostgreSQL. Needs the migrations from [`crate::db::migrate`].
#[derive(Debug, Clone)]
pub struct PgUsageStore {
    pool: PgPool,
}

impl PgUsageStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    /// Deletes every rate window that started before the window containing `now`. Returns the
    /// number of rows deleted. Run by the periodic purge job.
    pub async fn purge_expired_rate_windows(&self, now: Timestamp) -> Result<u64, DbError> {
        let (current, _) = crate::ai::usage::rate_window(now);
        let done = sqlx::query(PURGE_RATE_WINDOWS)
            .bind(current.as_second())
            .execute(&self.pool)
            .await
            .map_err(DbError::from)
            .inspect_err(|error| purge_failed("llm_rate_windows", None, None, error))?;
        Ok(done.rows_affected())
    }
}

/// Token counts are `bigint` in PostgreSQL.
fn to_db(tokens: u64) -> i64 {
    i64::try_from(tokens).unwrap_or(i64::MAX)
}

fn counter(row: &sqlx::postgres::PgRow) -> Result<BudgetCounter, DbError> {
    let used: i64 = row.try_get(0)?;
    let reserved: i64 = row.try_get(1)?;
    Ok(BudgetCounter {
        used: u64::try_from(used).unwrap_or(0),
        reserved: u64::try_from(reserved).unwrap_or(0),
    })
}

impl UsageStore for PgUsageStore {
    fn take_rate_slot(
        &self,
        organization_id: Uuid,
        window_start: Timestamp,
        limit: u32,
    ) -> BoxFuture<'_, Result<bool, DbError>> {
        Box::pin(async move {
            let row = sqlx::query(TAKE_RATE_SLOT)
                .bind(organization_id)
                .bind(window_start.as_second())
                .bind(i32::try_from(limit).unwrap_or(i32::MAX))
                .fetch_optional(&self.pool)
                .await?;
            Ok(row.is_some())
        })
    }

    fn reserve(
        &self,
        organization_id: Uuid,
        window_start: Timestamp,
        tokens: u64,
        default_limit: u64,
    ) -> BoxFuture<'_, Result<Option<BudgetCounter>, DbError>> {
        Box::pin(async move {
            let row = sqlx::query(RESERVE)
                .bind(organization_id)
                .bind(window_start.as_second())
                .bind(to_db(tokens))
                .bind(to_db(default_limit))
                .fetch_optional(&self.pool)
                .await?;
            row.as_ref().map(counter).transpose()
        })
    }

    fn settle(
        &self,
        organization_id: Uuid,
        window_start: Timestamp,
        reserved: u64,
        actual: u64,
    ) -> BoxFuture<'_, Result<BudgetCounter, DbError>> {
        Box::pin(async move {
            let row = sqlx::query(SETTLE)
                .bind(organization_id)
                .bind(window_start.as_second())
                .bind(to_db(reserved))
                .bind(to_db(actual))
                .fetch_one(&self.pool)
                .await?;
            counter(&row)
        })
    }

    fn budget_counter(
        &self,
        organization_id: Uuid,
        window_start: Timestamp,
    ) -> BoxFuture<'_, Result<BudgetCounter, DbError>> {
        Box::pin(async move {
            let row = sqlx::query(BUDGET_COUNTER)
                .bind(organization_id)
                .bind(window_start.as_second())
                .fetch_optional(&self.pool)
                .await?;
            Ok(row.as_ref().map(counter).transpose()?.unwrap_or_default())
        })
    }

    fn set_budget_override(
        &self,
        organization_id: Uuid,
        monthly_tokens: Option<u64>,
    ) -> BoxFuture<'_, Result<(), DbError>> {
        Box::pin(async move {
            match monthly_tokens {
                Some(tokens) => {
                    sqlx::query(SET_OVERRIDE)
                        .bind(organization_id)
                        .bind(to_db(tokens))
                        .execute(&self.pool)
                        .await?
                }
                None => {
                    sqlx::query(REMOVE_OVERRIDE)
                        .bind(organization_id)
                        .execute(&self.pool)
                        .await?
                }
            };
            Ok(())
        })
    }

    fn record<'a>(&'a self, record: &'a UsageRecord) -> BoxFuture<'a, Result<(), DbError>> {
        Box::pin(async move {
            let occurred_micros = record.occurred_at.as_microsecond();
            sqlx::query(INSERT_RECORD)
                .bind(record.id)
                .bind(record.organization_id)
                .bind(record.purpose)
                .bind(record.operation.as_str())
                .bind(record.provider.map(|p| p.as_str()))
                .bind(record.model.as_deref())
                .bind(to_db(record.input_tokens))
                .bind(to_db(record.output_tokens))
                .bind(i32::try_from(record.attempts).unwrap_or(i32::MAX))
                .bind(i32::try_from(record.truncated_inputs).unwrap_or(i32::MAX))
                .bind(i64::try_from(record.duration.as_millis()).unwrap_or(i64::MAX))
                .bind(record.outcome.as_str())
                .bind(record.request_id.as_str())
                .bind(occurred_micros)
                .execute(&self.pool)
                .await?;
            Ok(())
        })
    }
}

impl PgUsageStore {
    /// Confirm the reservation before dispatch, even if the COMMIT reply was lost.
    pub async fn reserve_architect(
        &self,
        ctx: &crate::ai::AiCallContext,
        unit: crate::ids::BusinessUnitId,
        job: crate::ids::JobId,
        actor: crate::privacy::audit::Actor,
        settings: &crate::ai::GatewaySettings,
    ) -> Result<Uuid, DbError> {
        use crate::ai::GatewaySettings;
        // Initial generation and one schema repair can each exhaust all retries.
        // Allow an extra hour for scheduling, credential lookup and persistence.
        let retries = GatewaySettings::MAX_TRANSIENT_RETRIES;
        let pause = settings
            .backoff_base
            .saturating_mul(1 << retries)
            .max(GatewaySettings::MAX_RETRY_AFTER);
        let lifetime = settings
            .request_timeout
            .saturating_mul(2 * (1 + retries))
            .saturating_add(pause.saturating_mul(2 * retries))
            .saturating_add(std::time::Duration::from_secs(3600));
        let id = Uuid::new_v4();
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO llm_usage_records
             (id, organization_id, purpose, operation, input_tokens, output_tokens,
              attempts, truncated_inputs, duration_ms, outcome, request_id, occurred_at,
              pending_unit_id, pending_job_id, pending_actor_kind, pending_actor_id, pending_until, pending_prompt_version)
             VALUES ($1, $2, $3, 'structured', 0, 0, 0, 0, 0, 'pending', $4,
                     clock_timestamp(), $5, $6, $7, $8, clock_timestamp() + make_interval(secs => $9), $10)",
        )
        .bind(id)
        .bind(ctx.organization_id)
        .bind(crate::jobs::architect::PURPOSE)
        .bind(&ctx.request_id)
        .bind(unit.as_uuid())
        .bind(job.as_uuid())
        .bind(actor.kind())
        .bind(actor.id())
        .bind(lifetime.as_secs_f64())
        .bind(crate::jobs::architect::PROMPT_VERSION)
        .execute(&mut *tx)
        .await?;
        if let Err(error) = tx.commit().await {
            let visible: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT FROM llm_usage_records
                 WHERE organization_id = $1 AND id = $2 AND outcome = 'pending')",
            )
            .bind(ctx.organization_id)
            .bind(id)
            .fetch_one(&self.pool)
            .await?;
            if !visible {
                return Err(error.into());
            }
        }
        Ok(id)
    }
}

impl PgUsageStore {
    /// Interrupt one bounded batch of abandoned attempts. The caller commits the
    /// usage transition and its audits together. Never replay provider requests.
    pub async fn recover_architect(tx: &mut crate::tenancy::TenantTx) -> Result<usize, DbError> {
        use crate::ids::{ApiKeyId, BusinessUnitId, JobId, UserId};
        use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject, TraceId};

        let org = tx.organization_id().as_uuid();
        let rows = sqlx::query(
            "WITH abandoned AS (
                 SELECT id, pending_unit_id, pending_job_id, pending_actor_kind, pending_actor_id, pending_prompt_version, request_id
                 FROM llm_usage_records
                 WHERE organization_id = $1 AND outcome = 'pending'
                   AND pending_until < now()
                 ORDER BY pending_until, id LIMIT 32 FOR UPDATE SKIP LOCKED
             )
             UPDATE llm_usage_records AS u
             SET outcome = 'interrupted', pending_unit_id = NULL, pending_job_id = NULL,
                 pending_actor_kind = NULL, pending_actor_id = NULL, pending_until = NULL, pending_prompt_version = NULL
             FROM abandoned AS a
             WHERE u.organization_id = $1 AND u.id = a.id AND u.outcome = 'pending'
             RETURNING a.*",
        )
        .bind(org)
        .fetch_all(tx.conn())
        .await?;
        for row in &rows {
            let id = row.try_get("pending_actor_id")?;
            // architect_pending_context restricts reservations to these two actors.
            let actor = match row.try_get::<&str, _>("pending_actor_kind")? {
                "user" => Actor::User(UserId::from_uuid(id)),
                "api_key" => Actor::ApiKey(ApiKeyId::from_uuid(id)),
                _ => return Err(sqlx::Error::Protocol("invalid pending actor".into()).into()),
            };
            crate::repo::audit_logs::append(
                tx,
                &NewAuditEntry {
                    business_unit_id: Some(BusinessUnitId::from_uuid(
                        row.try_get("pending_unit_id")?,
                    )),
                    actor,
                    subject: Subject::Job(JobId::from_uuid(row.try_get("pending_job_id")?)),
                    event: AuditEvent::JobAiDraftGenerated {
                        provider: None,
                        model: None,
                        prompt_version: row.try_get("pending_prompt_version")?,
                        usage_record_id: row.try_get("id")?,
                        outcome: "interrupted",
                        finding_rule_ids: Vec::new(),
                    },
                    trace_id: TraceId::parse(row.try_get("request_id")?),
                    occurred_at: Timestamp::now(),
                },
            )
            .await?;
        }
        Ok(rows.len())
    }
}

impl PgUsageStore {
    /// Only the winner of the pending transition appends the audit. A previous
    /// committed completion is safe to acknowledge after losing the COMMIT reply.
    pub async fn finalize_architect(
        tx: &mut crate::tenancy::TenantTx,
        record: &UsageRecord,
        entry: &crate::privacy::audit::NewAuditEntry,
    ) -> Result<(), DbError> {
        let org = tx.organization_id().as_uuid();
        if org != record.organization_id {
            return Err(sqlx::Error::RowNotFound.into());
        }
        let updated = sqlx::query(
            "UPDATE llm_usage_records SET provider=$3, model=$4, input_tokens=$5, output_tokens=$6,
             attempts=$7, truncated_inputs=$8, duration_ms=$9, outcome=$10,
             pending_unit_id=NULL, pending_job_id=NULL, pending_actor_kind=NULL, pending_actor_id=NULL, pending_until=NULL, pending_prompt_version=NULL
             WHERE organization_id=$1 AND id=$2 AND outcome='pending'",
        ).bind(org).bind(record.id).bind(record.provider.map(|p| p.as_str())).bind(&record.model)
        .bind(to_db(record.input_tokens)).bind(to_db(record.output_tokens))
        .bind(i32::try_from(record.attempts).unwrap_or(i32::MAX))
        .bind(i32::try_from(record.truncated_inputs).unwrap_or(i32::MAX))
        .bind(i64::try_from(record.duration.as_millis()).unwrap_or(i64::MAX))
        .bind(record.outcome.as_str()).execute(tx.conn()).await?;
        if updated.rows_affected() == 1 {
            crate::repo::audit_logs::append(tx, entry).await?;
        } else {
            sqlx::query("SELECT id FROM llm_usage_records WHERE organization_id=$1 AND id=$2 AND outcome=$3")
                .bind(org).bind(record.id).bind(record.outcome.as_str()).fetch_one(tx.conn()).await?;
        }
        Ok(())
    }
}

impl PgUsageStore {
    /// Discover only tenant IDs at system scope. Process each tenant separately
    /// so a failed audit in one does not prevent other tenants from recovering.
    pub async fn recover_abandoned_architect(&self) -> Result<(), DbError> {
        use crate::tenancy::{SystemTx, TenantScope, TenantTx};
        let logged = |organization, error: &DbError| {
            purge_failed("architect_attempts", organization, None, error);
        };
        let listed: Result<Vec<Uuid>, DbError> = async {
            let mut system = SystemTx::begin(&self.pool).await?;
            let organizations = sqlx::query_scalar(
                "SELECT o.id FROM organizations o WHERE EXISTS (
                    SELECT 1 FROM llm_usage_records u WHERE u.organization_id=o.id
                    AND outcome='pending' AND pending_until < now()
                ) ORDER BY o.id",
            )
            .fetch_all(system.conn())
            .await?;
            system.commit().await?;
            Ok(organizations)
        }
        .await;
        let organizations = listed.inspect_err(|error| logged(None, error))?;
        let mut result = Ok(());
        for id in organizations {
            let scope = TenantScope::new(crate::ids::OrganizationId::from_uuid(id));
            let batch = async {
                let mut tx = TenantTx::begin(&self.pool, &scope).await?;
                Self::recover_architect(&mut tx).await?;
                tx.commit().await
            }
            .await;
            result = result.and(batch.inspect_err(|error| logged(Some(id), error)));
        }
        result
    }
}
