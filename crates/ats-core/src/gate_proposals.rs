//! Gate decision proposals (MCP spec §5.5, §6.3a; ADR 0020 B1, B2): what `/mcp` records instead
//! of deciding a human gate. Nothing here decides anything; the person confirms a proposal in
//! their own session, and the gate's own module makes the change.
//!
//! In the lock order of ADR 0020 B1 the proposal rows come after the `sessions` rows and before
//! the rows of the gate. A writer of proposals therefore holds the user's authorization lock
//! first: exclusive to propose and to revoke, shared to confirm and to cancel.
//!
//! A proposal leaves `pending` once. One that nobody touched leaves it when it expires, which
//! [`Proposal::status`] reports without a write.

use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use sqlx::Row;
use sqlx::postgres::{PgPool, PgRow};
use uuid::Uuid;

use crate::ai::Clock;
use crate::auth::OrgRole;
use crate::db::DbError;
use crate::ids::{
    ApiKeyId, BusinessUnitId, JobApprovalId, JobId, McpGateProposalId, OrganizationId,
    SessionId, UserId,
};
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject, TraceId};
use crate::repo::{self, from_micros, micros, tenant_sql};
use crate::tenancy::{SystemTx, TenantScope, TenantTx};

/// How long a proposal can be confirmed.
pub const LIFETIME: Duration = Duration::from_secs(60 * 60);
/// How long a proposal is kept after it leaves `pending`.
pub const RETENTION: Duration = Duration::from_secs(30 * 24 * 60 * 60);
const PURGE_BATCH: i64 = 500;

/// The human gate a proposal is for. S4 adds the shortlist and offer gates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gate {
    JobApproval,
}

impl Gate {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::JobApproval => "job_approval",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        (text == "job_approval").then_some(Self::JobApproval)
    }
}

/// The proposed decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Approve,
    Reject,
}

impl Decision {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Approve => "approve",
            Self::Reject => "reject",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "approve" => Some(Self::Approve),
            "reject" => Some(Self::Reject),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Pending,
    Confirmed,
    Superseded,
    Expired,
    Cancelled,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Confirmed => "confirmed",
            Self::Superseded => "superseded",
            Self::Expired => "expired",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        [
            Self::Pending,
            Self::Confirmed,
            Self::Superseded,
            Self::Expired,
            Self::Cancelled,
        ]
        .into_iter()
        .find(|status| status.as_str() == text)
    }
}

/// One proposed decision.
#[derive(Clone)]
pub struct Proposal {
    pub id: McpGateProposalId,
    pub business_unit_id: BusinessUnitId,
    pub user_id: UserId,
    /// The MCP key that carried it; `None` for a playground session call.
    pub via_api_key_id: Option<ApiKeyId>,
    /// `tlv_<key_id>` of that key.
    pub via_key_prefix: Option<String>,
    pub gate: Gate,
    pub job_id: JobId,
    /// The submission the decision was checked against.
    pub approval_id: JobApprovalId,
    pub decision: Decision,
    /// Untrusted text: never log it.
    pub comment: Option<String>,
    pub status: Status,
    pub created_at: Timestamp,
    pub expires_at: Timestamp,
}

impl std::fmt::Debug for Proposal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Proposal")
            .field("id", &self.id)
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

/// A decision to record on a job approval.
pub struct NewProposal<'a> {
    pub business_unit_id: BusinessUnitId,
    pub user_id: UserId,
    pub via_api_key_id: Option<ApiKeyId>,
    pub job_id: JobId,
    pub approval_id: JobApprovalId,
    pub decision: Decision,
    pub comment: Option<&'a str>,
    /// The caller as `/mcp` records it.
    pub actor: Actor,
    pub trace_id: Option<TraceId>,
    pub now: Timestamp,
}

