//! The candidate's answer to an offer (offers spec §7.7; ADR 0015 A2). An accept is one guarded
//! transaction under the locks candidate, application, offer, job, opening, stage: the
//! signature, the filled opening, the move to `hired`, the onboarding launch, the email rows and
//! the audit row all commit, or none does.

use std::net::IpAddr;
use std::time::Duration;

use jiff::Timestamp;
use sqlx::PgPool;
use uuid::Uuid;

use crate::ai::Clock;
use crate::country_packs::{CountryPackRegistry, NoticeLocale, current_disclosure};
use crate::db::DbError;
use crate::extensions::onboarding::{LaunchInput, Onboarding};
use crate::ids::{ApplicationId, JobId, JobOfferId, JobOpeningId, PipelineStageId, UserId};
use crate::jobs::drafts::JobIssue;
use crate::jobs::workflow::{self, WorkflowError, openings};
use crate::pipeline::applications::{self, ApplicationError, Move, MoveItem};
use crate::pipeline::automations::StageEntryDispatch;
use crate::privacy::audit::{AuditEvent, TraceId};
use crate::queue::OfferEmailQueue;
use crate::repo::candidates::CreatedBy;
use crate::repo::{self, from_micros};
use crate::tenancy::{TenantScope, TenantTx};

use super::access::{self, Current, Keys, OfferContext, Purpose};
use super::dispatch::{AnswerProof, DeclineReason, LinkDelivery, SkipReason};
use super::links::OfferLink;
use super::repository::{self, Accepted, Declined};
use super::transitions::record;
use super::{
    Context, OfferError, OfferStatus, SHARED_PROVENANCE, contact_binding, is_shared_provenance,
    outbox,
};

/// The bounds of a typed signature, in characters after trimming.
pub const SIGNATURE_NAME_CHARS: std::ops::RangeInclusive<usize> = 2..=200;
pub const MAX_NOTE_CHARS: usize = 1_000;
pub const MAX_USER_AGENT_CHARS: usize = 500;

/// What the candidate signs. Personal data: no `Debug`.
pub struct Signature {
    pub signature_name: String,
    pub letter_sha256: String,
    pub disclosure_version: u32,
    pub disclosure_sha256: String,
    pub agrees: bool,
    pub ip: IpAddr,
    pub user_agent: Option<String>,
}

/// Why the candidate declines. The note is personal data: no `Debug`.
pub struct Refusal {
    pub reason: DeclineReason,
    pub note: Option<String>,
}

/// What an answer writes through.
pub struct Deps<'a> {
    /// Tells Google that a filled job has left the public pages.
    pub indexing: &'a crate::jobs::indexing::Indexing,
    pub keys: Keys<'a>,
    pub emails: &'a dyn OfferEmailQueue,
    pub onboarding: &'a dyn Onboarding,
    pub stage_entry: &'a dyn StageEntryDispatch,
    pub trace_id: Option<TraceId>,
    pub lock_timeout: Duration,
    /// Read once, after the last lock: the expiry check and `answered_at` use that reading.
    pub clock: &'a dyn Clock,
}

