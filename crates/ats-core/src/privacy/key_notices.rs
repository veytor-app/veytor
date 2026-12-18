//! Durable audit outcomes for informational contact-key emails. Only the original
//! request has the recipient. Recovery can audit an outcome, but it can never send.

use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use sqlx::{PgPool, Row};
use uuid::Uuid;

use crate::config::DatabaseSettings;
use crate::db::DbError;
use crate::email::{EmailError, EmailSender, OutboundEmail};
use crate::ids::{ApiKeyId, BusinessUnitId, CandidateId, OrganizationId, UserId};
use crate::privacy::audit::{Actor, AuditEvent, ContactKey, TraceId, Undelivered};
use crate::privacy::notice::{self, AuditContext};
use crate::repo::{candidates, from_micros, micros, tenant_sql};
use crate::tenancy::{SystemTx, TenantScope, TenantTx};

const OUTCOME_GRACE: SignedDuration = SignedDuration::from_mins(10);
const SEND_TIMEOUT: Duration = Duration::from_secs(60);

/// In the key write transaction, record that an audit outcome will be needed.
pub async fn prepare(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    key: ContactKey,
    context: &AuditContext,
    now: Timestamp,
) -> Result<Uuid, DbError> {
    let actor = context
        .actor
        .id()
        .ok_or_else(|| DbError::Query("missing key notice actor".into()))?;
    let id = Uuid::new_v4();
    let trace_id = context
        .trace_id
        .as_ref()
        .and_then(|trace| Uuid::try_parse(trace.as_str()).ok());
    sqlx::query(
        "INSERT INTO key_notice_outcomes
         (id, organization_id, business_unit_id, candidate_id, key_kind, actor_kind,
          actor_id, trace_id, state, at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'pending', to_timestamp($9::float8 / 1000000))",
    )
    .bind(id)
    .bind(tx.organization_id().as_uuid())
    .bind(unit.as_uuid())
    .bind(candidate.as_uuid())
    .bind(key.as_str())
    .bind(context.actor.kind())
    .bind(actor)
    .bind(trace_id)
    .bind(micros(
        now.checked_add(OUTCOME_GRACE).unwrap_or(Timestamp::MAX),
    ))
    .execute(tx.conn())
    .await?;
    Ok(id)
}

const CANDIDATE_REFERENCE: &str = "SELECT business_unit_id, candidate_id FROM key_notice_outcomes
WHERE /*tenant*/organization_id = $1 AND id = $2 AND state = 'pending'";

