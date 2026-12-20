//! Consent in the privacy portal (consent and privacy spec §7.4, decision P2; ADR 0004 §1).
//!
//! Only the candidate grants or withdraws consent, through a portal session; no staff route
//! writes the ledger. Every write locks the candidate's row first, so the database orders it
//! against any other action on the candidate, and records the session's
//! `evidence_message_id` with the notice the candidate saw.
//!
//! - **Grant** names the notice version and hash the candidate saw; a stale one is
//!   [`ConsentError::NoticeChanged`]. Granting a purpose that is already active under the same
//!   notice writes nothing and returns the existing grant.
//! - **Withdraw** takes effect at once. Withdrawing a purpose that is not active writes nothing.
//!   The withdrawal records the notice of the grant it ends, and is never refused for a notice.
//! - While the candidate's erasure is `scheduled` behind a legal hold, a grant is
//!   [`ConsentError::ErasureScheduled`]: no AI processing happens during the hold (spec §7.6).

use jiff::Timestamp;

use crate::country_packs::{CountryCode, CountryPackRegistry, NoticeKind, NoticeLocale, Purpose};
use crate::db::DbError;
use crate::ids::ConsentId;
use crate::portal::overview::PortalContext;
use crate::portal::{PortalPrincipal, ProofGrade};
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject, TraceId};
use crate::privacy::consents::{
    ConsentAction, ConsentRecord, ConsentSource, ConsentState, NoticeIdentity, grant_expiry,
    next_occurred_at,
};
use crate::repo;
use crate::tenancy::TenantTx;

/// What the candidate asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Grant,
    Withdraw,
}

/// A grant or withdrawal, with the notice the candidate saw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsentRequest {
    pub decision: Decision,
    pub notice_version: u32,
    pub notice_sha256: String,
}

/// Why a consent change was refused. Carries no personal data.
#[derive(Debug, thiserror::Error)]
pub enum ConsentError {
    /// The session's candidate is gone.
    #[error("the candidate does not exist")]
    NotFound,
    #[error("the candidate is anonymized")]
    CandidateAnonymized,
    /// The grant names a notice version or hash that is not the current one.
    #[error("the notice changed")]
    NoticeChanged,
    /// A grant while the candidate's erasure is `scheduled` behind a legal hold (spec §7.6). A
    /// withdrawal is never refused for it.
    #[error("the candidate's erasure is scheduled")]
    ErasureScheduled,
    /// A grant on the proof of a phone that is not enrolled (or has lapsed), or whose proof was
    /// requested before the enrollment or before the number stopped being shared (ADR 0010
    /// section 5, the grant gate). A withdrawal is never refused for it.
    #[error("the phone is not enrolled for consent grants")]
    PhoneNotEnrolled,
    /// A grant on the proof of a number that several records of the organization hold.
    #[error("several records hold this phone number")]
    PhoneSharedNumber,
    #[error(transparent)]
    Database(#[from] DbError),
}

/// The result of a consent change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsentOutcome {
    /// The pair's state after the change.
    pub state: ConsentState,
    /// The pair's latest row after the change: the one written, or the existing one when the
    /// change was idempotent. `None` when the candidate never decided.
    pub record: Option<ConsentRecord>,
    /// Whether a row was written.
    pub written: bool,
}

