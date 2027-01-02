//! The streamed candidate export (ADR 0012 section 6, consent and privacy spec §7.5).
//!
//! The AI audit history grows without bound, so no transaction loads it. One locked transaction
//! ([`begin`]) builds every other section and binds the export to its request. Each page of the
//! history is then read in its own transaction ([`page`]), and a last one ([`finish`]) completes
//! the request. Every one of them locks the rows that carry the caller's authority and checks it
//! first, in this order: the candidate; for staff, the user, their memberships and the session;
//! for the candidate, the portal session. An erasure, a sign-out or a permission change needs an
//! exclusive lock on one of those rows, so none can commit between a check and what it protects.
//! The caller takes the candidate lock before it calls in here.

use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::auth::UserStatus;
use crate::auth::permissions::{OrgPermission, Permissions};
use crate::auth::sessions::StaffPrincipal;
use crate::db::DbError;
use crate::fast_apply::ExportCompleteness;
use crate::ids::{BusinessUnitId, CandidateId};
use crate::portal::PortalPrincipal;
use crate::privacy::ExportAudience;
use crate::privacy::ai_audit::Weights;
use crate::privacy::ai_audit::chain::ChainRow;
use crate::privacy::audit::{Actor, AuditEvent, TraceId};
use crate::privacy::registry::{
    self, CandidateRef, CurrentKeys, ExportContext, PrivacyError, Recipient,
};
use crate::privacy::requests::{
    self, IdentityConfirmedVia, PrivacyRequest, RequestKind, RequestStatus, RequestedBy,
};
use crate::repo;
use crate::storage::ObjectKey;
use crate::tenancy::TenantTx;

/// The most AI audit entries one transaction reads.
pub const EXPORT_AI_PAGE_ROWS: i64 = 500;

/// How long after its completion a repeat of an export request is served again.
const REDELIVERY: Duration = Duration::from_secs(24 * 60 * 60);

/// How long a file link of an export works.
const FILE_LINK: Duration = Duration::from_secs(60 * 60);

#[derive(Debug, thiserror::Error)]
pub enum ExportError {
    #[error(transparent)]
    Privacy(#[from] PrivacyError),
    /// The session that asked for the export ended.
    #[error("the session ended")]
    SessionEnded,
    /// The caller no longer holds the permission.
    #[error("the permission is gone")]
    Forbidden,
    /// The named request is not one this route can export now.
    #[error("the request is not an open export")]
    NotOpen,
}

impl From<DbError> for ExportError {
    fn from(error: DbError) -> Self {
        Self::Privacy(error.into())
    }
}

/// Which request an export answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFor {
    /// No request named: the portal route repeats the session's own, or one is created.
    NewRequest,
    /// An export request that staff released, or that the candidate confirmed.
    Request(Uuid),
}

/// What every transaction of an export checks the caller against.
pub struct Caller<'a> {
    pub audience: &'a ExportAudience,
    pub actor: Actor,
    pub trace_id: Option<TraceId>,
}

/// An export between its first transaction and its last.
#[derive(Debug)]
pub struct Export {
    reference: CandidateRef,
    request_id: Uuid,
    /// The request was already completed: this download changes nothing on it.
    redelivery: bool,
    /// The confirmed audio that this staff stream actually listed in its first part.
    audio_ids: Vec<Uuid>,
    /// The last entry this document holds.
    high_water: i64,
    /// What the other sections left out.
    omitted: Vec<Value>,
    withheld: bool,
}

impl Export {
    pub fn request_id(&self) -> Uuid {
        self.request_id
    }

    pub fn reference(&self) -> &CandidateRef {
        &self.reference
    }
}

/// The next part of the `ai_evaluations` array.
#[derive(Debug)]
pub struct Page {
    pub evaluations: Vec<Value>,
    pub omitted: u64,
    /// Pass it to the next page; `None` after the last one.
    pub next_after: Option<i64>,
}

fn session_of(audience: &ExportAudience) -> Uuid {
    match audience {
        ExportAudience::Candidate(principal) => principal.session_id.as_uuid(),
        ExportAudience::Staff(principal) => principal.session_id().as_uuid(),
    }
}