#[derive(Debug, thiserror::Error)]
pub enum AnswerError {
    /// The one refusal of every link that does not verify.
    #[error("invalid offer link")]
    InvalidToken,
    #[error("the offer expired")]
    Expired,
    /// The offer was withdrawn or answered, or what an accept moves refused it.
    #[error("the offer cannot be answered")]
    Conflict,
    #[error("invalid answer")]
    Invalid(Vec<JobIssue>),
    #[error(transparent)]
    Database(#[from] DbError),
}

impl From<OfferError> for AnswerError {
    fn from(error: OfferError) -> Self {
        match error {
            OfferError::Database(error) => Self::Database(error),
            _ => Self::Conflict,
        }
    }
}

impl From<WorkflowError> for AnswerError {
    fn from(error: WorkflowError) -> Self {
        match error {
            WorkflowError::Db(error) => Self::Database(error),
            _ => Self::Conflict,
        }
    }
}

impl From<ApplicationError> for AnswerError {
    fn from(error: ApplicationError) -> Self {
        match error {
            ApplicationError::Database(error) => Self::Database(error),
            _ => Self::Conflict,
        }
    }
}

fn issue(pointer: &str, code: &'static str, message: &'static str) -> JobIssue {
    JobIssue {
        pointer: pointer.to_owned(),
        code,
        message,
    }
}

/// A verified link with the locks of an answer.
async fn open(
    pool: &PgPool,
    deps: &Deps<'_>,
    link: OfferLink,
) -> Result<(TenantTx, OfferContext), AnswerError> {
    let organization = access::organization_of(pool, link.offer_id)
        .await?
        .ok_or(AnswerError::InvalidToken)?;
    let scope = TenantScope::new(crate::ids::OrganizationId::from_uuid(organization));
    let mut tx = TenantTx::begin_guarded(pool, &scope, deps.lock_timeout).await?;
    let context = access::verify(&mut tx, &deps.keys, link, Purpose::Answer)
        .await?
        .ok_or(AnswerError::InvalidToken)?;
    Ok((tx, context))
}

/// The answered offer, read in the answer's own transaction, which then commits.
async fn finish(
    mut tx: TenantTx,
    deps: &Deps<'_>,
    link: OfferLink,
    now: Timestamp,
) -> Result<Current, AnswerError> {
    let context = access::verify(&mut tx, &deps.keys, link, Purpose::Read)
        .await?
        .filter(|context| context.readable_at(now))
        .ok_or(AnswerError::InvalidToken)?;
    let current = access::read(&mut tx, &context, now).await?;
    tx.commit().await?;
    Ok(current)
}

fn require_unexpired(context: &OfferContext, now: Timestamp) -> Result<(), AnswerError> {
    match context.row.expires_at {
        Some(at) if now < from_micros(at) => Ok(()),
        _ => Err(AnswerError::Expired),
    }
}

/// What the answer records about how its link reached the candidate (§7.16): the provenance of
/// the record and what authorized it.
async fn provenance(
    tx: &mut TenantTx,
    deps: &Deps<'_>,
    context: &OfferContext,
) -> Result<(String, AnswerProof), DbError> {
    let delivery = link_delivery(context);
    if delivery == LinkDelivery::Shared {
        let grant = repository::share_grant(tx, context.row.id)
            .await?
            .ok_or_else(|| DbError::Query("a shared offer has no share grant".into()))?;
        return Ok((
            format!("{SHARED_PROVENANCE}{grant}"),
            AnswerProof::StaffStatement,
        ));
    }
    Ok((
        contact_binding(deps.keys.digests, context.organization, &context.candidate),
        AnswerProof::EmailLink,
    ))
}

fn link_delivery(context: &OfferContext) -> LinkDelivery {
    context
        .row
        .link_delivery
        .as_deref()
        .and_then(LinkDelivery::parse)
        .unwrap_or(LinkDelivery::Email)
}

fn context<'a>(deps: &Deps<'a>, offer: &OfferContext, now: Timestamp) -> Context<'a> {
    Context {
        unit: offer.unit,
        actor: CreatedBy::Candidate(offer.candidate.id),
        keys: deps.keys.digests,
        trace_id: deps.trace_id.clone(),
        now,
    }
}

/// Tells the submitter and every approver.
async fn tell_staff(
    tx: &mut TenantTx,
    ctx: &Context<'_>,
    offer: &OfferContext,
    emails: &dyn OfferEmailQueue,
) -> Result<(), AnswerError> {
    let mut users: Vec<Uuid> = offer.row.approver_user_ids.clone();
    users.extend(
        offer
            .row
            .submitted_by
            .as_ref()
            .map(|by| by.0.user().as_uuid()),
    );
    users.sort_unstable();
    users.dedup();
    let id = JobOfferId::from_uuid(offer.row.id);
    for user in users {
        outbox::offer_answered(tx, ctx, id, UserId::from_uuid(user), emails).await?;
    }
    Ok(())
}

/// The accept retried byte for byte: the same answer, so nothing is written again.
async fn is_retry(
    tx: &mut TenantTx,
    offer: &OfferContext,
    signature: &Signature,
) -> Result<bool, DbError> {
    let Some(answer) = repository::answers(tx, &[offer.row.id]).await?.pop() else {
        return Ok(false);
    };
    let is_hex = |stored: &Option<Vec<u8>>, given: &str| {
        stored
            .as_deref()
            .is_some_and(|sha| hex::encode(sha) == given)
    };
    Ok(signature.agrees
        && answer.signature_name.as_deref() == Some(signature.signature_name.trim())
        && answer.signed_disclosure_version == i32::try_from(signature.disclosure_version).ok()
        && is_hex(&answer.signed_letter_sha256, &signature.letter_sha256)
        && is_hex(
            &answer.signed_disclosure_sha256,
            &signature.disclosure_sha256,
        ))
}

