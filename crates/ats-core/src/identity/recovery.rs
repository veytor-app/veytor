//! Sending a recovery code to one checked candidate (ADR 0010 section 5, **Recovery lane**).
//!
//! The identity check is part of the send: the statement is recorded and the phone enrolled in the
//! same transaction that stores the challenge, under the candidate's lock. A send spends the
//! recovery lane only, never the public one, and it revokes nothing: an earlier code ends when the
//! replacement is recorded `sent` or `ambiguous` (`delivery::record_outcome`) or redeemed
//! (`verify::finalize`).

use jiff::civil::Date;
use jiff::{SignedDuration, Timestamp};
use sqlx::Row;
use uuid::Uuid;

use super::challenge::CHALLENGE_LIFETIME;
use super::delivery::{Allowances, DEFAULT_DAILY_CEILING};
use super::enroll::{self, EnrollError};
use crate::candidates::identity::{DigestKeys, ProofKind};
use crate::country_packs::NoticeLocale;
use crate::db::DbError;
use crate::ids::{BusinessUnitId, UserId};
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, ReceivedVia, Subject, TraceId};
use crate::repo::candidates::Candidate;
use crate::repo::{self, micros, tenant_sql};
use crate::tenancy::TenantTx;

/// Recovery messages one user may send in an hour.
pub const SENDS_PER_USER_PER_HOUR: i64 = 20;
/// Recovery messages one number may get in a UTC day.
pub const SENDS_PER_NUMBER_PER_DAY: i64 = 3;

/// Why no recovery code was stored. Nothing was written when one of these is returned.
#[derive(Debug, thiserror::Error)]
pub enum RecoveryError {
    /// The candidate holds no phone.
    #[error("the candidate holds no phone")]
    NoPhone,
    /// The revision the user saw is no longer the candidate's.
    #[error("the phone changed")]
    PhoneChanged,
    /// Today's recovery allowance, or the number's recovery messages of the day, are spent.
    #[error("recovery unavailable")]
    Unavailable,
    /// The user sent {SENDS_PER_USER_PER_HOUR} recovery codes in the last hour.
    #[error("rate limited")]
    RateLimited,
    #[error(transparent)]
    Database(#[from] DbError),
}

impl From<EnrollError> for RecoveryError {
    fn from(error: EnrollError) -> Self {
        match error {
            EnrollError::NoPhone => Self::NoPhone,
            EnrollError::PhoneChanged => Self::PhoneChanged,
            EnrollError::Database(error) => Self::Database(error),
        }
    }
}

/// Everything one send needs besides the transaction and the locked candidate.
pub struct RecoverySend<'a> {
    pub keys: &'a DigestKeys,
    pub unit: BusinessUnitId,
    pub user: UserId,
    pub seen_revision: i32,
    pub received_via: ReceivedVia,
    /// The date staff entered for the identity check.
    pub received_on: Date,
    pub locale: NoticeLocale,
    pub trace_id: Option<TraceId>,
    pub now: Timestamp,
}