/// Locks and checks what the caller's authority rests on, and returns the candidate. The caller of
/// this function already holds the candidate's row.
async fn hold_authority(
    tx: &mut TenantTx,
    reference: &CandidateRef,
    audience: &ExportAudience,
    context: &ExportContext<'_>,
) -> Result<repo::candidates::Candidate, ExportError> {
    let candidate = repo::candidates::get(tx, reference.business_unit_id, reference.candidate_id)
        .await?
        .ok_or(PrivacyError::NotFound)?;
    if candidate.is_anonymized() {
        return Err(PrivacyError::Anonymized.into());
    }
    match audience {
        ExportAudience::Candidate(principal) => {
            hold_portal(tx, reference, &candidate, principal, context).await?;
        }
        ExportAudience::Staff(principal) => hold_staff(tx, principal, context).await?,
    }
    Ok(candidate)
}

async fn hold_portal(
    tx: &mut TenantTx,
    reference: &CandidateRef,
    candidate: &repo::candidates::Candidate,
    principal: &PortalPrincipal,
    context: &ExportContext<'_>,
) -> Result<(), ExportError> {
    let unit = reference.business_unit_id;
    let id = reference.candidate_id;
    if !repo::export_requests::share_portal_session(tx, unit, id, principal.session_id).await? {
        return Err(ExportError::SessionEnded);
    }
    let current = keys_of(tx, context, candidate);
    let proven = repo::portal::session_proof(
        tx,
        unit,
        id,
        principal.session_id,
        context.clock.database_time_override(),
    )
    .await?;
    if !proven.is_some_and(|(kind, digest)| {
        current
            .of_kind(kind)
            .is_some_and(|current| current[..] == digest[..])
    }) {
        return Err(ExportError::SessionEnded);
    }
    Ok(())
}

async fn hold_staff(
    tx: &mut TenantTx,
    principal: &StaffPrincipal,
    context: &ExportContext<'_>,
) -> Result<(), ExportError> {
    let user = principal.user_id();
    // The writers' order: the user's rows, then the sessions they end.
    let standing = repo::users::share_standing(tx, user)
        .await?
        .ok_or(ExportError::Forbidden)?;
    repo::export_requests::share_memberships(tx, user).await?;
    let now = context.clock.now();
    let live = repo::sessions::share_times(tx, principal.session_id())
        .await?
        .is_some_and(|session| {
            session.user_id == user
                && session.revoked_at.is_none()
                && session.idle_expires_at > now
                && session.absolute_expires_at > now
        });
    if !live {
        return Err(ExportError::SessionEnded);
    }
    let mut memberships = repo::memberships::for_user(tx, user).await?;
    let allowed = standing.status == Some(UserStatus::Active)
        && standing.org_role.is_some_and(|role| {
            Permissions::for_licensed_user(role, &mut memberships, context.white_label_rpo)
                .has(OrgPermission::PrivacyManage)
        });
    if !allowed {
        return Err(ExportError::Forbidden);
    }
    Ok(())
}

fn keys_of(
    tx: &TenantTx,
    context: &ExportContext<'_>,
    candidate: &repo::candidates::Candidate,
) -> CurrentKeys {
    CurrentKeys::of(
        context.keys,
        tx.organization_id(),
        candidate.email.as_deref(),
        candidate.phone.as_deref(),
    )
}