/// The refusal of an answer to an offer that takes none. Past the read window it says what the
/// read says, not that the offer was answered (§7.6). The locks of `open` are the last ones here.
fn closed(offer: &OfferContext, deps: &Deps<'_>) -> AnswerError {
    if offer.readable_at(deps.clock.now()) {
        AnswerError::Conflict
    } else {
        AnswerError::InvalidToken
    }
}

/// Accepts the offer of `link` (§7.7).
pub async fn accept(
    pool: &PgPool,
    deps: &Deps<'_>,
    link: OfferLink,
    signature: Signature,
) -> Result<Current, AnswerError> {
    let (mut tx, offer) = open(pool, deps, link).await?;
    let status = offer.row.status().map_err(AnswerError::Database)?;
    match status {
        OfferStatus::SentToCandidate => {}
        OfferStatus::Accepted if is_retry(&mut tx, &offer, &signature).await? => {
            let now = deps.clock.now();
            return finish(tx, deps, link, now).await;
        }
        _ => return Err(closed(&offer, deps)),
    }
    let application = ApplicationId::from_uuid(offer.row.application_id);
    let job_id = JobId::from_uuid(offer.row.job_id);
    // The rest of the locks of §7.7, so that the clock is read after the last one.
    openings::lock(&mut tx, offer.unit, job_id).await?;
    let hired = repository::hired_stage(&mut tx, offer.unit, job_id).await?;
    repo::applications::lock_target(&mut tx, offer.unit, hired).await?;
    let now = deps.clock.now();
    require_unexpired(&offer, now)?;

    let job = repo::jobs::get(&mut tx, offer.unit, job_id)
        .await?
        .ok_or(AnswerError::Conflict)?;
    let pack = CountryPackRegistry::for_country(job.content.location.country).id();
    let locale: NoticeLocale = offer.candidate.locale;
    let disclosure = current_disclosure(pack, locale)
        .ok_or_else(|| DbError::Query("a pack has no current disclosure".into()))?;

    let name = signature.signature_name.trim();
    let mut issues = Vec::new();
    if !SIGNATURE_NAME_CHARS.contains(&name.chars().count()) || name.chars().any(char::is_control) {
        issues.push(issue(
            "/signature_name",
            "offer.signature_name_length",
            "Type your full name, from 2 to 200 characters.",
        ));
    }
    if !signature.agrees {
        issues.push(issue(
            "/agree_to_electronic_signature",
            "offer.agreement_required",
            "Agree to sign electronically.",
        ));
    }
    if offer.row.letter_sha256.as_deref().map(hex::encode) != Some(signature.letter_sha256.clone())
    {
        issues.push(issue(
            "/letter_sha256",
            "offer.letter_not_current",
            "The offer changed. Read it again.",
        ));
    }
    if signature.disclosure_version != disclosure.version
        || signature.disclosure_sha256 != disclosure.sha256_hex()
    {
        issues.push(issue(
            "/disclosure_sha256",
            "offer.disclosure_not_current",
            "The disclosure changed. Read it again.",
        ));
    }
    if !issues.is_empty() {
        return Err(AnswerError::Invalid(issues));
    }
    let ctx = context(deps, &offer, now);
    if repository::application_stage_category(&mut tx, offer.unit, application).await? == "rejected"
    {
        return Err(AnswerError::Conflict);
    }

    let (provenance, proof) = provenance(&mut tx, deps, &offer).await?;
    let sha256 = <sha2::Sha256 as sha2::Digest>::digest(disclosure.text.as_bytes());
    let user_agent = signature
        .user_agent
        .map(|agent| agent.chars().take(MAX_USER_AGENT_CHARS).collect::<String>());
    let accepted = repository::accept(
        &mut tx,
        Accepted {
            offer: offer.row.id,
            signature_name: name,
            disclosure_pack: &pack.to_string(),
            disclosure_version: i32::try_from(disclosure.version)
                .map_err(|_| DbError::Query("disclosure version out of range".into()))?,
            disclosure_locale: locale.as_str(),
            disclosure_sha256: &sha256,
            ip: signature.ip.to_string(),
            user_agent: user_agent.as_deref(),
            provenance: &provenance,
            proof: proof.as_str(),
            at: now,
        },
    )
    .await?;
    if !accepted {
        return Err(AnswerError::Conflict);
    }

    // The offer is `accepted` by now, so it no longer holds the opening it fills.
    openings::fill(
        &mut tx,
        &workflow::Context {
            unit: offer.unit,
            by: ctx.actor,
            trace_id: ctx.trace_id.clone(),
            now,
            confirmed: None,
            indexing: deps.indexing.clone(),
        },
        job_id,
        JobOpeningId::from_uuid(offer.row.job_opening_id),
    )
    .await?;
    hire(&mut tx, deps, &offer, &provenance, hired, now).await?;

    let offer_id = JobOfferId::from_uuid(offer.row.id);
    deps.onboarding
        .launch(
            &mut tx,
            LaunchInput {
                unit: offer.unit,
                offer_id,
                candidate_id: offer.candidate.id,
                link_delivery: link_delivery(&offer),
                now,
            },
        )
        .await?;

    // A shared link does not show that the mailbox holder signed, so nothing is emailed.
    let skip = if offer.candidate.email.is_none() {
        Some(SkipReason::NoEmail)
    } else {
        is_shared_provenance(&provenance).then_some(SkipReason::SharedRecord)
    };
    let binding = contact_binding(deps.keys.digests, offer.organization, &offer.candidate);
    outbox::accepted_receipt(
        &mut tx,
        &ctx,
        offer_id,
        offer.row.link_version,
        &binding,
        skip,
        deps.emails,
    )
    .await?;
    tell_staff(&mut tx, &ctx, &offer, deps.emails).await?;
    record(
        &mut tx,
        &ctx,
        offer.candidate.id,
        AuditEvent::OfferAccepted {
            offer_id,
            link_version: offer.row.link_version,
            answer_proof: proof.as_str(),
        },
    )
    .await?;
    finish(tx, deps, link, now).await
}

