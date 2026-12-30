//! Notice delivery and emergency key revocation (ADR 0017 B7).
use crate::{
    candidates::identity::{DigestKeys, ProofKind},
    db::DbError,
    ids::{BusinessUnitId, CandidateId},
    messaging::{ChannelKind, hash_key::HashKey},
    outreach::keys::{LinkKey, LinkKeys},
    privacy::{
        audit::{Actor, AuditEvent},
        notice::{AuditContext, NoticeOutcome, NoticeState, NoticeStatus},
    },
    repo::{self, candidates::Candidate, tenant_sql},
    tenancy::TenantTx,
};
use jiff::Timestamp;
use serde_json::json;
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
    if !key_lock(tx, &key.id, false).await? {
        return Ok(None);
    }
    let Some(row) = locked(tx, candidate, false).await? else {
        return Ok(None);
    };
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
        "UPDATE candidate_sourcing_profiles SET privacy_notice_backstop = $3
         WHERE /*tenant*/organization_id = $1 AND candidate_id = $2
           AND privacy_notice_due_at IS NOT NULL AND privacy_notice_given_at IS NULL
           AND privacy_notice_backstop->>'send_id' IS NULL
           AND NOT (privacy_notice_backstop->>'undelivered_at' IS NOT NULL AND privacy_notice_backstop->>'email_hash' = $4)"))
        .bind(org.as_uuid()).bind(candidate.as_uuid())
        .bind(json!({"send_id":send.id,"email_hash":digest,"link_key_id":send.key,"undelivered_at":null}))
        .bind(digest).execute(tx.conn()).await?;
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
         privacy_notice_via = 'notice_email', privacy_notice_version = $4, privacy_notice_address_kind = 'email',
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
    for id in candidates {
        let candidate = CandidateId::from_uuid(id);
        let Some(row) = locked(tx, candidate, false).await? else {
            continue;
        };
        let changed = sqlx::query(&tenant_sql(
            "UPDATE candidate_sourcing_profiles SET privacy_notice_given_at = NULL, privacy_notice_via = NULL,
             privacy_notice_address_kind = NULL, privacy_notice_address_hash = NULL, privacy_notice_version = NULL,
             privacy_notice_backstop = privacy_notice_backstop - 'send_id'
             WHERE /*tenant*/organization_id = $1 AND candidate_id = $2 AND privacy_notice_backstop->>'link_key_id' = $3
             AND (privacy_notice_via = 'notice_email' OR privacy_notice_given_at IS NULL)"))
            .bind(org).bind(id).bind(key).execute(tx.conn()).await?;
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
    Ok(())
}
