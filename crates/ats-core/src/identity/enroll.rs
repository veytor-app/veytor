//! Enrollment of a phone by a staff identity check (ADR 0010 section 5, **Enrollment**, and
//! section 7; consent spec §7.11).
//!
//! A phone is enrolled when the candidate proved it themselves or a user with `privacy.manage`
//! checked the person and the phone, never because a user typed it. The enrollment draws
//! `phone_enrollment_seq` from the order sequence under the exclusive number lock, so a code
//! requested before it can never grant (the grant gate compares the two).

use jiff::Timestamp;
use jiff::civil::Date;

use crate::candidates::identity::DigestKeys;
use crate::db::DbError;
use crate::ids::BusinessUnitId;
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, ReceivedVia, Subject, TraceId};
use crate::repo::candidates::Candidate;
use crate::repo::{self, micros, number_locks, tenant_sql};
use crate::tenancy::TenantTx;

/// Why a phone was not enrolled. Carries no personal data.
#[derive(Debug, thiserror::Error)]
pub enum EnrollError {
    /// The candidate holds no phone to enroll.
    #[error("the candidate holds no phone")]
    NoPhone,
    /// The revision the user saw is no longer the candidate's: the number changed since, so a
    /// check made before it never covers the new number.
    #[error("the phone changed")]
    PhoneChanged,
    #[error(transparent)]
    Database(#[from] DbError),
}

/// Enrolls the phone of `candidate`, which the caller read `FOR UPDATE` in `tx`, when
/// `seen_revision` is its current `phone_revision`. The number lock is taken last, exclusive, and
/// the enrollment draws a fresh point in the order of issuance, also for a phone that was enrolled
/// before (a staff check after a lapse enrolls it anew, and every earlier session stops granting).
#[allow(clippy::too_many_arguments)]
pub async fn enroll_phone(
    tx: &mut TenantTx,
    keys: &DigestKeys,
    unit: BusinessUnitId,
    candidate: &Candidate,
    seen_revision: i32,
    received_via: ReceivedVia,
    received_on: Option<Date>,
    actor: Actor,
    trace_id: Option<TraceId>,
    now: Timestamp,
) -> Result<(), EnrollError> {
    const ENROLL: &str = "UPDATE candidates
SET phone_enrolled_at = to_timestamp($4::float8 / 1000000),
    phone_enrollment_seq = nextval('identity_order_seq')
WHERE /*tenant*/organization_id = $1 AND business_unit_id = $2 AND id = $3
  AND phone IS NOT NULL AND phone_revision = $5";
    let Some(phone) = candidate.phone.as_deref() else {
        return Err(EnrollError::NoPhone);
    };
    if candidate.phone_revision != seen_revision {
        return Err(EnrollError::PhoneChanged);
    }
    number_locks::lock(tx, keys, [phone]).await?;
    let changed = sqlx::query(&tenant_sql(ENROLL))
        .bind(tx.organization_id().as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.id.as_uuid())
        .bind(micros(now))
        .bind(seen_revision)
        .execute(tx.conn())
        .await
        .map_err(DbError::from)?
        .rows_affected();
    if changed != 1 {
        return Err(EnrollError::PhoneChanged);
    }
    repo::audit_logs::append(
        tx,
        &NewAuditEntry {
            business_unit_id: Some(unit),
            actor,
            subject: Subject::Candidate(candidate.id),
            event: AuditEvent::CandidatePhoneEnrolled {
                received_via,
                received_on,
            },
            trace_id,
            occurred_at: now,
        },
    )
    .await?;
    Ok(())
}