/// Records the identity statement, enrolls the phone and stores a `recovery` challenge for it.
/// `candidate` was read `FOR UPDATE` in `tx`. Returns the challenge to deliver after the commit.
pub async fn send_recovery(
    tx: &mut TenantTx,
    candidate: &Candidate,
    send: &RecoverySend<'_>,
) -> Result<Uuid, RecoveryError> {
    let Some(phone) = candidate.phone.as_deref() else {
        return Err(RecoveryError::NoPhone);
    };
    if candidate.phone_revision != send.seen_revision {
        return Err(RecoveryError::PhoneChanged);
    }
    let actor = Actor::User(send.user);
    let hour_ago = send
        .now
        .checked_sub(SignedDuration::from_hours(1))
        .unwrap_or(Timestamp::MIN);
    let recent: i64 = sqlx::query_scalar(&tenant_sql(
        "SELECT count(*) FROM audit_logs
         WHERE /*tenant*/organization_id = $1 AND action = 'portal.recovery_code_sent'
           AND actor = $2::jsonb AND occurred_at > to_timestamp($3::float8 / 1000000)",
    ))
    .bind(tx.organization_id().as_uuid())
    .bind(actor.to_json().to_string())
    .bind(micros(hour_ago))
    .fetch_one(tx.conn())
    .await
    .map_err(DbError::from)?;
    if recent >= SENDS_PER_USER_PER_HOUR {
        return Err(RecoveryError::RateLimited);
    }
    let organization = tx.organization_id();
    let digest = send
        .keys
        .proof_key_digest(organization, ProofKind::Phone, phone);
    if !has_room(tx, &digest, send.now).await? {
        return Err(RecoveryError::Unavailable);
    }
    // The statement is the identity check: it enrolls the phone before the challenge draws its
    // place in the order of issuance, so the session of this code can grant.
    enroll::enroll_phone(
        tx,
        send.keys,
        send.unit,
        candidate,
        send.seen_revision,
        send.received_via,
        Some(send.received_on),
        actor,
        send.trace_id.clone(),
        send.now,
    )
    .await?;
    let id = Uuid::new_v4();
    let mut nonce = [0u8; 16];
    argon2::password_hash::rand_core::RngCore::fill_bytes(
        &mut argon2::password_hash::rand_core::OsRng,
        &mut nonce,
    );
    let handle = send.keys.recovery_handle(organization, id, &nonce);
    let expires = send
        .now
        .checked_add(CHALLENGE_LIFETIME)
        .unwrap_or(Timestamp::MAX);
    sqlx::query(
        "INSERT INTO identity_challenges
            (id, organization_id, purpose, business_unit_id, candidate_id, phone_digest, token_sha256,
             code_nonce, locale, created_at, expires_at)
         VALUES ($2, $1, 'recovery', $10, $3, $4, $5, $6, $7,
                 to_timestamp($8::float8 / 1000000), to_timestamp($9::float8 / 1000000))",
    )
    .bind(organization.as_uuid())
    .bind(id)
    .bind(candidate.id.as_uuid())
    .bind(digest.as_bytes())
    .bind(&handle.hash()[..])
    .bind(&nonce[..])
    .bind(send.locale.as_str())
    .bind(micros(send.now))
    .bind(micros(expires))
    .bind(send.unit.as_uuid())
    .execute(tx.conn())
    .await
    .map_err(DbError::from)?;
    repo::audit_logs::append(
        tx,
        &NewAuditEntry {
            business_unit_id: Some(send.unit),
            actor,
            subject: Subject::Candidate(candidate.id),
            event: AuditEvent::PortalRecoveryCodeSent {
                received_via: send.received_via,
                received_on: send.received_on,
            },
            trace_id: send.trace_id.clone(),
            occurred_at: send.now,
        },
    )
    .await?;
    Ok(id)
}

/// Whether today's recovery lane and the number's recovery messages of the day have room. A read:
/// the reservation itself is the delivery claim's, so a race here only defers the refusal to it.
async fn has_room(
    tx: &mut TenantTx,
    digest: &crate::candidates::identity::Digest,
    now: Timestamp,
) -> Result<bool, DbError> {
    let day: String = now.to_string().chars().take(10).collect();
    let organization = tx.organization_id().as_uuid();
    let sent: Option<i16> = sqlx::query_scalar(&tenant_sql(
        "SELECT sends FROM identity_phone_sends
         WHERE /*tenant*/organization_id = $1 AND phone_digest = $2 AND lane = 'recovery'
           AND day = $3::date",
    ))
    .bind(organization)
    .bind(digest.as_bytes())
    .bind(&day)
    .fetch_optional(tx.conn())
    .await?;
    if i64::from(sent.unwrap_or(0)) >= SENDS_PER_NUMBER_PER_DAY {
        return Ok(false);
    }
    let ceiling: Option<i32> =
        sqlx::query_scalar("SELECT daily_code_send_ceiling FROM organizations WHERE id = $1")
            .bind(organization)
            .fetch_one(tx.conn())
            .await?;
    let quota = sqlx::query(&tenant_sql(
        "SELECT recovery_sent, recovery_raise FROM identity_send_quota
         WHERE /*tenant*/organization_id = $1 AND day = $2::date",
    ))
    .bind(organization)
    .bind(&day)
    .fetch_optional(tx.conn())
    .await?;
    let (used, raise) = quota.map_or((0, 0), |row| {
        (
            i64::from(row.get::<i32, _>("recovery_sent")),
            i64::from(row.get::<i32, _>("recovery_raise")),
        )
    });
    let allowance = Allowances::of(ceiling.map_or(DEFAULT_DAILY_CEILING, i64::from), raise);
    Ok(used < allowance.recovery)
}