const CLAIM: &str = "UPDATE key_notice_outcomes
SET state = $4, at = to_timestamp($5::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND id = $2 AND state = 'pending'
  AND ($4 = 'failed' OR at > to_timestamp($3::float8 / 1000000))";

const SETTLE: &str = "UPDATE key_notice_outcomes
SET state = $3, at = to_timestamp($4::float8 / 1000000)
WHERE /*tenant*/organization_id = $1 AND id = $2 AND state = 'sending'";

/// Sends once after the candidate transaction commits. The provider result is saved
/// before attempting the audit write, so an audit failure cannot cause redelivery.
pub async fn send(
    pool: &PgPool,
    organization: OrganizationId,
    clock: &dyn crate::ai::Clock,
    sender: &dyn EmailSender,
    id: Uuid,
    message: OutboundEmail,
    lock_timeout: Duration,
) -> Result<(), DbError> {
    let scope = &TenantScope::new(organization);
    let mut tx = TenantTx::begin_guarded(pool, scope, lock_timeout).await?;
    let reference: Option<(Uuid, Uuid)> = sqlx::query_as(&tenant_sql(CANDIDATE_REFERENCE))
        .bind(organization.as_uuid())
        .bind(id)
        .fetch_optional(tx.conn())
        .await?;
    let Some((unit, candidate)) = reference else {
        return Ok(());
    };
    // Serialize authorization with erasure, taking the candidate lock before the outcome lock.
    let live = candidates::get_for_update(
        &mut tx,
        BusinessUnitId::from_uuid(unit),
        CandidateId::from_uuid(candidate),
    )
    .await?
    .is_some_and(|candidate| !candidate.is_anonymized());

    let now = clock.now();
    let (state, at) = if live {
        (
            "sending",
            now.checked_add(OUTCOME_GRACE).unwrap_or(Timestamp::MAX),
        )
    } else {
        ("failed", now)
    };
    let claim = sqlx::query(&tenant_sql(CLAIM))
        .bind(organization.as_uuid())
        .bind(id)
        .bind(micros(now))
        .bind(state)
        .bind(micros(at))
        .execute(tx.conn())
        .await?;
    tx.commit().await?;
    if claim.rows_affected() == 0 {
        return Ok(());
    }
    if !live {
        write_one_audit(pool, scope, Some(id), now).await?;
        return Ok(());
    }

    let state = match tokio::time::timeout(SEND_TIMEOUT, sender.send(message)).await {
        Ok(Ok(_)) => "sent",
        Ok(Err(EmailError::Unavailable)) | Err(_) => "unknown",
        Ok(Err(_)) => "failed",
    };
    let now = clock.now();
    let mut tx = TenantTx::begin_guarded(pool, scope, lock_timeout).await?;
    sqlx::query(&tenant_sql(SETTLE))
        .bind(scope.organization_id().as_uuid())
        .bind(id)
        .bind(state)
        .bind(micros(now))
        .execute(tx.conn())
        .await?;
    tx.commit().await?;
    write_one_audit(pool, scope, Some(id), now).await?;
    Ok(())
}

const TAKE: &str = "DELETE FROM key_notice_outcomes AS outcome
WHERE /*tenant*/outcome.organization_id = $1 AND outcome.id = (
    SELECT ready.id FROM key_notice_outcomes AS ready
    WHERE ready.organization_id = $1 AND ($2::uuid IS NULL OR ready.id = $2)
      AND (ready.state IN ('sent', 'failed', 'unknown')
           OR ready.at <= to_timestamp($3::float8 / 1000000))
    ORDER BY ready.at, ready.id
    LIMIT 1 FOR UPDATE SKIP LOCKED
)
RETURNING business_unit_id, candidate_id, key_kind, actor_kind, actor_id, trace_id, state,
          (extract(epoch FROM at) * 1000000)::bigint AS occurred_at_micros";

async fn write_one_audit(
    pool: &PgPool,
    scope: &TenantScope,
    id: Option<Uuid>,
    now: Timestamp,
) -> Result<bool, DbError> {
    let mut tx =
        TenantTx::begin_guarded(pool, scope, DatabaseSettings::DEFAULT_LOCK_TIMEOUT).await?;
    let row = sqlx::query(&tenant_sql(TAKE))
        .bind(scope.organization_id().as_uuid())
        .bind(id)
        .bind(micros(now))
        .fetch_optional(tx.conn())
        .await?;
    let Some(row) = row else {
        return Ok(false);
    };
    let key = match row.try_get::<&str, _>("key_kind")? {
        "email" => ContactKey::Email,
        "phone" => ContactKey::Phone,
        _ => return Err(DbError::Query("invalid key notice kind".into())),
    };
    let actor_id: Uuid = row.try_get("actor_id")?;
    let actor = match row.try_get::<&str, _>("actor_kind")? {
        "user" => Actor::User(UserId::from_uuid(actor_id)),
        "api_key" => Actor::ApiKey(ApiKeyId::from_uuid(actor_id)),
        _ => return Err(DbError::Query("invalid key notice actor".into())),
    };
    let event = match row.try_get::<&str, _>("state")? {
        "sent" => AuditEvent::KeyNoticeSent {
            key,
            channel: "email",
        },
        "sending" | "unknown" => AuditEvent::KeyNoticeAmbiguous { key },
        "pending" | "failed" => AuditEvent::KeyNoticeUndelivered {
            key,
            reason: Undelivered::ChannelUnavailable,
        },
        _ => return Err(DbError::Query("invalid key notice state".into())),
    };
    let trace_id: Option<Uuid> = row.try_get("trace_id")?;
    let context = AuditContext {
        actor,
        trace_id: trace_id.and_then(|id| TraceId::parse(&id.to_string())),
    };
    notice::audit(
        &mut tx,
        BusinessUnitId::from_uuid(row.try_get("business_unit_id")?),
        CandidateId::from_uuid(row.try_get("candidate_id")?),
        &context,
        event,
        from_micros(row.try_get("occurred_at_micros")?),
    )
    .await?;
    tx.commit().await?;
    Ok(true)
}

/// Lists organization IDs with completed or expired outcomes. No recipient data is stored.
pub(crate) async fn organizations_due(pool: &PgPool, now: Timestamp) -> Result<Vec<Uuid>, DbError> {
    let mut tx = SystemTx::begin(pool).await?;
    let ids = sqlx::query_scalar(
        "SELECT DISTINCT organization_id FROM key_notice_outcomes
         WHERE state IN ('sent', 'failed', 'unknown') OR at <= to_timestamp($1::float8 / 1000000)
         ORDER BY organization_id",
    )
    .bind(micros(now))
    .fetch_all(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(ids)
}

/// Finishes one batch of audit writes. A full batch may leave work for a continuation.
pub(crate) async fn recover_batch(
    pool: &PgPool,
    scope: &TenantScope,
    now: Timestamp,
) -> Result<bool, DbError> {
    for _ in 0..100 {
        if !write_one_audit(pool, scope, None, now).await? {
            return Ok(false);
        }
    }
    Ok(true)
}