/// The locked transaction: builds every section but `ai_evaluations`, fixes the last entry the
/// document will hold, binds the export to its request, and writes `export.started`. The
/// sections are returned to be sent once the transaction has committed.
pub async fn begin(
    tx: &mut TenantTx,
    reference: &CandidateRef,
    caller: &Caller<'_>,
    target: ExportFor,
    context: &ExportContext<'_>,
) -> Result<(Export, Map<String, Value>), ExportError> {
    let audience = caller.audience;
    let matched = match audience {
        ExportAudience::Candidate(principal) => {
            principal.organization_id() == tx.organization_id()
                && principal.business_unit_id == reference.business_unit_id
                && principal.candidate_id == reference.candidate_id
                && caller.actor == Actor::Candidate(reference.candidate_id)
        }
        ExportAudience::Staff(principal) => {
            principal.organization_id() == tx.organization_id()
                && caller.actor == Actor::User(principal.user_id())
        }
    };
    if !matched {
        return Err(PrivacyError::NotFound.into());
    }
    let unit = reference.business_unit_id;
    let candidate = repo::candidates::get_for_update(tx, unit, reference.candidate_id)
        .await?
        .ok_or(PrivacyError::NotFound)?;
    if candidate.is_anonymized() {
        return Err(PrivacyError::Anonymized.into());
    }
    hold_authority(tx, reference, audience, context).await?;
    let country = repo::business_units::country_code(tx, unit)
        .await?
        .ok_or(PrivacyError::NotFound)?;
    let current = keys_of(tx, context, &candidate);
    let binding = crate::offers::contact_binding(context.keys, tx.organization_id(), &candidate);
    let (request_id, redelivery) = match target {
        ExportFor::Request(id) => named_request(tx, reference, audience, id).await?,
        ExportFor::NewRequest => {
            own_request(tx, reference, audience, &country, candidate.country).await?
        }
    };

    // Assembled after the request exists, so `requests` lists it, unless it is the candidate's
    // own unfinished download.
    let recipient = Recipient {
        binding: &binding,
        share_grant: context.share_grant,
    };
    let mut head = registry::assemble(tx, reference, audience, &current, recipient).await?;
    let audio_ids = {
        let original = if redelivery {
            Some(
                repo::screening_audio::exported(tx, unit, reference.candidate_id, request_id)
                    .await?,
            )
        } else {
            None
        };
        crate::messaging::candidate_data::export_audio(&mut head, original.as_deref())?
    };
    if matches!(audience, ExportAudience::Candidate(_)) {
        crate::interviews::export_link::add_links(
            tx,
            unit,
            reference.candidate_id,
            request_id,
            context.keys,
            &mut head,
        )
        .await?;
    }
    sign_files(&mut head, context).await?;
    let omitted = match head.remove("omitted") {
        Some(Value::Array(omitted)) => omitted,
        _ => Vec::new(),
    };
    // Withheld offers are not listed in `omitted`, which would disclose how many there are.
    let withheld = head
        .get("offers_status")
        .is_some_and(|status| status == "partial");
    let high_water = repo::export_requests::high_water(tx, unit, reference.candidate_id).await?;
    audit(
        tx,
        reference,
        caller,
        AuditEvent::ExportStarted {
            request_id,
            session_id: session_of(audience),
        },
        reference.at,
    )
    .await?;
    Ok((
        Export {
            reference: *reference,
            request_id,
            redelivery,
            audio_ids,
            high_water,
            omitted,
            withheld,
        },
        head,
    ))
}

/// The request the route named: staff may repeat any that the portal route did not create; the
/// candidate only the one their confirmation released in this session.
async fn named_request(
    tx: &mut TenantTx,
    reference: &CandidateRef,
    audience: &ExportAudience,
    id: Uuid,
) -> Result<(Uuid, bool), ExportError> {
    let unit = reference.business_unit_id;
    let request = repo::privacy_requests::find_for_update(tx, unit, id)
        .await?
        .filter(|request| {
            request.candidate_id == reference.candidate_id && request.kind == RequestKind::Export
        })
        .ok_or(PrivacyError::NotFound)?;
    if request.status == RequestStatus::AwaitingIdentityCheck {
        return Err(PrivacyError::IdentityCheckPending.into());
    }
    let (origin, bound) = repo::export_requests::binding(tx, unit, id).await?;
    let session = session_of(audience);
    let (new_origin, reachable) = match audience {
        ExportAudience::Staff(_) => ("staff", origin.as_deref() != Some("portal_export")),
        ExportAudience::Candidate(_) => {
            let confirmed =
                request.intake.identity_confirmed_via == Some(IdentityConfirmedVia::EmailLink);
            let same = match origin.as_deref() {
                // Released just now, by this confirmation.
                None => true,
                Some(origin) => origin == "identity_confirmation" && bound == Some(session),
            };
            ("identity_confirmation", confirmed && same)
        }
    };
    if !reachable {
        return Err(ExportError::NotOpen);
    }
    let redelivery = match request.status {
        RequestStatus::Open => false,
        RequestStatus::Completed
            if bound == Some(session)
                && request.completed_at.is_some_and(|completed| {
                    reference.at.duration_since(completed).unsigned_abs() < REDELIVERY
                }) =>
        {
            true
        }
        _ => return Err(ExportError::NotOpen),
    };
    // A staff attempt leaves an open request that a confirmation released to the candidate's
    // session; `finish` binds it to whoever completes it.
    let kept = matches!(audience, ExportAudience::Staff(_))
        && !redelivery
        && origin.as_deref() == Some("identity_confirmation");
    if !kept {
        repo::export_requests::bind(tx, unit, id, new_origin, session).await?;
    }
    Ok((id, redelivery))
}

