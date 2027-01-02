//! Notice delivery and emergency key revocation (ADR 0017 B7).
use crate::{
    candidates::identity::{DigestKeys, ProofKind},
    db::DbError,
    ids::{BusinessUnitId, CandidateId},
    messaging::{ChannelKind, hash_key::HashKey},
    outreach::{
        inbound_email::InboundEmailEvent,
        keys::{LinkKey, LinkKeys},
    },
    pipeline::automations::StageEntryDispatch,
    privacy::{
        audit::{Actor, AuditEvent},
        notice::{AuditContext, NoticeOutcome, NoticeState, NoticeStatus},
    },
    queue::{StageEntryInput, StageEntryPurpose},
    repo::{self, candidates::Candidate, tenant_sql},
    tenancy::TenantTx,
};
use jiff::Timestamp;
use serde_json::json;
use std::sync::Arc;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gate {
    Given,
    Pending,
    NotGiven,
}

/// The caller holds the candidate lock. A legacy send without a covered address cannot
/// authorize a stage email, even when a sourcing profile was attached later.
pub async fn gate(
    tx: &mut TenantTx,
    candidate: CandidateId,
    keys: &DigestKeys,
) -> Result<Gate, DbError> {
    let Some(row) = locked(tx, candidate, true).await? else {
        return Ok(Gate::NotGiven);
    };
    let unit = row.business_unit_id;
    let profile = super::profile(tx, unit, candidate).await?;
    let state = repo::privacy_notice::get(tx, unit, candidate)
        .await?
        .ok_or(sqlx::Error::RowNotFound)?;
    let imported = profile.as_ref().is_some_and(|p| p.due_at.is_some());
    let given = if imported {
        profile.is_some_and(|p| p.given_at.is_some())
    } else {
        match state.status {
            None | Some(NoticeStatus::Recorded) => true,
            Some(NoticeStatus::Sent) => state.address.is_some_and(|(kind, digest)| {
                let Some(kind) = ProofKind::parse(&kind) else {
                    return false;
                };
                let current = match kind {
                    ProofKind::Email => row.email,
                    ProofKind::Phone => row.phone,
                };
                current.is_some_and(|value| {
                    keys.proof_key_digest(tx.organization_id(), kind, &value) == digest
                })
            }),
            _ => false,
        }
    };
    Ok(if given {
        Gate::Given
    } else if matches!(
        state.status,
        Some(NoticeStatus::Undelivered | NoticeStatus::Ambiguous)
    ) {
        Gate::NotGiven
    } else {
        Gate::Pending
    })
}

async fn locked(
    tx: &mut TenantTx,
    candidate: CandidateId,
    shared: bool,
) -> Result<Option<Candidate>, DbError> {
    let unit = sqlx::query_scalar::<_,Uuid>(&tenant_sql(
        "SELECT business_unit_id FROM candidates WHERE /*tenant*/organization_id = $1 AND id = $2 AND anonymized_at IS NULL"))
        .bind(tx.organization_id().as_uuid()).bind(candidate.as_uuid()).fetch_optional(tx.conn()).await?;
    let Some(unit) = unit.map(BusinessUnitId::from_uuid) else {
        return Ok(None);
    };
    let row = if shared {
        repo::candidates::get_for_share(tx, unit, candidate).await?
    } else {
        repo::candidates::get_for_update(tx, unit, candidate).await?
    };
    Ok(row.filter(|c| !c.is_anonymized()))
}

/// Read committed is required. The predicate must take its snapshot after waiting for
/// the advisory lock, even when the other transaction was uncommitted at entry.
async fn key_lock(tx: &mut TenantTx, key: &str, exclusive: bool) -> Result<bool, DbError> {
    let org = tx.organization_id().as_uuid();
    let sql = if exclusive {
        "SELECT pg_advisory_xact_lock(hashtextextended('outreach.link_key:' || $1::text || ':' || $2::text, 0))"
    } else {
        "SELECT pg_advisory_xact_lock_shared(hashtextextended('outreach.link_key:' || $1::text || ':' || $2::text, 0))"
    };
    sqlx::query(sql)
        .bind(org)
        .bind(key)
        .execute(tx.conn())
        .await?;
    Ok(sqlx::query_scalar(&tenant_sql(
        "SELECT NOT EXISTS (SELECT 1 FROM outreach_link_key_revocations WHERE /*tenant*/organization_id = $1 AND key_id = $2)"))
        .bind(org).bind(key).fetch_one(tx.conn()).await?)
}

pub struct Send {
    pub candidate: CandidateId,
    pub id: Uuid,
    key: String,
    hash: [u8; 32],
}

pub async fn claim(
    tx: &mut TenantTx,
    candidate: CandidateId,
    key: &LinkKey,
    hash: &HashKey,
) -> Result<Option<Send>, DbError> {
    claim_at(tx, candidate, key, hash, Timestamp::now()).await
}