/// Records `new` as pending, in place of the person's earlier pending proposal for the same job,
/// and writes `mcp_gate_proposal.created`. The caller holds the person's exclusive authorization
/// lock.
pub async fn record(
    tx: &mut TenantTx,
    new: NewProposal<'_>,
) -> Result<(McpGateProposalId, Timestamp), DbError> {
    let organization_id = tx.organization_id().as_uuid();
    let gate = Gate::JobApproval;
    sqlx::query(&tenant_sql(
        "UPDATE mcp_gate_proposals SET
             status = CASE WHEN expires_at <= to_timestamp($5::float8 / 1000000)
                           THEN 'expired' ELSE 'superseded' END,
             closed_at = LEAST(expires_at, to_timestamp($5::float8 / 1000000))
         WHERE /*tenant*/organization_id = $1 AND user_id = $2 AND gate = $3
           AND subject_id = $4 AND status = 'pending'",
    ))
    .bind(organization_id)
    .bind(new.user_id.as_uuid())
    .bind(gate.as_str())
    .bind(new.job_id.as_uuid())
    .bind(micros(new.now))
    .execute(tx.conn())
    .await?;
    let id = McpGateProposalId::new();
    sqlx::query(
        "INSERT INTO mcp_gate_proposals (id, organization_id, business_unit_id, user_id,
             via_api_key_id, gate, subject_id, binding, decision, comment, status,
             created_at, expires_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, jsonb_build_object('approval_id', $8::uuid), $9, $10,
             'pending', to_timestamp($11::float8 / 1000000),
             to_timestamp($11::float8 / 1000000) + interval '1 hour')",
    )
    .bind(id.as_uuid())
    .bind(organization_id)
    .bind(new.business_unit_id.as_uuid())
    .bind(new.user_id.as_uuid())
    .bind(new.via_api_key_id.map(ApiKeyId::as_uuid))
    .bind(gate.as_str())
    .bind(new.job_id.as_uuid())
    .bind(new.approval_id.as_uuid())
    .bind(new.decision.as_str())
    .bind(new.comment)
    .bind(micros(new.now))
    .execute(tx.conn())
    .await?;
    repo::audit_logs::append(
        tx,
        &NewAuditEntry {
            business_unit_id: Some(new.business_unit_id),
            actor: new.actor,
            subject: Subject::Job(new.job_id),
            event: AuditEvent::McpGateProposalCreated {
                proposal_id: id,
                gate,
                subject_id: new.job_id.as_uuid(),
                decision: new.decision,
                via_api_key_id: new.via_api_key_id,
            },
            trace_id: new.trace_id,
            occurred_at: new.now,
        },
    )
    .await?;
    let expires_at = new.now + SignedDuration::from_secs(3600);
    Ok((id, expires_at))
}

macro_rules! select_proposal {
    ($rest:literal) => {
        concat!(
            "SELECT p.id, p.business_unit_id, p.user_id, p.via_api_key_id, k.key_id, p.gate,
       p.subject_id, (p.binding ->> 'approval_id')::uuid AS approval_id, p.decision, p.comment,
       p.status,
       (extract(epoch FROM p.created_at) * 1000000)::bigint AS created_at,
       (extract(epoch FROM p.expires_at) * 1000000)::bigint AS expires_at
FROM mcp_gate_proposals p
LEFT JOIN api_keys k ON k.organization_id = p.organization_id AND k.id = p.via_api_key_id
",
            $rest
        )
    };
}

const GET: &str = select_proposal!(
    "WHERE /*tenant*/p.organization_id = $1 AND p.user_id = $2 AND p.id = $3"
);

const LOCK: &str = select_proposal!(
    "WHERE /*tenant*/p.organization_id = $1 AND p.user_id = $2 AND p.id = $3
FOR UPDATE OF p"
);

/// `$3` is the effective status at `$4`.
const PAGE: &str = select_proposal!(
    "WHERE /*tenant*/p.organization_id = $1 AND p.user_id = $2
  AND CASE WHEN p.status = 'pending' AND p.expires_at <= to_timestamp($4::float8 / 1000000)
           THEN 'expired' ELSE p.status END = $3
  AND ($5::bigint IS NULL OR (p.created_at, p.id) < (to_timestamp($5::float8 / 1000000), $6::uuid))
ORDER BY p.created_at DESC, p.id DESC
LIMIT $7"
);

fn read(row: &PgRow, now: Timestamp) -> Result<Proposal, DbError> {
    let unknown = |column: &str| sqlx::Error::Decode(format!("unknown {column}").into());
    let gate: String = row.try_get("gate")?;
    let decision: String = row.try_get("decision")?;
    let status: String = row.try_get("status")?;
    let expires_at = from_micros(row.try_get("expires_at")?);
    let status = match Status::parse(&status).ok_or_else(|| unknown("status"))? {
        Status::Pending if expires_at <= now => Status::Expired,
        status => status,
    };
    let key_id: Option<String> = row.try_get("key_id")?;
    Ok(Proposal {
        id: McpGateProposalId::from_uuid(row.try_get("id")?),
        business_unit_id: BusinessUnitId::from_uuid(row.try_get("business_unit_id")?),
        user_id: UserId::from_uuid(row.try_get("user_id")?),
        via_api_key_id: row
            .try_get::<Option<Uuid>, _>("via_api_key_id")?
            .map(ApiKeyId::from_uuid),
        via_key_prefix: key_id.as_deref().map(crate::auth::api_keys::display_prefix),
        gate: Gate::parse(&gate).ok_or_else(|| unknown("gate"))?,
        job_id: JobId::from_uuid(row.try_get("subject_id")?),
        approval_id: JobApprovalId::from_uuid(row.try_get("approval_id")?),
        decision: Decision::parse(&decision).ok_or_else(|| unknown("decision"))?,
        comment: row.try_get("comment")?,
        status,
        created_at: from_micros(row.try_get("created_at")?),
        expires_at,
    })
}