/// Without a named request, the portal route repeats the session's own open export, then its
/// latest completed one inside the redelivery window; otherwise a new request is stored.
async fn own_request(
    tx: &mut TenantTx,
    reference: &CandidateRef,
    audience: &ExportAudience,
    unit_country: &str,
    residence: Option<crate::country_packs::CountryCode>,
) -> Result<(Uuid, bool), ExportError> {
    let unit = reference.business_unit_id;
    let candidate: CandidateId = reference.candidate_id;
    let session = session_of(audience);
    let now = reference.at;
    let (origin, requested_by) = match audience {
        ExportAudience::Candidate(_) => ("portal_export", RequestedBy::Candidate),
        ExportAudience::Staff(_) => ("staff", RequestedBy::Staff),
    };
    if requested_by == RequestedBy::Candidate {
        if let Some(id) =
            repo::export_requests::open_for_session(tx, unit, candidate, session).await?
        {
            return Ok((id, false));
        }
        let since = now.checked_sub(REDELIVERY).unwrap_or(Timestamp::MIN);
        if let Some(id) =
            repo::export_requests::completed_for_session(tx, unit, candidate, session, since)
                .await?
        {
            return Ok((id, true));
        }
    }
    let kind = RequestKind::Export;
    let request = PrivacyRequest {
        id: Uuid::new_v4(),
        business_unit_id: unit,
        candidate_id: candidate,
        kind,
        status: RequestStatus::Open,
        ai_audit_entry_id: None,
        message: None,
        resolution: None,
        response: None,
        resolved_by: None,
        requested_by,
        due_at: kind.deadline(now, requests::deadlines(unit_country, residence)?),
        execute_after: None,
        created_at: now,
        completed_at: None,
        intake: requests::Intake::default(),
        completeness: None,
    };
    repo::privacy_requests::insert(tx, &request).await?;
    repo::export_requests::bind(tx, unit, request.id, origin, session).await?;
    Ok((request.id, false))
}

async fn audit(
    tx: &mut TenantTx,
    reference: &CandidateRef,
    caller: &Caller<'_>,
    event: AuditEvent,
    occurred_at: Timestamp,
) -> Result<(), DbError> {
    repo::audit_logs::append(
        tx,
        &crate::privacy::audit::NewAuditEntry {
            business_unit_id: Some(reference.business_unit_id),
            actor: caller.actor,
            subject: crate::privacy::audit::Subject::Candidate(reference.candidate_id),
            event,
            trace_id: caller.trace_id.clone(),
            occurred_at,
        },
    )
    .await?;
    Ok(())
}

/// One page of the history after `after_seq` (`0` for the first), in a transaction of its own
/// that already holds the candidate's row.
pub async fn page(
    tx: &mut TenantTx,
    export: &Export,
    audience: &ExportAudience,
    after_seq: i64,
    context: &ExportContext<'_>,
) -> Result<Page, ExportError> {
    let reference = &export.reference;
    let candidate = hold_authority(tx, reference, audience, context).await?;
    let rows = repo::export_requests::page(
        tx,
        reference.business_unit_id,
        reference.candidate_id,
        after_seq,
        export.high_water,
        EXPORT_AI_PAGE_ROWS,
    )
    .await?;
    let current = keys_of(tx, context, &candidate);
    let ids: Vec<Uuid> = rows.iter().map(|(row, _)| row.id).collect();
    let previous =
        crate::resumes::privacy::previous_address_entries(tx, reference, &current, &ids).await?;
    let next_after = rows
        .last()
        .map(|(row, _)| row.chain_seq)
        .filter(|&last| last < export.high_water);
    let mut omitted = 0;
    let mut evaluations = Vec::with_capacity(rows.len());
    let hidden = super::ai_audit::hidden_screening_entries(
        tx,
        reference.business_unit_id,
        reference.candidate_id,
        rows.iter().map(|(row, _)| row),
    )
    .await?;
    for (row, outcome) in rows {
        if previous.contains(&row.id) {
            omitted += 1;
            continue;
        }
        if hidden.contains(&row.id) {
            evaluations.push(json!({
                "id": row.id,
                "feature": row.feature,
                "occurred_at": repo::from_micros(row.occurred_at_micros).to_string(),
                "recipient_unverified": true,
            }));
        } else {
            evaluations.push(evaluation(&row, outcome, audience)?);
        }
    }
    Ok(Page {
        evaluations,
        omitted,
        next_after,
    })
}

