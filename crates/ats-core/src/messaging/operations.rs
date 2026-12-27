//! What staff do to a session after its start (cancel, confirm the recipient), and what a
//! correction of the candidate's contact does to sessions and grants (async screening spec
//! §6.1, §6.2, §7.5).

use jiff::Timestamp;
use serde_json::json;
use uuid::Uuid;

use super::session::SessionStatus;
use crate::candidates::ValidCandidate;
use crate::candidates::identity::{normalize_email, normalize_phone};
use crate::country_packs::Purpose;
use crate::db::DbError;
use crate::ids::{BusinessUnitId, CandidateId, ConsentId};
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject, TraceId};
use crate::privacy::consents::{ConsentAction, ConsentRecord, ConsentSource, next_occurred_at};
use crate::repo::candidates::ContactChange;
use crate::repo::{self, messaging_sessions as sessions};
use crate::tenancy::TenantTx;

#[derive(Debug, thiserror::Error)]
pub enum OperationError {
    #[error("the session does not exist in this unit")]
    NotFound,
    /// The session is not in a state that allows the operation.
    #[error("the session does not allow this operation")]
    Conflict,
    #[error(transparent)]
    Db(#[from] DbError),
}

/// Cancels an open session in the caller's transaction: `expired` (`cancelled`), and nothing
/// pending is sent.
pub async fn cancel(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    session: Uuid,
    actor: Actor,
    trace_id: Option<TraceId>,
    now: Timestamp,
) -> Result<(), OperationError> {
    let subject = lock_candidate(tx, unit, session).await?;
    sessions::lock_application(tx, unit, subject.application_id).await?;
    let row = sessions::lock_session(tx, unit, session)
        .await?
        .ok_or(OperationError::NotFound)?;
    let from = SessionStatus::parse(&row.status)
        .filter(|status| status.is_open())
        .ok_or(OperationError::Conflict)?;
    let by = Cancelling {
        unit,
        candidate: CandidateId::from_uuid(subject.candidate_id),
        actor,
        trace_id,
        now,
    };
    expire_as_cancelled(tx, &by, session, from).await?;
    Ok(())
}

/// Ends every open session of a candidate whose erasure is now scheduled, as a staff cancel
/// does, and skips whatever still waits to be sent to them (spec §6.2). The caller holds the
/// candidate row.
pub(crate) async fn erasure_scheduled(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    actor: Actor,
    trace_id: Option<TraceId>,
    now: Timestamp,
) -> Result<(), DbError> {
    let by = Cancelling {
        unit,
        candidate,
        actor,
        trace_id,
        now,
    };
    for row in sessions::open_sessions_of_candidate(tx, unit, candidate).await? {
        sessions::lock_application(tx, unit, row.application_id).await?;
        let locked = sessions::lock_session(tx, unit, row.id).await?;
        // It may have ended while this waited for its lock.
        if let Some(from) = locked
            .and_then(|locked| SessionStatus::parse(&locked.status))
            .filter(|status| status.is_open())
        {
            expire_as_cancelled(tx, &by, row.id, from).await?;
        }
    }
    sessions::skip_pending_of_candidate(tx, unit, candidate, now).await
}

/// Who cancels sessions of which candidate, for their audit rows.
struct Cancelling {
    unit: BusinessUnitId,
    candidate: CandidateId,
    actor: Actor,
    trace_id: Option<TraceId>,
    now: Timestamp,
}

/// Ends the open, locked `session`: `expired` (`cancelled`), and nothing pending is sent.
async fn expire_as_cancelled(
    tx: &mut TenantTx,
    by: &Cancelling,
    session: Uuid,
    from: SessionStatus,
) -> Result<(), DbError> {
    let entry = |event| NewAuditEntry {
        business_unit_id: Some(by.unit),
        actor: by.actor,
        subject: Subject::Candidate(by.candidate),
        event,
        trace_id: by.trace_id.clone(),
        occurred_at: by.now,
    };
    sessions::end(tx, by.unit, session, "expired", Some("cancelled"), by.now).await?;
    sessions::skip_pending(tx, by.unit, session, by.now).await?;
    repo::audit_logs::append(
        tx,
        &entry(AuditEvent::ScreeningCancelled {
            session_id: session,
        }),
    )
    .await?;
    repo::audit_logs::append(
        tx,
        &entry(AuditEvent::ScreeningStatusChanged {
            session_id: session,
            from: from.as_str(),
            to: "expired",
            end_reason: Some("cancelled"),
        }),
    )
    .await?;
    Ok(())
}

/// Lifts the `recipient_unverified` mark of a session: a staff member states that its
/// historical recipient was the candidate. No withdrawn grant returns.
pub async fn confirm_recipient(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    session: Uuid,
    actor: Actor,
    trace_id: Option<TraceId>,
    now: Timestamp,
) -> Result<(), OperationError> {
    // Only a signed-in user holds `screening.manage`.
    let Actor::User(user) = actor else {
        return Err(OperationError::Conflict);
    };
    let subject = lock_candidate(tx, unit, session).await?;
    sessions::lock_application(tx, unit, subject.application_id).await?;
    sessions::lock_session(tx, unit, session)
        .await?
        .ok_or(OperationError::NotFound)?;
    let confirmed = json!({
        "by": { "kind": "user", "id": user.as_uuid() },
        "at": now.to_string(),
    });
    if !sessions::confirm_recipient(tx, unit, session, &confirmed).await? {
        return Err(OperationError::Conflict);
    }
    let candidate = CandidateId::from_uuid(subject.candidate_id);
    repo::audit_logs::append(
        tx,
        &NewAuditEntry {
            business_unit_id: Some(unit),
            actor,
            subject: Subject::Candidate(candidate),
            event: AuditEvent::ScreeningRecipientConfirmed {
                session_id: session,
                candidate_id: candidate,
                confirmed_by: user.as_uuid(),
            },
            trace_id,
            occurred_at: now,
        },
    )
    .await?;
    Ok(())
}

/// Reads the session's subject and locks its candidate, the first lock of the order.
async fn lock_candidate(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    session: Uuid,
) -> Result<sessions::SessionSubject, OperationError> {
    let subject = sessions::session_subject(tx, session)
        .await?
        .filter(|subject| subject.business_unit_id == unit.as_uuid())
        .ok_or(OperationError::NotFound)?;
    repo::candidates::get_for_update(tx, unit, CandidateId::from_uuid(subject.candidate_id))
        .await?
        .ok_or(OperationError::NotFound)?;
    Ok(subject)
}

/// Applies a correction of the candidate's contact, in the transaction of the update, which
/// holds the candidate row: every session on the changed contact that ran on another address is
/// marked `recipient_unverified`, an open one ends, and the screening grants such sessions made
/// are withdrawn. `candidate` holds the new values.
pub(crate) async fn contact_corrected(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    id: CandidateId,
    change: ContactChange,
    candidate: &ValidCandidate,
    now: Timestamp,
) -> Result<(), DbError> {
    let email = candidate.email.as_deref().and_then(normalize_email);
    let phone = candidate.phone.as_deref().map(|phone| {
        normalize_phone(phone, candidate.country).unwrap_or_else(|_| phone.to_owned())
    });
    for (changed, channels, address) in [
        (change.email, &["email"][..], email),
        (change.phone, &["whatsapp", "sms"][..], phone),
    ] {
        if !changed {
            continue;
        }
        let address = address.as_deref();
        let corrected =
            sessions::sessions_on_another_address(tx, unit, id, channels, address).await?;
        if corrected.is_empty() {
            continue;
        }
        for row in &corrected {
            let Some(from) = SessionStatus::parse(&row.status).filter(|status| status.is_open())
            else {
                continue;
            };
            sessions::lock_application(tx, unit, row.application_id).await?;
            sessions::lock_session(tx, unit, row.id).await?;
            sessions::end(tx, unit, row.id, "expired", Some("recipient_changed"), now).await?;
            sessions::skip_pending(tx, unit, row.id, now).await?;
            repo::audit_logs::append(
                tx,
                &system(
                    unit,
                    id,
                    AuditEvent::ScreeningStatusChanged {
                        session_id: row.id,
                        from: from.as_str(),
                        to: "expired",
                        end_reason: Some("recipient_changed"),
                    },
                    now,
                ),
            )
            .await?;
        }
        for row in &corrected {
            sessions::mark_unverified(tx, unit, row.id, now).await?;
        }
        withdraw(tx, unit, id, channels, address, now).await?;
    }
    Ok(())
}

/// Withdraws each active AI grant whose evidence is a message of a session that ran on another
/// address than `address`. A grant with another source or evidence stays.
async fn withdraw(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    channels: &[&str],
    address: Option<&str>,
    now: Timestamp,
) -> Result<(), DbError> {
    for purpose in [Purpose::AiScoring, Purpose::InterviewRecording] {
        let Some(grant) = repo::privacy_consents::latest(tx, unit, candidate, purpose)
            .await?
            .filter(|row| {
                row.action == ConsentAction::Granted && row.source == ConsentSource::Screening
            })
        else {
            continue;
        };
        let Some(message) = grant
            .evidence_message_id
            .as_deref()
            .and_then(|id| Uuid::parse_str(id).ok())
        else {
            continue;
        };
        if !sessions::message_ran_elsewhere(tx, unit, candidate, message, channels, address).await?
        {
            continue;
        }
        let record = ConsentRecord {
            id: ConsentId::new(),
            business_unit_id: unit,
            candidate_id: candidate,
            purpose,
            action: ConsentAction::Withdrawn,
            notice: grant.notice,
            source: ConsentSource::Screening,
            evidence_message_id: grant.evidence_message_id,
            expires_at: None,
            occurred_at: next_occurred_at(Some(grant.occurred_at), now),
        };
        repo::privacy_consents::append(tx, &record).await?;
        repo::audit_logs::append(
            tx,
            &system(
                unit,
                candidate,
                AuditEvent::ScreeningConsentWithdrawn {
                    purpose,
                    consent_id: record.id,
                    notice_version: record.notice.version,
                },
                record.occurred_at,
            ),
        )
        .await?;
    }
    Ok(())
}

fn system(
    unit: BusinessUnitId,
    candidate: CandidateId,
    event: AuditEvent,
    occurred_at: Timestamp,
) -> NewAuditEntry {
    NewAuditEntry {
        business_unit_id: Some(unit),
        actor: Actor::System,
        subject: Subject::Candidate(candidate),
        event,
        trace_id: None,
        occurred_at,
    }
}