async fn fetch(
    tx: &mut TenantTx,
    query: &'static str,
    user_id: UserId,
    id: McpGateProposalId,
    now: Timestamp,
) -> Result<Option<Proposal>, DbError> {
    let organization_id = tx.organization_id();
    let row = sqlx::query(&tenant_sql(query))
        .bind(organization_id.as_uuid())
        .bind(user_id.as_uuid())
        .bind(id.as_uuid())
        .fetch_optional(tx.conn())
        .await?;
    row.as_ref().map(|row| read(row, now)).transpose()
}

/// The user's own proposal `id`: another user's is `None`.
pub async fn get(
    tx: &mut TenantTx,
    user_id: UserId,
    id: McpGateProposalId,
    now: Timestamp,
) -> Result<Option<Proposal>, DbError> {
    fetch(tx, GET, user_id, id, now).await
}

/// [`get`] with the proposal's row locked `FOR UPDATE`.
pub async fn lock(
    tx: &mut TenantTx,
    user_id: UserId,
    id: McpGateProposalId,
    now: Timestamp,
) -> Result<Option<Proposal>, DbError> {
    fetch(tx, LOCK, user_id, id, now).await
}

/// Up to `limit` of the user's proposals that are `status` at `now`, newest first, after the
/// position `after`.
pub async fn page(
    tx: &mut TenantTx,
    user_id: UserId,
    status: Status,
    after: Option<(Timestamp, McpGateProposalId)>,
    limit: u32,
    now: Timestamp,
) -> Result<Vec<Proposal>, DbError> {
    let organization_id = tx.organization_id();
    let rows = sqlx::query(&tenant_sql(PAGE))
        .bind(organization_id.as_uuid())
        .bind(user_id.as_uuid())
        .bind(status.as_str())
        .bind(micros(now))
        .bind(after.map(|(at, _)| micros(at)))
        .bind(after.map(|(_, id)| id.as_uuid()))
        .bind(i64::from(limit))
        .fetch_all(tx.conn())
        .await?;
    rows.iter().map(|row| read(row, now)).collect()
}

/// Moves a locked `pending` proposal to `status`. A proposal that already left `pending` stays
/// as it is.
pub async fn close(
    tx: &mut TenantTx,
    id: McpGateProposalId,
    status: Status,
    now: Timestamp,
) -> Result<(), DbError> {
    let organization_id = tx.organization_id();
    sqlx::query(&tenant_sql(
        "UPDATE mcp_gate_proposals SET
             status = $3,
             closed_at = to_timestamp($4::float8 / 1000000),
             confirmed_at = CASE WHEN $3 = 'confirmed'
                                 THEN to_timestamp($4::float8 / 1000000) END
         WHERE /*tenant*/organization_id = $1 AND id = $2 AND status = 'pending'",
    ))
    .bind(organization_id.as_uuid())
    .bind(id.as_uuid())
    .bind(status.as_str())
    .bind(micros(now))
    .execute(tx.conn())
    .await?;
    Ok(())
}