fn evaluation(
    row: &ChainRow,
    outcome: Option<String>,
    audience: &ExportAudience,
) -> Result<Value, DbError> {
    let stored = Weights::from_stored(&row.weights);
    let weights = match audience {
        ExportAudience::Candidate(_) => stored.candidate_view(),
        ExportAudience::Staff(_) => stored,
    };
    let mut evaluation = json!({
        "id": row.id,
        "purpose": row.purpose,
        "consent_id": row.consent_id,
        "feature": row.feature,
        "provider": row.provider,
        "model": row.model,
        "prompt_version": row.prompt_version,
        "weights": weights,
        "occurred_at": repo::from_micros(row.occurred_at_micros).to_string(),
    });
    // Staff see only the current draft through recorded_interviews, which checks
    // the reader's panel status. The audit chain also contains replaced drafts.
    if matches!(audience, ExportAudience::Staff(_))
        && row.feature == crate::interviews::synthesis::PURPOSE
    {
        return Ok(evaluation);
    }
    if let Some(outcome) = outcome {
        evaluation["outcome"] = serde_json::from_str(&outcome)
            .map_err(|_| DbError::Query("invalid stored AI outcome".into()))?;
    }
    Ok(evaluation)
}

/// The same boundary governs a download and the sweep that removes its proof.
pub(super) fn handover_cutoff(now: Timestamp) -> Timestamp {
    now.checked_sub(SignedDuration::from_hours(7 * 24))
        .unwrap_or(Timestamp::MIN)
}

/// Check one staff audio handover (§7.14). The caller checks staff authority and the
/// recording in this transaction, and repeats the checks after reading the object.
/// Use the database clock in production. Tests can supply the instant to check.
pub async fn handover_eligible(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate_id: CandidateId,
    request_id: Uuid,
    at: Option<Timestamp>,
) -> Result<bool, DbError> {
    let Some(candidate) = repo::candidates::get_for_share(tx, unit, candidate_id).await? else {
        return Ok(false);
    };
    if candidate.is_anonymized()
        || candidate.phone.is_none()
        || repo::privacy_requests::erasure_scheduled(tx, unit, candidate_id).await?
    {
        return Ok(false);
    }
    let Some((completed, database_now)) = repo::privacy_requests::handover_times(
        tx,
        unit,
        candidate_id,
        request_id,
        candidate.phone_revision,
    )
    .await?
    else {
        return Ok(false);
    };
    let now = at.unwrap_or(database_now);
    Ok(completed <= now && completed > handover_cutoff(now))
}

/// Both staff handover operations use this ordered set. Call again after storage I/O
/// under the candidate lock, then verify the session and the same object reference
/// before committing the access audit. The caller must check staff authority each time.
pub async fn handover_audio(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate_id: CandidateId,
    request_id: Uuid,
    at: Option<Timestamp>,
) -> Result<Vec<Uuid>, DbError> {
    if !handover_eligible(tx, unit, candidate_id, request_id, at).await? {
        return Ok(Vec::new());
    }
    repo::screening_audio::exported(tx, unit, candidate_id, request_id).await
}

/// A competing stream can finish with a different snapshot. Only the first completion
/// establishes membership. Intersect under the same candidate lock before signing.
pub async fn restrict_portal_audio(
    tx: &mut TenantTx,
    export: &Export,
    screenings: &mut Value,
) -> Result<(), DbError> {
    let reference = &export.reference;
    let members = repo::screening_audio::exported(
        tx,
        reference.business_unit_id,
        reference.candidate_id,
        export.request_id,
    )
    .await?;
    crate::messaging::candidate_data::filter_audio(screenings, Some(&members))?;
    Ok(())
}

/// Check the original portal binding, under the candidate lock, independently of staff handover.
pub async fn portal_audio(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    request: Uuid,
    keys: &crate::candidates::identity::DigestKeys,
    redeem: bool,
) -> Result<Option<Timestamp>, DbError> {
    let Some(row) = repo::candidates::get_for_share(tx, unit, candidate).await? else {
        return Ok(None);
    };
    if row.is_anonymized() || repo::privacy_requests::erasure_scheduled(tx, unit, candidate).await?
    {
        return Ok(None);
    }
    let current = CurrentKeys::of(
        keys,
        tx.organization_id(),
        row.email.as_deref(),
        row.phone.as_deref(),
    );
    repo::privacy_requests::portal_audio_deadline(
        tx,
        unit,
        candidate,
        request,
        &current,
        row.phone_revision,
        redeem,
    )
    .await
}