/// Applies `request` to the principal's candidate and `purpose` at `now`, in one transaction
/// that starts by locking the candidate's row, and writes `consent.granted` or
/// `consent.withdrawn` to the audit trail when it writes a ledger row.
pub async fn decide(
    tx: &mut TenantTx,
    principal: &PortalPrincipal,
    purpose: Purpose,
    request: &ConsentRequest,
    now: Timestamp,
    trace_id: Option<TraceId>,
) -> Result<ConsentOutcome, ConsentError> {
    let context = PortalContext::load(tx, principal, true)
        .await?
        .ok_or(ConsentError::NotFound)?;
    if context.candidate.is_anonymized() {
        return Err(ConsentError::CandidateAnonymized);
    }
    if request.decision == Decision::Grant
        && repo::privacy_requests::erasure_scheduled(
            tx,
            principal.business_unit_id,
            principal.candidate_id,
        )
        .await?
    {
        return Err(ConsentError::ErasureScheduled);
    }
    // The grant gate lives in the writer, not in its callers: a grant whose proof is a phone is
    // written only when the candidate's phone state allows it, under the candidate's lock and the
    // number lock (shared).
    if request.decision == Decision::Grant
        && let Some(issue_seq) = principal.proof.phone_issue_seq()
    {
        match repo::phone_state::grant_gate(
            tx,
            principal.business_unit_id,
            principal.candidate_id,
            issue_seq,
            now,
        )
        .await?
        {
            Ok(()) => {}
            Err(repo::phone_state::GrantRefusal::NotEnrolled) => {
                return Err(ConsentError::PhoneNotEnrolled);
            }
            // A recovery session never names the share: it answers as an unenrolled phone.
            Err(repo::phone_state::GrantRefusal::SharedNumber) => {
                return Err(
                    if matches!(principal.proof, ProofGrade::RecoveryCode { .. }) {
                        ConsentError::PhoneNotEnrolled
                    } else {
                        ConsentError::PhoneSharedNumber
                    },
                );
            }
        }
    }
    let min_version = context.min_valid_version(purpose);
    let latest = repo::privacy_consents::latest(
        tx,
        principal.business_unit_id,
        principal.candidate_id,
        purpose,
    )
    .await?;
    let state = ConsentState::of(latest.as_ref(), now, min_version, false);
    let unchanged = |latest: Option<ConsentRecord>| ConsentOutcome {
        state,
        record: latest,
        written: false,
    };
    let (action, notice) = match request.decision {
        Decision::Grant => {
            // A phone session is shown the unit's own profile in the locale it chose (ADR 0010
            // section 5, revision 12): its grant names the current notice by hash, in any
            // shipped locale, and the receipt records the locale that matched. A link session
            // names the candidate's locale.
            let current = if principal.proof.is_phone() {
                let unit_country =
                    CountryCode::parse(&context.unit.country_code).ok_or_else(|| {
                        ConsentError::Database(DbError::Query(
                            "a business unit holds an unknown country code".into(),
                        ))
                    })?;
                let profile = CountryPackRegistry::privacy_profile(unit_country);
                NoticeLocale::ALL
                    .into_iter()
                    .map(|locale| profile.notices.get(NoticeKind::Purpose(purpose), locale))
                    .find(|notice| {
                        notice.version() == request.notice_version
                            && notice.sha256_hex() == request.notice_sha256
                    })
                    .ok_or(ConsentError::NoticeChanged)?
            } else {
                let current = context
                    .profile
                    .notices
                    .get(NoticeKind::Purpose(purpose), context.candidate.locale);
                if request.notice_version != current.version()
                    || request.notice_sha256 != current.sha256_hex()
                {
                    return Err(ConsentError::NoticeChanged);
                }
                current
            };
            let notice = NoticeIdentity {
                pack: current.pack().as_str().to_owned(),
                version: current.version(),
                locale: current.locale(),
                sha256: current.sha256_hex(),
            };
            if state.is_active() && latest.as_ref().is_some_and(|row| row.notice == notice) {
                return Ok(unchanged(latest));
            }
            (ConsentAction::Granted, notice)
        }
        Decision::Withdraw => {
            let Some(grant) = latest.as_ref().filter(|_| state.is_active()) else {
                return Ok(unchanged(latest));
            };
            (ConsentAction::Withdrawn, grant.notice.clone())
        }
    };
    let occurred_at = next_occurred_at(latest.as_ref().map(|row| row.occurred_at), now);
    let record = ConsentRecord {
        id: ConsentId::new(),
        business_unit_id: principal.business_unit_id,
        candidate_id: principal.candidate_id,
        purpose,
        action,
        notice,
        source: ConsentSource::Portal,
        evidence_message_id: Some(principal.evidence_message_id.clone()),
        expires_at: match action {
            ConsentAction::Granted => grant_expiry(
                purpose,
                occurred_at,
                context.profile.talent_pool_validity_months,
            ),
            _ => None,
        },
        occurred_at,
    };
    repo::privacy_consents::append(tx, &record).await?;
    let event = match action {
        ConsentAction::Granted => AuditEvent::ConsentGranted {
            purpose,
            consent_id: record.id,
            notice_version: record.notice.version,
            portal_session_id: principal.session_id,
        },
        _ => AuditEvent::ConsentWithdrawn {
            purpose,
            consent_id: record.id,
            notice_version: record.notice.version,
            portal_session_id: Some(principal.session_id),
        },
    };
    repo::audit_logs::append(
        tx,
        &NewAuditEntry {
            business_unit_id: Some(principal.business_unit_id),
            actor: Actor::Candidate(principal.candidate_id),
            subject: Subject::Candidate(principal.candidate_id),
            event,
            trace_id,
            occurred_at,
        },
    )
    .await?;
    let state = ConsentState::of(Some(&record), now.max(occurred_at), min_version, false);
    Ok(ConsentOutcome {
        state,
        record: Some(record),
        written: true,
    })
}