/// Moves the application to `hired`, as any move does. One that is there already only gets a new
/// revision, so a move prepared before the accept is stale (§7.15).
async fn hire(
    tx: &mut TenantTx,
    deps: &Deps<'_>,
    offer: &OfferContext,
    provenance: &str,
    hired: Uuid,
    now: Timestamp,
) -> Result<(), AnswerError> {
    let application = ApplicationId::from_uuid(offer.row.application_id);
    let (stage, revision) = repository::application_position(tx, offer.unit, application).await?;
    if stage == hired {
        repository::bump_revision(tx, offer.unit, application).await?;
        return Ok(());
    }
    applications::move_stage(
        tx,
        offer.unit,
        Move {
            job: None,
            to_stage: PipelineStageId::from_uuid(hired),
            items: vec![MoveItem {
                application,
                from_stage: PipelineStageId::from_uuid(stage),
                expected_revision: revision,
            }],
            moved_by: CreatedBy::Candidate(offer.candidate.id).into(),
            trace_id: deps.trace_id.clone(),
            at: now,
            candidate_message_provenance: Some(provenance.to_owned()),
        },
        deps.stage_entry,
    )
    .await?;
    Ok(())
}

/// Declines the offer of `link`: nothing moves and nothing is filled.
pub async fn decline(
    pool: &PgPool,
    deps: &Deps<'_>,
    link: OfferLink,
    refusal: Refusal,
) -> Result<Current, AnswerError> {
    let (mut tx, offer) = open(pool, deps, link).await?;
    if offer.row.status().map_err(AnswerError::Database)? != OfferStatus::SentToCandidate {
        return Err(closed(&offer, deps));
    }
    // A decline takes no lock after those of `open`.
    let now = deps.clock.now();
    require_unexpired(&offer, now)?;
    let note = refusal
        .note
        .as_deref()
        .map(str::trim)
        .filter(|note| !note.is_empty());
    // PostgreSQL stores no NUL.
    if note.is_some_and(|note| note.chars().count() > MAX_NOTE_CHARS || note.contains('\0')) {
        return Err(AnswerError::Invalid(vec![issue(
            "/note",
            "offer.decline_note_length",
            "The note has at most 1,000 characters.",
        )]));
    }
    let (provenance, proof) = provenance(&mut tx, deps, &offer).await?;
    let declined = repository::decline(
        &mut tx,
        Declined {
            offer: offer.row.id,
            reason: refusal.reason.as_str(),
            note,
            provenance: &provenance,
            proof: proof.as_str(),
            at: now,
        },
    )
    .await?;
    if !declined {
        return Err(AnswerError::Conflict);
    }
    let ctx = context(deps, &offer, now);
    tell_staff(&mut tx, &ctx, &offer, deps.emails).await?;
    record(
        &mut tx,
        &ctx,
        offer.candidate.id,
        AuditEvent::OfferDeclined {
            offer_id: JobOfferId::from_uuid(offer.row.id),
            link_version: offer.row.link_version,
            answer_proof: proof.as_str(),
        },
    )
    .await?;
    finish(tx, deps, link, now).await
}