/// The last transaction, which already holds the candidate's row: completes the request once and
/// returns the members that close the document.
pub async fn finish(
    tx: &mut TenantTx,
    export: &Export,
    caller: &Caller<'_>,
    ai_omitted: u64,
    context: &ExportContext<'_>,
) -> Result<Map<String, Value>, ExportError> {
    let reference = &export.reference;
    let unit = reference.business_unit_id;
    let id = export.request_id;
    let candidate = hold_authority(tx, reference, caller.audience, context).await?;
    // The client sets the pace of the stream, so the export began arbitrarily long ago.
    let now = context.clock.now();
    let mut omitted = export.omitted.clone();
    if ai_omitted > 0 {
        omitted.push(crate::resumes::privacy::omission(
            "ai_audit_entries",
            ai_omitted,
        ));
    }
    let completeness = if omitted.is_empty() && !export.withheld {
        ExportCompleteness::Complete
    } else {
        ExportCompleteness::Partial
    };
    let completed = if export.redelivery {
        None
    } else {
        repo::privacy_requests::complete_export(tx, unit, id, now).await?
    };
    if let Some(request) = completed {
        let current = candidate.phone.as_ref().map(|_| candidate.phone_revision);
        if matches!(caller.audience, ExportAudience::Staff(_))
            && request.intake.checked_current_phone(current)
        {
            repo::privacy_requests::bind_handover(tx, unit, id).await?;
        }
        if let ExportAudience::Candidate(principal) = caller.audience {
            let (kind, digest) = repo::portal::session_proof(
                tx,
                unit,
                reference.candidate_id,
                principal.session_id,
                context.clock.database_time_override(),
            )
            .await?
            .ok_or(ExportError::SessionEnded)?;
            let revision = (kind.as_str() == "phone").then_some(candidate.phone_revision);
            repo::privacy_requests::bind_export_proof(
                tx,
                unit,
                reference.candidate_id,
                id,
                kind.as_str(),
                &digest,
                revision,
            )
            .await?;
        }
        repo::screening_audio::record_export(
            tx,
            unit,
            reference.candidate_id,
            id,
            &export.audio_ids,
        )
        .await?;
        repo::privacy_requests::set_completeness(tx, unit, id, completeness).await?;
        // The redelivery window belongs to the session that completed the request.
        let (origin, _) = repo::export_requests::binding(tx, unit, id).await?;
        if let Some(origin) = origin.filter(|origin| origin == "identity_confirmation") {
            let session = session_of(caller.audience);
            repo::export_requests::bind(tx, unit, id, &origin, session).await?;
        }
        audit(
            tx,
            reference,
            caller,
            AuditEvent::ExportGenerated { request_id: id },
            now,
        )
        .await?;
    } else {
        // Completed before, by an earlier attempt or by one running beside this one.
        audit(
            tx,
            reference,
            caller,
            AuditEvent::ExportRedelivered { request_id: id },
            now,
        )
        .await?;
    }
    Ok(Map::from_iter([
        ("omitted".into(), Value::Array(omitted)),
        ("status".into(), json!(completeness.as_str())),
    ]))
}

/// Replaces the object key of each file with a signed URL.
async fn sign_files(
    document: &mut Map<String, Value>,
    context: &ExportContext<'_>,
) -> Result<(), DbError> {
    let files = document.entry("files").or_insert_with(|| json!([]));
    for file in files.as_array_mut().into_iter().flatten() {
        let Some(file) = file.as_object_mut() else {
            continue;
        };
        let Some(Value::String(key)) = file.remove("object_key") else {
            continue;
        };
        let key = ObjectKey::parse(&key)
            .map_err(|_| DbError::Query("a stored file has an invalid object key".into()))?;
        let store = context
            .store
            .ok_or_else(|| DbError::Query("no object store to sign an export's files".into()))?;
        let signed = store
            .signed_download_url(&key, FILE_LINK)
            .await
            .map_err(|error| DbError::Query(Box::new(error)))?;
        file.insert("url".into(), json!(signed.url));
        file.insert("expires_at".into(), json!(signed.expires_at.to_string()));
    }
    Ok(())
}