/// The notice a receipt shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceiptNotice {
    pub pack: String,
    pub version: u32,
    pub locale: NoticeLocale,
    pub sha256: String,
    /// The notice as the candidate saw it, filled for this controller. `None` when this build no
    /// longer has that version of the notice.
    pub text: Option<String>,
}

/// Everything the candidate needs to prove what they agreed to (spec §7.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Receipt {
    pub record: ConsentRecord,
    pub organization_name: String,
    pub business_unit_name: String,
    pub notice: ReceiptNotice,
}

/// The receipt of one ledger row of the principal's candidate, or `None` (also for a row of
/// another candidate, unit, or organization).
pub async fn receipt(
    tx: &mut TenantTx,
    principal: &PortalPrincipal,
    consent_id: ConsentId,
    public_origin: &str,
) -> Result<Option<Receipt>, DbError> {
    let Some(record) = repo::privacy_consents::get(
        tx,
        principal.business_unit_id,
        principal.candidate_id,
        consent_id,
    )
    .await?
    else {
        return Ok(None);
    };
    let Some(context) = PortalContext::load(tx, principal, false).await? else {
        return Ok(None);
    };
    Ok(Some(receipt_of(
        &context,
        record,
        public_origin,
        principal.proof.is_phone(),
    )))
}

/// The receipt of `record`, read with `context`.
pub(crate) fn receipt_of(
    context: &PortalContext,
    record: ConsentRecord,
    public_origin: &str,
    neutral: bool,
) -> Receipt {
    let identity = &record.notice;
    let text = CountryPackRegistry::packs()
        .iter()
        .find(|pack| pack.id().as_str() == identity.pack)
        .and_then(|pack| pack.countries().first().map(|c| pack.privacy_profile(*c)))
        .map(|profile| {
            profile
                .notices
                .get(NoticeKind::Purpose(record.purpose), identity.locale)
                .clone()
        })
        .filter(|notice| {
            notice.version() == identity.version && notice.sha256_hex() == identity.sha256
        })
        .map(|notice| {
            // A phone session never reads a retention period (ADR 0010 section 5).
            if neutral {
                notice.render_neutral(&context.notice_values(public_origin))
            } else {
                notice.render(&context.notice_values(public_origin))
            }
        });
    Receipt {
        organization_name: context.organization.name.clone(),
        business_unit_name: context.unit.name.clone(),
        notice: ReceiptNotice {
            pack: identity.pack.clone(),
            version: identity.version,
            locale: identity.locale,
            sha256: identity.sha256.clone(),
            text,
        },
        record,
    }
}

/// The receipt of a ledger row the caller just read with the principal's context: used for the
/// response of [`decide`].
pub async fn receipt_for(
    tx: &mut TenantTx,
    principal: &PortalPrincipal,
    record: ConsentRecord,
    public_origin: &str,
) -> Result<Option<Receipt>, DbError> {
    let Some(context) = PortalContext::load(tx, principal, false).await? else {
        return Ok(None);
    };
    Ok(Some(receipt_of(
        &context,
        record,
        public_origin,
        principal.proof.is_phone(),
    )))
}