async fn cancel(
    tx: &mut TenantTx,
    user_id: Option<UserId>,
    api_key_id: Option<ApiKeyId>,
    keys_only: bool,
    now: Timestamp,
) -> Result<(), DbError> {
    let organization_id = tx.organization_id();
    sqlx::query(&tenant_sql(
        "UPDATE mcp_gate_proposals SET
             status = CASE WHEN expires_at <= to_timestamp($5::float8 / 1000000)
                           THEN 'expired' ELSE 'cancelled' END,
             closed_at = LEAST(expires_at, to_timestamp($5::float8 / 1000000))
         WHERE /*tenant*/organization_id = $1 AND status = 'pending'
           AND ($2::uuid IS NULL OR user_id = $2)
           AND ($3::uuid IS NULL OR via_api_key_id = $3)
           AND (NOT $4 OR via_api_key_id IS NOT NULL)",
    ))
    .bind(organization_id.as_uuid())
    .bind(user_id.map(UserId::as_uuid))
    .bind(api_key_id.map(ApiKeyId::as_uuid))
    .bind(keys_only)
    .bind(micros(now))
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// Cancels the pending proposals one key carried, in the transaction that revokes it.
pub async fn cancel_for_key(
    tx: &mut TenantTx,
    api_key_id: ApiKeyId,
    now: Timestamp,
) -> Result<(), DbError> {
    cancel(tx, None, Some(api_key_id), false, now).await
}

/// Cancels the pending proposals the user's keys carried, in the transaction of a password change
/// or reset, which revokes them all.
pub async fn cancel_for_user_keys(
    tx: &mut TenantTx,
    user_id: UserId,
    now: Timestamp,
) -> Result<(), DbError> {
    cancel(tx, Some(user_id), None, true, now).await
}

/// Cancels every pending proposal of the user, in the transaction that deactivates them.
pub async fn cancel_for_user(
    tx: &mut TenantTx,
    user_id: UserId,
    now: Timestamp,
) -> Result<(), DbError> {
    cancel(tx, Some(user_id), None, false, now).await
}

/// Locks the MCP key `FOR SHARE` and says whether it is still the user's and neither revoked nor
/// expired, at the clock reading taken after the lock.
pub async fn share_live_key(
    tx: &mut TenantTx,
    api_key_id: ApiKeyId,
    user_id: UserId,
    clock: &dyn Clock,
) -> Result<bool, DbError> {
    let organization_id = tx.organization_id();
    let row = sqlx::query(&tenant_sql(
        "SELECT (extract(epoch FROM expires_at) * 1000000)::bigint AS expires_at,
                revoked_at IS NOT NULL AS revoked
         FROM api_keys
         WHERE /*tenant*/organization_id = $1 AND id = $2 AND user_id = $3 AND kind = 'mcp'
         FOR SHARE",
    ))
    .bind(organization_id.as_uuid())
    .bind(api_key_id.as_uuid())
    .bind(user_id.as_uuid())
    .fetch_optional(tx.conn())
    .await?;
    let Some(row) = row else { return Ok(false) };
    let revoked: bool = row.try_get("revoked")?;
    Ok(!revoked && from_micros(row.try_get("expires_at")?) > clock.now())
}

/// Locks the user's row `FOR SHARE`: the organization role of an active user, else `None`.
pub async fn share_active_user(
    tx: &mut TenantTx,
    user_id: UserId,
) -> Result<Option<OrgRole>, DbError> {
    Ok(repo::users::share_standing(tx, user_id)
        .await?
        .filter(|standing| standing.status == Some(crate::auth::UserStatus::Active))
        .and_then(|standing| standing.org_role))
}

/// Locks the session's row `FOR SHARE` and says whether it is still the user's and live.
pub async fn share_live_session(
    tx: &mut TenantTx,
    session_id: SessionId,
    user_id: UserId,
    clock: &dyn Clock,
) -> Result<bool, DbError> {
    let times = repo::sessions::share_times(tx, session_id).await?;
    let now = clock.now();
    Ok(times
        .is_some_and(|times| times.user_id == user_id && !times.revoked_or_expired(now)))
}

/// Deletes the proposals that left `pending` more than 30 days ago, in batches. Returns how many.
pub async fn purge(pool: &PgPool, clock: &dyn Clock) -> Result<u64, DbError> {
    let cutoff = micros(clock.now()) - i64::try_from(RETENTION.as_micros()).unwrap_or(i64::MAX);
    let mut system = SystemTx::begin(pool).await?;
    let organizations: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM organizations ORDER BY id")
        .fetch_all(system.conn())
        .await?;
    system.commit().await?;
    let mut deleted = 0;
    for organization in organizations {
        let scope = TenantScope::new(OrganizationId::from_uuid(organization));
        loop {
            let mut tx = TenantTx::begin(pool, &scope).await?;
            let batch = sqlx::query(&tenant_sql(
                "DELETE FROM mcp_gate_proposals WHERE id IN (
                     SELECT id FROM mcp_gate_proposals
                     WHERE /*tenant*/organization_id = $1
                       AND COALESCE(closed_at, expires_at) < to_timestamp($2::float8 / 1000000)
                     LIMIT $3)",
            ))
            .bind(organization)
            .bind(cutoff)
            .bind(PURGE_BATCH)
            .execute(tx.conn())
            .await?
            .rows_affected();
            tx.commit().await?;
            deleted += batch;
            if batch < PURGE_BATCH.unsigned_abs() {
                break;
            }
        }
    }
    Ok(deleted)
}