async fn claim_at(
    tx: &mut TenantTx,
    candidate: CandidateId,
    key: &LinkKey,
    hash: &HashKey,
    now: Timestamp,
) -> Result<Option<Send>, DbError> {
    if !key_lock(tx, &key.id, false).await? {
        return Ok(None);
    }
    let Some(row) = locked(tx, candidate, false).await? else {
        return Ok(None);
    };
    if row.privacy_notice.is_none_or(|p| {
        p.status != NoticeStatus::Pending || p.outcome == Some(NoticeOutcome::Phone)
    }) {
        return Ok(None);
    }
    let Some(email) = row.email else {
        return Ok(None);
    };
    let org = tx.organization_id();
    let send = Send {
        candidate,
        id: Uuid::new_v4(),
        key: key.id.clone(),
        hash: hash.address_digest(org, ChannelKind::Email, &email),
    };
    let digest = hex::encode(send.hash);
    let changed = sqlx::query(&tenant_sql(
        "UPDATE candidate_sourcing_profiles SET privacy_notice_backstop = $3, privacy_notice_claimed_at = to_timestamp($5::float8/1000000)
         WHERE /*tenant*/organization_id = $1 AND candidate_id = $2
           AND privacy_notice_due_at IS NOT NULL AND privacy_notice_given_at IS NULL
           AND (privacy_notice_backstop->>'send_id' IS NULL
                OR (privacy_notice_backstop->>'undelivered_at' IS NOT NULL AND privacy_notice_backstop->>'email_hash' <> $4))
           AND NOT (privacy_notice_backstop->>'undelivered_at' IS NOT NULL AND privacy_notice_backstop->>'email_hash' = $4)"))
        .bind(org.as_uuid()).bind(candidate.as_uuid())
        .bind(json!({"send_id":send.id,"email_hash":digest,"link_key_id":send.key,"undelivered_at":null}))
        .bind(digest).bind(now.as_microsecond()).execute(tx.conn()).await?;
    Ok((changed.rows_affected() == 1).then_some(send))
}

async fn current(
    tx: &mut TenantTx,
    send: &Send,
    hash: &HashKey,
    shared: bool,
) -> Result<Option<Candidate>, DbError> {
    if !key_lock(tx, &send.key, false).await? {
        return Ok(None);
    }
    let Some(row) = locked(tx, send.candidate, shared).await? else {
        return Ok(None);
    };
    let org = tx.organization_id();
    if row
        .privacy_notice
        .is_none_or(|p| p.status != NoticeStatus::Pending)
    {
        return Ok(None);
    }
    if row
        .email
        .as_ref()
        .is_none_or(|email| hash.address_digest(org, ChannelKind::Email, email) != send.hash)
    {
        return Ok(None);
    }
    let matches:bool = sqlx::query_scalar(&tenant_sql(
        "SELECT EXISTS (SELECT 1 FROM candidate_sourcing_profiles
         WHERE /*tenant*/organization_id = $1 AND candidate_id = $2 AND privacy_notice_given_at IS NULL
         AND privacy_notice_backstop->>'send_id' = $3 AND privacy_notice_backstop->>'link_key_id' = $4
         AND privacy_notice_backstop->>'email_hash' = $5 AND privacy_notice_backstop->>'undelivered_at' IS NULL)"))
        .bind(org.as_uuid()).bind(send.candidate.as_uuid()).bind(send.id.to_string()).bind(&send.key)
        .bind(hex::encode(send.hash)).fetch_one(tx.conn()).await?;
    Ok(matches.then_some(row))
}

pub async fn authorize(tx: &mut TenantTx, send: &Send, hash: &HashKey) -> Result<bool, DbError> {
    Ok(current(tx, send, hash, true).await?.is_some())
}

pub async fn accept(
    tx: &mut TenantTx,
    send: &Send,
    hash: &HashKey,
    keys: &DigestKeys,
    version: i32,
    stages: &dyn StageEntryDispatch,
) -> Result<bool, DbError> {
    let Some(row) = current(tx, send, hash, false).await? else {
        return Ok(false);
    };
    let org = tx.organization_id();
    let now = Timestamp::now();
    let unit = row.business_unit_id;
    let email = row.email.ok_or(sqlx::Error::RowNotFound)?;
    let state = repo::privacy_notice::get(tx, unit, send.candidate)
        .await?
        .ok_or(sqlx::Error::RowNotFound)?;
    if state.status != Some(NoticeStatus::Pending) {
        return Ok(false);
    }
    sqlx::query(&tenant_sql(
        "UPDATE candidate_sourcing_profiles SET privacy_notice_given_at = to_timestamp($3::float8 / 1000000),
         privacy_notice_via = 'notice_email', privacy_notice_claimed_at=NULL, privacy_notice_version = $4, privacy_notice_address_kind = 'email',
         privacy_notice_address_hash = $5 WHERE /*tenant*/organization_id = $1 AND candidate_id = $2"))
        .bind(org.as_uuid()).bind(send.candidate.as_uuid()).bind(now.as_microsecond()).bind(version)
        .bind(send.hash.as_slice()).execute(tx.conn()).await?;
    repo::privacy_notice::put(
        tx,
        unit,
        send.candidate,
        &NoticeState {
            status: Some(NoticeStatus::Sent),
            outcome: Some(NoticeOutcome::Email),
            at: Some(now),
            address: Some((
                "email".into(),
                keys.proof_key_digest(org, ProofKind::Email, &email),
            )),
            due_at: state.due_at,
            ..Default::default()
        },
    )
    .await?;
    crate::privacy::notice::audit(
        tx,
        unit,
        send.candidate,
        &AuditContext {
            actor: Actor::System,
            trace_id: None,
        },
        AuditEvent::PrivacyNoticeSent { channel: "email" },
        now,
    )
    .await?;
    wake_stage(tx, send.candidate, stages).await?;
    Ok(true)
}

pub async fn revoke(tx: &mut TenantTx, keys: &LinkKeys, key: &str) -> Result<(), DbError> {
    if keys.current.id == key || !keys.previous.iter().any(|k| k.id == key) {
        return Err(DbError::Query(
            "revocation requires a retained previous key".into(),
        ));
    }
    if !key_lock(tx, key, true).await? {
        return Ok(());
    }
    let org = tx.organization_id().as_uuid();
    sqlx::query("INSERT INTO outreach_link_key_revocations (organization_id,key_id,revoked_at) VALUES ($1,$2,clock_timestamp())")
        .bind(org).bind(key).execute(tx.conn()).await?;
    let candidates = sqlx::query_scalar::<_, Uuid>(&tenant_sql(
        "SELECT candidate_id FROM candidate_sourcing_profiles
         WHERE /*tenant*/organization_id = $1 AND privacy_notice_backstop->>'link_key_id' = $2
         ORDER BY candidate_id",
    ))
    .bind(org)
    .bind(key)
    .fetch_all(tx.conn())
    .await?;
    let mut backstops = 0;
    for id in candidates {
        let candidate = CandidateId::from_uuid(id);
        let Some(row) = locked(tx, candidate, false).await? else {
            continue;
        };
        let changed = sqlx::query(&tenant_sql(
            "UPDATE candidate_sourcing_profiles SET privacy_notice_given_at = NULL, privacy_notice_via = NULL,
             privacy_notice_address_kind = NULL, privacy_notice_address_hash = NULL, privacy_notice_version = NULL,
             privacy_notice_redelivery=privacy_notice_redelivery OR privacy_notice_given_at IS NOT NULL,
             privacy_notice_backstop = privacy_notice_backstop - 'send_id', privacy_notice_claimed_at=NULL
             WHERE /*tenant*/organization_id = $1 AND candidate_id = $2 AND privacy_notice_backstop->>'link_key_id' = $3
             AND (privacy_notice_via = 'notice_email' OR privacy_notice_given_at IS NULL)"))
            .bind(org).bind(id).bind(key).execute(tx.conn()).await?;
        if changed.rows_affected() == 1 {
            backstops += 1;
            expedite(tx, candidate).await?;
        }
        if changed.rows_affected() == 1
            && row
                .privacy_notice
                .is_some_and(|p| p.status == NoticeStatus::Sent)
        {
            let unit = row.business_unit_id;
            let state = repo::privacy_notice::get(tx, unit, candidate)
                .await?
                .ok_or(sqlx::Error::RowNotFound)?;
            repo::privacy_notice::put(
                tx,
                unit,
                candidate,
                &NoticeState {
                    status: Some(NoticeStatus::Pending),
                    due_at: state.due_at,
                    ..Default::default()
                },
            )
            .await?;
        }
    }
    repo::audit_logs::append(
        tx,
        &crate::privacy::audit::NewAuditEntry {
            actor: Actor::System,
            subject: crate::privacy::audit::Subject::Organization(tx.organization_id()),
            business_unit_id: None,
            trace_id: None,
            occurred_at: Timestamp::now(),
            event: AuditEvent::OutreachLinkKeyRevoked {
                key_id: key.to_owned(),
                backstops,
            },
        },
    )
    .await?;
    Ok(())
}

/// Resolve only the tenant of an authenticated correlation, before entering the guarded transaction.
async fn tenant_for_send(
    pool: &sqlx::PgPool,
    id: Uuid,
) -> Result<Option<crate::ids::OrganizationId>, DbError> {
    let mut tx = crate::tenancy::SystemTx::begin_read_committed(pool).await?;
    let org = sqlx::query_scalar::<_, Uuid>(
        "SELECT organization_id FROM candidate_sourcing_profiles
        WHERE privacy_notice_backstop->>'send_id'=$1",
    )
    .bind(id.to_string())
    .fetch_optional(tx.conn())
    .await?;
    tx.commit().await?;
    Ok(org.map(crate::ids::OrganizationId::from_uuid))
}

pub async fn bounce(
    pool: &sqlx::PgPool,
    keys: &LinkKeys,
    hash: &HashKey,
    original: &str,
    recipient: &str,
) -> Result<(), DbError> {
    bounce_at(pool, keys, hash, original, recipient, Timestamp::now()).await
}

pub async fn bounce_at(
    pool: &sqlx::PgPool,
    keys: &LinkKeys,
    hash: &HashKey,
    original: &str,
    recipient: &str,
    now: Timestamp,
) -> Result<(), DbError> {
    let Some((id, key)) = crate::outreach::inbound_email::verify_notice_id(keys, original) else {
        return Ok(());
    };
    let Some(email) = crate::candidates::identity::normalize_email(recipient) else {
        return Ok(());
    };
    let Some(org) = tenant_for_send(pool, id).await? else {
        return Ok(());
    };
    let mut tx = TenantTx::begin_guarded(
        pool,
        &crate::tenancy::TenantScope::new(org),
        std::time::Duration::from_secs(5),
    )
    .await?;
    if !key_lock(&mut tx, key, false).await? {
        return Ok(());
    }
    let candidate = sqlx::query_scalar::<_, Uuid>(&tenant_sql(
        "SELECT candidate_id FROM candidate_sourcing_profiles
         WHERE /*tenant*/organization_id = $1 AND privacy_notice_backstop->>'send_id'=$2",
    ))
    .bind(org.as_uuid())
    .bind(id.to_string())
    .fetch_optional(tx.conn())
    .await?;
    let Some(candidate) = candidate else {
        return Ok(());
    };
    let send = Send {
        candidate: CandidateId::from_uuid(candidate),
        id,
        key: key.into(),
        hash: hash.address_digest(org, ChannelKind::Email, &email),
    };
    if reject_recipient(&mut tx, &send).await? {
        // A signed bounce reopens the original fallback window. A waiting stage can
        // advance it independently, even when the original attempt was already early.
        reschedule(&mut tx, send.candidate, now).await?;
    }
    tx.commit().await
}

/// Applies the events of one delivery, after its source verified the signature.
pub async fn receive(
    pool: &sqlx::PgPool,
    keys: &LinkKeys,
    hash: &HashKey,
    events: Vec<InboundEmailEvent>,
    now: Timestamp,
) -> Result<(), DbError> {
    for event in events {
        if let InboundEmailEvent::Bounce {
            original_message_id,
            recipient,
            permanent: true,
        } = event
        {
            bounce_at(pool, keys, hash, &original_message_id, &recipient, now).await?;
        }
    }
    Ok(())
}

async fn reject_recipient(tx: &mut TenantTx, send: &Send) -> Result<bool, DbError> {
    let Some(row) = locked(tx, send.candidate, false).await? else {
        return Ok(false);
    };
    let changed=sqlx::query(&tenant_sql(
        "UPDATE candidate_sourcing_profiles
         SET privacy_notice_redelivery=privacy_notice_redelivery OR privacy_notice_given_at IS NOT NULL,
             privacy_notice_claimed_at=NULL, privacy_notice_backstop=jsonb_set(privacy_notice_backstop,'{undelivered_at}', to_jsonb(clock_timestamp())),
             privacy_notice_given_at=NULL, privacy_notice_via=NULL, privacy_notice_version=NULL,
             privacy_notice_address_kind=NULL, privacy_notice_address_hash=NULL
         WHERE /*tenant*/organization_id = $1 AND candidate_id=$2
           AND privacy_notice_backstop->>'send_id'=$3 AND privacy_notice_backstop->>'link_key_id'=$4
           AND privacy_notice_backstop->>'email_hash'=$5 AND privacy_notice_backstop->>'undelivered_at' IS NULL
           AND (privacy_notice_given_at IS NULL OR privacy_notice_via='notice_email')"))
        .bind(tx.organization_id().as_uuid()).bind(send.candidate.as_uuid()).bind(send.id.to_string())
        .bind(&send.key).bind(hex::encode(send.hash)).execute(tx.conn()).await?;
    if changed.rows_affected() == 0 {
        return Ok(false);
    }
    let unit = row.business_unit_id;
    crate::identity::notice::cancel_open(tx, unit, send.candidate).await?;
    let state = repo::privacy_notice::get(tx, unit, send.candidate)
        .await?
        .ok_or(sqlx::Error::RowNotFound)?;
    repo::privacy_notice::put(
        tx,
        unit,
        send.candidate,
        &NoticeState {
            status: Some(NoticeStatus::Pending),
            due_at: state.due_at,
            ..Default::default()
        },
    )
    .await?;
    Ok(true)
}

pub const QUEUE: &str = "outreach.privacy_notice";
#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct Input {
    pub organization_id: Uuid,
    pub candidate_id: Uuid,
}

/// The caller holds the candidate lock. A stage email can advance a future task,
/// but an ordinary contact edit must preserve its original time.
pub async fn schedule(
    tx: &mut TenantTx,
    candidate: CandidateId,
    at: Timestamp,
) -> Result<(), DbError> {
    let input = Input {
        organization_id: tx.organization_id().as_uuid(),
        candidate_id: candidate.as_uuid(),
    };
    sqlx::query(&tenant_sql(
        "UPDATE candidate_sourcing_profiles SET privacy_notice_scheduled_at=to_timestamp($3::float8/1000000)
         WHERE /*tenant*/organization_id = $1 AND candidate_id=$2 AND privacy_notice_given_at IS NULL"))
        .bind(input.organization_id).bind(input.candidate_id).bind(at.as_microsecond()).execute(tx.conn()).await?;
    let live: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM underway.task WHERE task_queue_name=$1
         AND input->'step_input'->>'organization_id'=$2 AND input->'step_input'->>'candidate_id'=$3
         AND state='pending' AND created_at+delay <= greatest(clock_timestamp(),to_timestamp($4::float8/1000000)))",
    )
    .bind(QUEUE)
    .bind(input.organization_id.to_string())
    .bind(input.candidate_id.to_string())
    .bind(at.as_microsecond())
    .fetch_one(tx.conn())
    .await?;
    if !live {
        let delay = at
            .duration_since(Timestamp::now())
            .max(jiff::SignedDuration::ZERO)
            .unsigned_abs();
        crate::talent::queue::enqueue(tx.conn(), QUEUE, &input, delay).await?;
    }
    Ok(())
}

pub async fn expedite(tx: &mut TenantTx, candidate: CandidateId) -> Result<(), DbError> {
    expedite_at(tx, candidate, Timestamp::now()).await
}

pub(crate) async fn expedite_at(
    tx: &mut TenantTx,
    candidate: CandidateId,
    now: Timestamp,
) -> Result<(), DbError> {
    let at = sqlx::query_scalar::<_,i64>(&tenant_sql(
        "SELECT (extract(epoch FROM least(privacy_notice_scheduled_at, to_timestamp($3::float8/1000000)))*1000000)::bigint
         FROM candidate_sourcing_profiles WHERE /*tenant*/organization_id = $1
         AND candidate_id=$2 AND privacy_notice_due_at IS NOT NULL AND privacy_notice_given_at IS NULL"))
        .bind(tx.organization_id().as_uuid()).bind(candidate.as_uuid()).bind(now.as_microsecond()).fetch_optional(tx.conn()).await?;
    if let Some(at) = at {
        schedule(tx, candidate, crate::repo::from_micros(at)).await?;
    }
    Ok(())
}

pub(super) async fn reschedule(
    tx: &mut TenantTx,
    candidate: CandidateId,
    now: Timestamp,
) -> Result<(), DbError> {
    let due = sqlx::query_scalar::<_, i64>(&tenant_sql(
        "SELECT (extract(epoch FROM privacy_notice_due_at)*1000000)::bigint
         FROM candidate_sourcing_profiles WHERE /*tenant*/organization_id = $1 AND candidate_id=$2",
    ))
    .bind(tx.organization_id().as_uuid())
    .bind(candidate.as_uuid())
    .fetch_one(tx.conn())
    .await?;
    let at = crate::repo::from_micros(due)
        .checked_sub(jiff::SignedDuration::from_hours(168))
        .map_err(|_| DbError::Query("notice deadline out of range".into()))?;
    schedule(tx, candidate, at.max(now)).await
}

/// Enqueues the pending candidate emails of `candidate` again, as the stage-entry recovery
/// does: the configured dispatcher keeps the task's retry policy and timeout, and the
/// protected layout gets its permit.
pub(crate) async fn wake_stage(
    tx: &mut TenantTx,
    candidate: CandidateId,
    stages: &dyn StageEntryDispatch,
) -> Result<(), DbError> {
    let org = tx.organization_id().as_uuid();
    let transitions = sqlx::query_scalar::<_, Uuid>(&tenant_sql(
        "SELECT DISTINCT r.transition_id FROM stage_automation_runs r
         JOIN applications a ON a.organization_id=r.organization_id AND a.business_unit_id=r.business_unit_id AND a.id=r.application_id
         WHERE /*tenant*/r.organization_id = $1 AND a.candidate_id=$2
         AND r.status='pending' AND automation_json->>'type'='send_candidate_email'",
    ))
    .bind(org)
    .bind(candidate.as_uuid())
    .fetch_all(tx.conn())
    .await?;
    for transition_id in transitions {
        let input = StageEntryInput {
            organization_id: org,
            transition_id,
        };
        // A live task reads the notice itself.
        if !stages.recovery_eligible(tx.conn(), &input).await? {
            continue;
        }
        stages
            .authorize(tx.conn(), &input, StageEntryPurpose::Recovery)
            .await?;
        stages.enqueue(tx.conn(), &input).await?;
    }
    Ok(())
}

#[derive(Clone)]
pub struct Backstop {
    pub pool: sqlx::PgPool,
    pub clock: Arc<dyn crate::ai::Clock>,
    pub email: Option<crate::privacy::notice::Dispatcher>,
    pub links: Option<LinkKeys>,
    pub hash: Option<HashKey>,
    pub domain: Option<String>,
    pub phone: Option<crate::identity::notice::NoticeLane>,
    /// Wakes the stage emails that wait for the notice.
    pub stages: Arc<dyn StageEntryDispatch>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DeliveryBoundary {
    Claimed,
    ProviderResult,
}

impl Backstop {
    /// The claim, final authorization, and result are separate guarded transactions.
    pub async fn deliver(&self, input: Input) -> Result<(), DbError> {
        self.deliver_inner(input, async |_| {}).await
    }

    #[cfg(feature = "test-support")]
    pub async fn deliver_with_hook(
        &self,
        input: Input,
        hook: impl AsyncFn(DeliveryBoundary),
    ) -> Result<(), DbError> {
        self.deliver_inner(input, hook).await
    }

    async fn deliver_inner(
        &self,
        input: Input,
        hook: impl AsyncFn(DeliveryBoundary),
    ) -> Result<(), DbError> {
        let org = crate::ids::OrganizationId::from_uuid(input.organization_id);
        let candidate = CandidateId::from_uuid(input.candidate_id);
        let scope = crate::tenancy::TenantScope::new(org);
        let begin =
            || TenantTx::begin_guarded(&self.pool, &scope, std::time::Duration::from_secs(5));
        let mut tx = begin().await?;
        let (Some(links), Some(hash), Some(email), Some(domain)) =
            (&self.links, &self.hash, &self.email, &self.domain)
        else {
            return self.fallback(tx, candidate).await;
        };
        if !key_lock(&mut tx, &links.current.id, false).await? {
            return Ok(());
        }
        let Some(row) = locked(&mut tx, candidate, false).await? else {
            return Ok(());
        };
        let Some(profile) = super::profile(&mut tx, row.business_unit_id, candidate).await? else {
            return Ok(());
        };
        if profile.due_at.is_none()
            || profile.given_at.is_some()
            || row
                .privacy_notice
                .is_none_or(|p| p.status != NoticeStatus::Pending)
        {
            return Ok(());
        }
        if row
            .privacy_notice
            .is_some_and(|p| p.outcome == Some(NoticeOutcome::Phone))
        {
            return self.resume_phone(tx, candidate).await;
        }
        if profile.scheduled_at.is_some_and(|at| at > self.clock.now()) {
            return Ok(());
        }
        let Some(send) =
            claim_at(&mut tx, candidate, &links.current, hash, self.clock.now()).await?
        else {
            let busy:bool=sqlx::query_scalar(&tenant_sql(
                "SELECT coalesce(privacy_notice_backstop->>'send_id' IS NOT NULL AND privacy_notice_backstop->>'undelivered_at' IS NULL,false)
                 FROM candidate_sourcing_profiles WHERE /*tenant*/organization_id = $1 AND candidate_id=$2"))
                .bind(org.as_uuid()).bind(candidate.as_uuid()).fetch_one(tx.conn()).await?;
            if busy {
                return Ok(());
            }
            return self.fallback(tx, candidate).await;
        };
        let message_id = crate::outreach::inbound_email::notice_id(&links.current, send.id, domain);
        let (message, version) = email
            .backstop_email(&mut tx, row, send.id, message_id)
            .await?;
        tx.commit().await?;
        hook(DeliveryBoundary::Claimed).await;
        let mut tx = begin().await?;
        let Some(row) = current(&mut tx, &send, hash, false).await? else {
            expedite_at(&mut tx, candidate, self.clock.now()).await?;
            return tx.commit().await;
        };
        let Some(profile) = super::profile(&mut tx, row.business_unit_id, candidate).await? else {
            return Ok(());
        };
        if !profile.redelivery && profile.due_at.is_some_and(|due| self.clock.now() >= due) {
            return self
                .finish_unavailable(tx, row, NoticeOutcome::ChannelUnavailable)
                .await;
        }
        tx.commit().await?;
        let result = email.sender.send(message).await;
        hook(DeliveryBoundary::ProviderResult).await;
        let mut tx = begin().await?;
        if result.is_ok() {
            accept(
                &mut tx,
                &send,
                hash,
                &email.keys,
                version,
                self.stages.as_ref(),
            )
            .await?;
            return tx.commit().await;
        }
        if !key_lock(&mut tx, &send.key, false).await? {
            return Ok(());
        }
        if matches!(
            result,
            Err(crate::email::EmailError::Rejected {
                permanent: true,
                cause: crate::email::RejectionCause::Recipient
            })
        ) {
            if reject_recipient(&mut tx, &send).await? {
                expedite_at(&mut tx, candidate, self.clock.now()).await?;
                return self.fallback(tx, candidate).await;
            }
            return Ok(());
        }
        let Some(row) = current(&mut tx, &send, hash, false).await? else {
            return Ok(());
        };
        let unit = row.business_unit_id;
        let state = repo::privacy_notice::get(&mut tx, unit, candidate)
            .await?
            .ok_or(sqlx::Error::RowNotFound)?;
        let now = self.clock.now();
        if matches!(result, Err(crate::email::EmailError::Unavailable)) {
            ambiguous(&mut tx, unit, candidate, now, self.stages.as_ref()).await?;
            return tx.commit().await;
        }
        let retries:i32=sqlx::query_scalar(&tenant_sql(
            "UPDATE candidate_sourcing_profiles SET privacy_notice_backstop=privacy_notice_backstop-'send_id',privacy_notice_claimed_at=NULL,
             privacy_notice_failures=privacy_notice_failures+1
             WHERE /*tenant*/organization_id = $1 AND candidate_id=$2 RETURNING privacy_notice_failures"))
            .bind(org.as_uuid()).bind(candidate.as_uuid()).fetch_one(tx.conn()).await?;
        let retry_at = now
            .checked_add(jiff::SignedDuration::from_secs(30 << retries.min(5)))
            .unwrap_or(Timestamp::MAX);
        if retries > 5 || (!profile.redelivery && state.due_at.is_none_or(|due| retry_at >= due)) {
            // No email retry is left. An address that refuses for good leaves the phone
            // (spec 6.7 step 7); `fallback` still sends nothing once the due date has passed.
            if matches!(
                result,
                Err(crate::email::EmailError::Rejected {
                    permanent: true,
                    ..
                })
            ) {
                expedite_at(&mut tx, candidate, now).await?;
                return self.fallback(tx, candidate).await;
            }
            return self
                .finish_unavailable(tx, row, NoticeOutcome::ChannelUnavailable)
                .await;
        }
        schedule(&mut tx, candidate, retry_at).await?;
        tx.commit().await
    }

    async fn fallback(&self, mut tx: TenantTx, candidate: CandidateId) -> Result<(), DbError> {
        let Some(row) = locked(&mut tx, candidate, false).await? else {
            return Ok(());
        };
        let unit = row.business_unit_id;
        let Some(profile) = super::profile(&mut tx, unit, candidate).await? else {
            return Ok(());
        };
        if profile.due_at.is_none()
            || profile.given_at.is_some()
            || row
                .privacy_notice
                .is_none_or(|p| p.status != NoticeStatus::Pending)
        {
            return Ok(());
        }
        if row
            .privacy_notice
            .is_some_and(|p| p.outcome == Some(NoticeOutcome::Phone))
        {
            return self.resume_phone(tx, candidate).await;
        }
        if profile.scheduled_at.is_some_and(|at| at > self.clock.now()) {
            return Ok(());
        }
        let active: bool = sqlx::query_scalar(&tenant_sql(
            "SELECT privacy_notice_claimed_at IS NOT NULL FROM candidate_sourcing_profiles
             WHERE /*tenant*/organization_id = $1 AND candidate_id=$2",
        ))
        .bind(tx.organization_id().as_uuid())
        .bind(candidate.as_uuid())
        .fetch_one(tx.conn())
        .await?;
        if active {
            return Ok(());
        }
        if !profile.redelivery && profile.due_at.is_some_and(|due| self.clock.now() >= due) {
            return self
                .finish_unavailable(tx, row, NoticeOutcome::ChannelUnavailable)
                .await;
        }
        if row.phone.is_none() {
            let outcome = if row.email.is_none() {
                NoticeOutcome::NoAddress
            } else {
                NoticeOutcome::ChannelUnavailable
            };
            return self.finish_unavailable(tx, row, outcome).await;
        }
        if !self.phone.as_ref().is_some_and(|lane| {
            lane.outreach_hash.is_some() && lane.channel.is_configured(tx.organization_id())
        }) {
            return self
                .finish_unavailable(tx, row, NoticeOutcome::ChannelUnavailable)
                .await;
        };
        let now = self.clock.now();
        repo::privacy_notice::put(
            &mut tx,
            unit,
            candidate,
            &NoticeState {
                status: Some(NoticeStatus::Pending),
                outcome: Some(NoticeOutcome::Phone),
                due_at: profile.due_at,
                ..Default::default()
            },
        )
        .await?;
        crate::identity::notice::ensure_row(&mut tx, unit, candidate, now).await?;
        self.resume_phone(tx, candidate).await
    }

    async fn resume_phone(&self, tx: TenantTx, candidate: CandidateId) -> Result<(), DbError> {
        let org = tx.organization_id();
        tx.commit().await?;
        if let Some(lane) = &self.phone {
            crate::identity::notice::process_candidate(&self.pool, lane, org, candidate).await?;
        }
        Ok(())
    }

    async fn finish_unavailable(
        &self,
        mut tx: TenantTx,
        row: Candidate,
        outcome: NoticeOutcome,
    ) -> Result<(), DbError> {
        let unit = row.business_unit_id;
        let candidate = row.id;
        let state = repo::privacy_notice::get(&mut tx, unit, candidate)
            .await?
            .ok_or(sqlx::Error::RowNotFound)?;
        sqlx::query(&tenant_sql(
            "UPDATE candidate_sourcing_profiles SET privacy_notice_claimed_at=NULL,
             privacy_notice_backstop=privacy_notice_backstop-'send_id'
             WHERE /*tenant*/organization_id = $1 AND candidate_id=$2 AND privacy_notice_claimed_at IS NOT NULL"))
            .bind(tx.organization_id().as_uuid()).bind(candidate.as_uuid()).execute(tx.conn()).await?;
        repo::privacy_notice::put(
            &mut tx,
            unit,
            candidate,
            &NoticeState {
                status: Some(NoticeStatus::Undelivered),
                outcome: Some(outcome),
                due_at: state.due_at,
                ..Default::default()
            },
        )
        .await?;
        let outcome = if outcome == NoticeOutcome::NoAddress {
            crate::privacy::audit::Undelivered::NoAddress
        } else {
            crate::privacy::audit::Undelivered::ChannelUnavailable
        };
        crate::privacy::notice::audit(
            &mut tx,
            unit,
            candidate,
            &AuditContext {
                actor: Actor::System,
                trace_id: None,
            },
            AuditEvent::PrivacyNoticeUndelivered { outcome },
            self.clock.now(),
        )
        .await?;
        wake_stage(&mut tx, candidate, self.stages.as_ref()).await?;
        tx.commit().await
    }
}

impl Backstop {
    pub async fn sweep(&self) -> Result<(), DbError> {
        let mut system = crate::tenancy::SystemTx::begin_read_committed(&self.pool).await?;
        let now = self.clock.now();
        let orgs=sqlx::query_scalar::<_,Uuid>("SELECT DISTINCT organization_id FROM candidate_sourcing_profiles
            WHERE privacy_notice_given_at IS NULL AND (coalesce(privacy_notice_scheduled_at,privacy_notice_due_at-interval '7 days') <= to_timestamp($1::float8/1000000)
                OR privacy_notice_claimed_at <= to_timestamp($1::float8/1000000)-interval '1 hour')")
            .bind(now.as_microsecond()).fetch_all(system.conn()).await?;
        system.commit().await?;
        for org in orgs {
            let scope =
                crate::tenancy::TenantScope::new(crate::ids::OrganizationId::from_uuid(org));
            let mut tx =
                TenantTx::begin_guarded(&self.pool, &scope, std::time::Duration::from_secs(5))
                    .await?;
            let candidates=sqlx::query_scalar::<_,Uuid>(&tenant_sql(
                "SELECT p.candidate_id FROM candidate_sourcing_profiles p
                 JOIN candidates c ON c.organization_id=p.organization_id AND c.id=p.candidate_id
                 WHERE /*tenant*/p.organization_id = $1 AND p.privacy_notice_given_at IS NULL
                 AND (coalesce(p.privacy_notice_scheduled_at,p.privacy_notice_due_at-interval '7 days') <= to_timestamp($2::float8/1000000)
                      OR p.privacy_notice_claimed_at <= to_timestamp($2::float8/1000000)-interval '1 hour')
                 AND c.privacy_notice_status='pending' AND c.privacy_notice_outcome IS DISTINCT FROM 'phone'
                 AND (p.privacy_notice_backstop->>'send_id' IS NULL OR p.privacy_notice_backstop->>'undelivered_at' IS NOT NULL OR p.privacy_notice_claimed_at<=to_timestamp($2::float8/1000000)-interval '1 hour')
                 ORDER BY p.candidate_id FOR UPDATE OF c SKIP LOCKED"))
                .bind(org).bind(now.as_microsecond()).fetch_all(tx.conn()).await?;
            for candidate in candidates {
                let stale=sqlx::query_scalar::<_,Uuid>(&tenant_sql(
                    "UPDATE candidate_sourcing_profiles SET privacy_notice_claimed_at=NULL
                     WHERE /*tenant*/organization_id = $1 AND candidate_id=$2 AND privacy_notice_claimed_at<=to_timestamp($3::float8/1000000)-interval '1 hour'
                     RETURNING business_unit_id"))
                    .bind(org).bind(candidate).bind(now.as_microsecond()).fetch_optional(tx.conn()).await?;
                let candidate = CandidateId::from_uuid(candidate);
                if let Some(unit) = stale {
                    ambiguous(
                        &mut tx,
                        BusinessUnitId::from_uuid(unit),
                        candidate,
                        self.clock.now(),
                        self.stages.as_ref(),
                    )
                    .await?;
                } else {
                    schedule(&mut tx, candidate, self.clock.now()).await?;
                }
            }
            tx.commit().await?;
        }
        Ok(())
    }
}

/// Called within the contact write while the candidate is locked. Only the covered
/// address can reopen a delivery. A never-started task retains its original schedule.
pub(crate) async fn contact_changed(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    before: &crate::candidates::ValidCandidate,
    after: &crate::candidates::ValidCandidate,
    context: &AuditContext,
    now: Timestamp,
) -> Result<bool, DbError> {
    let Some(profile) = super::profile(tx, unit, candidate).await? else {
        return Ok(false);
    };
    let Some(due) = profile.due_at else {
        return Ok(false);
    };
    let state = repo::privacy_notice::get(tx, unit, candidate)
        .await?
        .ok_or(sqlx::Error::RowNotFound)?;
    let email_changed = before.email != after.email;
    let phone_changed = before.phone != after.phone;
    let reopened = match profile.via.as_deref() {
        Some("notice_email") if email_changed => Some(crate::privacy::audit::ContactKey::Email),
        Some("notice_phone") if phone_changed => Some(crate::privacy::audit::ContactKey::Phone),
        Some(_) => return Ok(true),
        None => None,
    };
    if matches!(
        state.status,
        Some(NoticeStatus::Ambiguous | NoticeStatus::Recorded)
    ) {
        return Ok(true);
    }
    if state.status == Some(NoticeStatus::Undelivered)
        && (now >= due
            || !(email_changed && after.email.is_some() || phone_changed && after.phone.is_some()))
    {
        return Ok(true);
    }
    let started: bool = sqlx::query_scalar(&tenant_sql(
        "SELECT privacy_notice_backstop IS NOT NULL OR privacy_notice_failures>0
         FROM candidate_sourcing_profiles WHERE /*tenant*/organization_id = $1 AND candidate_id=$2",
    ))
    .bind(tx.organization_id().as_uuid())
    .bind(candidate.as_uuid())
    .fetch_one(tx.conn())
    .await?;
    if reopened.is_none()
        && !started
        && state.status == Some(NoticeStatus::Pending)
        && state.outcome.is_none()
    {
        return Ok(true);
    }
    if !email_changed
        && reopened.is_none()
        && state.status == Some(NoticeStatus::Pending)
        && state.outcome != Some(NoticeOutcome::Phone)
    {
        return Ok(true);
    }
    crate::identity::notice::cancel_open(tx, unit, candidate).await?;
    sqlx::query(&tenant_sql(
        "UPDATE candidate_sourcing_profiles SET privacy_notice_given_at=NULL,privacy_notice_via=NULL,
            privacy_notice_version=NULL,privacy_notice_address_kind=NULL,privacy_notice_address_hash=NULL,
            privacy_notice_redelivery=privacy_notice_redelivery OR privacy_notice_given_at IS NOT NULL,
            privacy_notice_backstop=CASE WHEN $3 THEN NULL ELSE privacy_notice_backstop END,privacy_notice_claimed_at=NULL,privacy_notice_failures=0
         WHERE /*tenant*/organization_id = $1 AND candidate_id=$2"))
        .bind(tx.organization_id().as_uuid()).bind(candidate.as_uuid()).bind(email_changed).execute(tx.conn()).await?;
    repo::privacy_notice::put(
        tx,
        unit,
        candidate,
        &NoticeState {
            status: Some(NoticeStatus::Pending),
            due_at: Some(due),
            reopened_at: reopened.map(|_| now),
            ..Default::default()
        },
    )
    .await?;
    if let Some(address) = reopened {
        crate::privacy::notice::audit(
            tx,
            unit,
            candidate,
            context,
            AuditEvent::PrivacyNoticeReopened { address },
            now,
        )
        .await?;
    }
    if reopened.is_some() {
        reschedule(tx, candidate, now).await?;
    } else {
        schedule(tx, candidate, now).await?;
    }
    Ok(true)
}

/// A staff record and a phone receipt use the same notice version as the current
/// pack. The consent record and the sourcing marker commit together.
pub(crate) async fn record_other(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    at: Timestamp,
    phone: Option<&HashKey>,
    stages: &dyn StageEntryDispatch,
) -> Result<(), DbError> {
    if !super::profile(tx, unit, candidate)
        .await?
        .is_some_and(|p| p.due_at.is_some() && p.given_at.is_none())
    {
        return Ok(());
    }
    let row = repo::candidates::get(tx, unit, candidate)
        .await?
        .ok_or(sqlx::Error::RowNotFound)?;
    let controller = repo::business_units::get(tx, unit)
        .await?
        .ok_or(sqlx::Error::RowNotFound)?;
    let country = crate::country_packs::CountryCode::parse(&controller.country_code)
        .ok_or(sqlx::Error::RowNotFound)?;
    let pack = crate::candidates::effective_profile(country, row.country);
    let version = i32::try_from(
        pack.notices
            .get(crate::country_packs::NoticeKind::Privacy, row.locale)
            .version(),
    )
    .map_err(|_| DbError::Query("invalid notice version".into()))?;
    let digest = phone.map(|hash| {
        hash.address_digest(
            tx.organization_id(),
            ChannelKind::Sms,
            row.phone.as_deref().unwrap_or_default(),
        )
    });
    sqlx::query(&tenant_sql(
        "UPDATE candidate_sourcing_profiles SET privacy_notice_given_at=to_timestamp($3::float8/1000000),
         privacy_notice_via=$4,privacy_notice_version=$5,privacy_notice_address_kind=$6,privacy_notice_address_hash=$7
         WHERE /*tenant*/organization_id = $1 AND candidate_id=$2 AND privacy_notice_due_at IS NOT NULL AND privacy_notice_given_at IS NULL"))
        .bind(tx.organization_id().as_uuid()).bind(candidate.as_uuid()).bind(at.as_microsecond())
        .bind(if phone.is_some(){"notice_phone"}else{"recorded"}).bind(version)
        .bind(phone.map(|_|"phone")).bind(digest.as_ref().map(|d|d.as_slice()))
        .execute(tx.conn()).await?;
    wake_stage(tx, candidate, stages).await
}

pub async fn revoke_all(pool: &sqlx::PgPool, keys: &LinkKeys, key: &str) -> Result<(), DbError> {
    if key == keys.current.id || !keys.previous.iter().any(|k| k.id == key) {
        return Err(DbError::Query(
            "revocation requires a retained previous key".into(),
        ));
    }
    let mut system = crate::tenancy::SystemTx::begin_read_committed(pool).await?;
    let orgs = sqlx::query_scalar::<_, Uuid>("SELECT id FROM organizations ORDER BY id")
        .fetch_all(system.conn())
        .await?;
    system.commit().await?;
    for org in orgs {
        let scope = crate::tenancy::TenantScope::new(crate::ids::OrganizationId::from_uuid(org));
        let mut tx =
            TenantTx::begin_guarded(pool, &scope, std::time::Duration::from_secs(5)).await?;
        revoke(&mut tx, keys, key).await?;
        tx.commit().await?;
    }
    Ok(())
}

async fn ambiguous(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    now: Timestamp,
    stages: &dyn StageEntryDispatch,
) -> Result<(), DbError> {
    let state = repo::privacy_notice::get(tx, unit, candidate)
        .await?
        .ok_or(sqlx::Error::RowNotFound)?;
    repo::privacy_notice::put(
        tx,
        unit,
        candidate,
        &NoticeState {
            status: Some(NoticeStatus::Ambiguous),
            outcome: Some(NoticeOutcome::Email),
            due_at: state.due_at,
            ..Default::default()
        },
    )
    .await?;
    crate::privacy::notice::audit(
        tx,
        unit,
        candidate,
        &AuditContext {
            actor: Actor::System,
            trace_id: None,
        },
        AuditEvent::PrivacyNoticeAmbiguous { channel: "email" },
        now,
    )
    .await?;
    wake_stage(tx, candidate, stages).await
}
