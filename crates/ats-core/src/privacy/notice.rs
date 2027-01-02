//! The privacy notice of a candidate whose data was not collected from them (consent and privacy
//! spec §7.12, ADR 0010 §7), for the email channel.
//!
//! Creating a candidate with an email stores a delivery **attempt** (an ID, the keyed digest of
//! the email it is for, and the API's configured public origin when present). The notice reads
//! `pending` until the provider accepts it. A candidate with no
//! email reads `undelivered`, with its reason. The state changes in one of three ways, each in
//! the transaction of the write that causes it and under the candidate's lock:
//!
//! - [`NoticeState::on_created`] when the candidate is created;
//! - [`NoticeState::after_change`] when a write changes the candidate's email;
//! - [`record`] when staff record that the notice was given outside Veytor.
//!
//! The email itself is sent after the commit by [`dispatch`], which takes an exclusive **claim**
//! of the attempt before it calls the provider, so the task that the write queues and the daily
//! [`sweep`] never both send one attempt. Only the provider's acceptance of the attempt that is
//! still current sets `sent` and binds the covered address; a late completion after a correction,
//! a staff record or an erasure writes nothing.
//!
//! An uncertain outcome (the provider's reply was lost) is `ambiguous`: the notice is never sent
//! again by itself, and staff give it another way. No state here holds an address, only keyed
//! digests, and none is returned by a route or written to a log or an audit row.

use std::sync::Arc;

use jiff::{SignedDuration, Timestamp};
use sqlx::PgPool;
use uuid::Uuid;

use crate::ai::Clock;
use crate::candidates::identity::{Digest, DigestKeys, ProofKind};
use crate::candidates::{effective_profile, retention_days};
use crate::config::parse_origin;
use crate::country_packs::{CountryCode, NoticeKind, NoticeLocale, NoticeValues};
use crate::db::DbError;
use crate::email::{EmailError, EmailSender, IdempotencyKey, Mailbox, OutboundEmail};
use crate::ids::{BusinessUnitId, CandidateId, OrganizationId};
use crate::portal::emails::{self, PortalEmail, PortalEmailKind};
use crate::portal::links;
use crate::portal::{message_domain, open_path, portal_path};
use crate::privacy::audit::{
    Actor, AuditEvent, ContactKey, LinkReason, NewAuditEntry, ReceivedVia, Subject, TraceId,
    Undelivered,
};
use crate::repo;
use crate::tenancy::{TenantScope, TenantTx};

/// The notice is owed within 30 days of the candidate's creation.
pub const LEGAL_DEADLINE: SignedDuration = SignedDuration::from_hours(30 * 24);

/// A claim that is older than this and has no outcome belongs to a dispatcher that stopped
/// between its claim and its outcome. Whether the provider was called is unknown.
pub const STALE_CLAIM: SignedDuration = SignedDuration::from_hours(1);

/// How many pending notices one sweep of one organization works on.
const SWEEP_BATCH: i64 = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoticeStatus {
    /// An email attempt not yet accepted by the provider, or a notice reopened by a correction.
    Pending,
    Sent,
    /// A send that may or may not have reached the person: staff give the notice another way.
    Ambiguous,
    Undelivered,
    /// Staff recorded that the notice was given outside Veytor.
    Recorded,
}

impl NoticeStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Sent => "sent",
            Self::Ambiguous => "ambiguous",
            Self::Undelivered => "undelivered",
            Self::Recorded => "recorded",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        [
            Self::Pending,
            Self::Sent,
            Self::Ambiguous,
            Self::Undelivered,
            Self::Recorded,
        ]
        .into_iter()
        .find(|status| status.as_str() == value)
    }

    /// Whether the person is still owed the notice.
    pub fn is_owed(self) -> bool {
        matches!(self, Self::Pending | Self::Ambiguous | Self::Undelivered)
    }
}

/// The closed reason or channel behind a status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoticeOutcome {
    Email,
    Phone,
    NoAddress,
    ChannelUnavailable,
    InPerson,
    PhoneCall,
    Letter,
    Other,
}

impl NoticeOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Email => "email",
            Self::Phone => "phone",
            Self::NoAddress => "no_address",
            Self::ChannelUnavailable => "channel_unavailable",
            Self::InPerson => "in_person",
            Self::PhoneCall => "phone_call",
            Self::Letter => "letter",
            Self::Other => "other",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        [
            Self::Email,
            Self::Phone,
            Self::NoAddress,
            Self::ChannelUnavailable,
            Self::InPerson,
            Self::PhoneCall,
            Self::Letter,
            Self::Other,
        ]
        .into_iter()
        .find(|outcome| outcome.as_str() == value)
    }

    fn undelivered(reason: Undelivered) -> Self {
        match reason {
            Undelivered::NoAddress => Self::NoAddress,
            Undelivered::ChannelUnavailable => Self::ChannelUnavailable,
        }
    }

    fn received(via: ReceivedVia) -> Self {
        match via {
            ReceivedVia::InPerson => Self::InPerson,
            ReceivedVia::PhoneCall => Self::PhoneCall,
            ReceivedVia::Letter => Self::Letter,
            ReceivedVia::Other => Self::Other,
        }
    }
}

/// The email delivery attempt of the notice and the email it is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attempt {
    pub id: Uuid,
    pub digest: Digest,
    /// Canonical origin of the creating API or the deployment-wide migration recovery origin.
    pub origin: Option<String>,
}

/// The exclusive claim of an attempt, committed before the provider is called.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Claim {
    pub id: Uuid,
    pub at: Timestamp,
}

/// What the candidate's phone offers the notice (ADR 0010 section 7): no phone, a phone with no
/// messaging channel for the organization (`channel_unavailable`), or a phone the code channel
/// can reach, which gets a `privacy_notices` row of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhoneChannel {
    None,
    Unavailable,
    Configured,
}

impl From<bool> for PhoneChannel {
    /// A phone that exists, on an installation whose channel the caller did not ask about.
    fn from(has_phone: bool) -> Self {
        if has_phone {
            Self::Unavailable
        } else {
            Self::None
        }
    }
}

/// What a state change asks of its caller, after the transaction commits or as an audit row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    /// Open a `privacy_notices` row for the candidate's current phone.
    PhoneNotice,
    /// A correction of the covered address reopened a `sent` notice.
    Reopened(ContactKey),
    /// The notice reached nobody: no email, and the phone has no channel.
    Undelivered(Undelivered),
    /// Send this attempt after the commit.
    Dispatch(Uuid),
}

/// The notice columns of one candidate. Default state for a candidate whose data was collected
/// from them and who was never owed a notice.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NoticeState {
    pub status: Option<NoticeStatus>,
    pub outcome: Option<NoticeOutcome>,
    /// The legal deadline: creation plus 30 days. Nothing ever moves it.
    pub due_at: Option<Timestamp>,
    pub at: Option<Timestamp>,
    /// The covered address of a `sent` notice: its kind and the keyed digest of the address.
    pub address: Option<(String, Digest)>,
    pub reopened_at: Option<Timestamp>,
    pub attempt: Option<Attempt>,
    pub claim: Option<Claim>,
    /// Set only by the upgrade for a legacy send with no verifiable address.
    pub legacy_redelivery: bool,
}

impl NoticeState {
    /// The notice of a candidate created at `now` (staff, API key, or import). With an email, a
    /// new attempt; without, the undelivered outcome.
    pub fn on_created(
        now: Timestamp,
        email: Option<Digest>,
        has_phone: impl Into<PhoneChannel>,
        attempt_id: Uuid,
    ) -> (Self, Vec<Effect>) {
        let has_phone = has_phone.into();
        let base = Self {
            due_at: now.checked_add(LEGAL_DEADLINE).ok(),
            ..Self::default()
        };
        base.deliver(email, has_phone, attempt_id)
    }

    /// The state after a write changed the candidate's email from `old_email` to `new_email`
    /// (the same digest when it did not change), with `has_phone` the phone the candidate holds
    /// after the write.
    pub fn after_change(
        &self,
        now: Timestamp,
        old_email: Option<&Digest>,
        new_email: Option<&Digest>,
        has_phone: impl Into<PhoneChannel>,
        attempt_id: Uuid,
    ) -> (Self, Vec<Effect>) {
        let has_phone = has_phone.into();
        let unchanged = (self.clone(), Vec::new());
        let Some(status) = self.status else {
            return unchanged;
        };
        match status {
            // A correction of a notice staff recorded sends nothing.
            NoticeStatus::Recorded => unchanged,
            NoticeStatus::Sent => {
                let covered = matches!(
                    &self.address,
                    Some((kind, digest)) if kind == "email" && Some(digest) == old_email
                );
                if !covered || old_email == new_email {
                    return unchanged;
                }
                // The person was owed the notice at the address that changed: it is given again to
                // the current keys, and the original deadline stands.
                let reopened = Self {
                    status: Some(NoticeStatus::Pending),
                    outcome: None,
                    at: None,
                    address: None,
                    reopened_at: Some(now),
                    attempt: None,
                    claim: None,
                    ..self.clone()
                };
                let (next, mut effects) =
                    reopened.deliver(new_email.copied(), has_phone, attempt_id);
                effects.insert(0, Effect::Reopened(ContactKey::Email));
                (next, effects)
            }
            NoticeStatus::Pending => match &self.attempt {
                // The target of the pending attempt changed or was removed: the attempt ends, and
                // the current channel is selected or the undelivered outcome written, in the same
                // transaction. A claimed attempt that completes later writes nothing.
                Some(attempt) if Some(&attempt.digest) != new_email => {
                    self.clone()
                        .deliver(new_email.copied(), has_phone, attempt_id)
                }
                Some(_) => unchanged,
                None if self.legacy_redelivery && old_email != new_email => {
                    self.clone()
                        .deliver(new_email.copied(), has_phone, attempt_id)
                }
                None if !self.legacy_redelivery && new_email.is_some() => {
                    self.clone()
                        .deliver(new_email.copied(), has_phone, attempt_id)
                }
                None => unchanged,
            },
            NoticeStatus::Ambiguous | NoticeStatus::Undelivered => match new_email {
                // An email added (or changed to another) while the notice is owed sends it by the
                // new channel.
                Some(_) if old_email != new_email => {
                    self.clone()
                        .deliver(new_email.copied(), has_phone, attempt_id)
                }
                Some(_) => unchanged,
                // Still no email: the reason follows the phone.
                None if status == NoticeStatus::Undelivered => {
                    self.clone().deliver(None, has_phone, attempt_id)
                }
                None => unchanged,
            },
        }
    }

    /// The state after a write changed the candidate's phone from `old_phone` to `new_phone`,
    /// with the email the candidate holds after the write. A `sent` notice whose covered address
    /// was the old phone is reopened and given again to the current keys, with the original
    /// deadline unchanged; a notice still owed by phone follows the number (its old row ends
    /// and the new number gets a row of its own, with a claim limit 30 days after the
    /// correction).
    pub fn after_phone_change(
        &self,
        now: Timestamp,
        old_phone: Option<&Digest>,
        new_phone: Option<&Digest>,
        email: Option<&Digest>,
        phone: impl Into<PhoneChannel>,
        attempt_id: Uuid,
    ) -> (Self, Vec<Effect>) {
        let phone = phone.into();
        let unchanged = (self.clone(), Vec::new());
        if old_phone == new_phone {
            return unchanged;
        }
        match self.status {
            Some(NoticeStatus::Sent) => {
                let covered = matches!(
                    &self.address,
                    Some((kind, digest)) if kind == "phone" && Some(digest) == old_phone
                );
                if !covered {
                    return unchanged;
                }
                let reopened = Self {
                    status: Some(NoticeStatus::Pending),
                    outcome: None,
                    at: None,
                    address: None,
                    reopened_at: Some(now),
                    attempt: None,
                    claim: None,
                    ..self.clone()
                };
                let (next, mut effects) = reopened.deliver(email.copied(), phone, attempt_id);
                effects.insert(0, Effect::Reopened(ContactKey::Phone));
                (next, effects)
            }
            Some(NoticeStatus::Pending | NoticeStatus::Ambiguous)
                if self.outcome == Some(NoticeOutcome::Phone) =>
            {
                self.clone().deliver(email.copied(), phone, attempt_id)
            }
            _ => unchanged,
        }
    }

    /// Delivers to `email` by a new attempt, or settles on the undelivered outcome. Keeps the
    /// deadline and the reopening marker (cleared when nothing is left to send).
    fn deliver(
        mut self,
        email: Option<Digest>,
        has_phone: PhoneChannel,
        attempt_id: Uuid,
    ) -> (Self, Vec<Effect>) {
        self.claim = None;
        self.legacy_redelivery = false;
        match email {
            Some(digest) => {
                self.status = Some(NoticeStatus::Pending);
                self.outcome = None;
                self.at = None;
                self.address = None;
                self.attempt = Some(Attempt {
                    id: attempt_id,
                    digest,
                    origin: None,
                });
                (self, vec![Effect::Dispatch(attempt_id)])
            }
            None if has_phone == PhoneChannel::Configured => {
                // The notice goes by the phone, through the code channel, on a row of its own.
                // Its legal deadline stays `due_at`; the row has its claim limit.
                self.status = Some(NoticeStatus::Pending);
                self.outcome = Some(NoticeOutcome::Phone);
                self.at = None;
                self.address = None;
                self.attempt = None;
                (self, vec![Effect::PhoneNotice])
            }
            None => {
                let reason = if has_phone == PhoneChannel::Unavailable {
                    Undelivered::ChannelUnavailable
                } else {
                    Undelivered::NoAddress
                };
                let same = self.status == Some(NoticeStatus::Undelivered)
                    && self.outcome == Some(NoticeOutcome::undelivered(reason));
                self.status = Some(NoticeStatus::Undelivered);
                self.outcome = Some(NoticeOutcome::undelivered(reason));
                self.at = None;
                self.address = None;
                self.attempt = None;
                self.reopened_at = None;
                let effects = if same {
                    Vec::new()
                } else {
                    vec![Effect::Undelivered(reason)]
                };
                (self, effects)
            }
        }
    }

    /// Whether the person is still owed the notice and its legal deadline has come: the flag of
    /// the candidate page and the list. It reads the original deadline for every still-owed
    /// notice (a failed first delivery included), never a replacement's window.
    pub fn is_overdue(&self, now: Timestamp) -> bool {
        self.status.is_some_and(NoticeStatus::is_owed) && self.due_at.is_some_and(|due| due <= now)
    }
}

/// What a candidate's record shows of its notice: the status, its closed reason, and the dates.
/// Never an address, a digest or an attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PublicNotice {
    pub status: NoticeStatus,
    pub outcome: Option<NoticeOutcome>,
    /// The legal deadline: creation plus 30 days, whatever a correction did since.
    pub due_at: Option<Timestamp>,
    /// When the notice was sent, or the date staff recorded that it was given.
    pub at: Option<Timestamp>,
}

impl PublicNotice {
    /// Whether the person is still owed the notice and the legal deadline has come.
    pub fn is_overdue(&self, now: Timestamp) -> bool {
        self.status.is_owed() && self.due_at.is_some_and(|due| due <= now)
    }
}

/// Who writes the audit rows of a change, and under which trace.
#[derive(Debug, Clone)]
pub struct AuditContext {
    pub actor: Actor,
    pub trace_id: Option<TraceId>,
}

/// Records a notice outcome without persisting the destination or message.
pub async fn audit(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    context: &AuditContext,
    event: AuditEvent,
    now: Timestamp,
) -> Result<(), DbError> {
    repo::audit_logs::append(
        tx,
        &NewAuditEntry {
            business_unit_id: Some(unit),
            actor: context.actor,
            subject: Subject::Candidate(candidate),
            event,
            trace_id: context.trace_id.clone(),
            occurred_at: now,
        },
    )
    .await?;
    Ok(())
}

/// Builds the informational notice for a changed contact key. The only link is the
/// public privacy page. It carries no sign-in credential or contact key value.
pub fn key_change_email(
    key: ContactKey,
    to: &str,
    locale: NoticeLocale,
    origin: &str,
    organization_slug: &str,
    organization_name: &str,
) -> Result<OutboundEmail, EmailError> {
    let url = format!(
        "{}{}",
        origin.trim_end_matches('/'),
        portal_path(organization_slug)
    );
    let template = match (locale, key) {
        (NoticeLocale::EnUs, ContactKey::Email) => {
            include_str!("../country_packs/generic/emails/key_changed_email.en-US.txt")
        }
        (NoticeLocale::EnUs, ContactKey::Phone) => {
            include_str!("../country_packs/generic/emails/key_changed_phone.en-US.txt")
        }
        (NoticeLocale::PtBr, ContactKey::Email) => {
            include_str!("../country_packs/generic/emails/key_changed_email.pt-BR.txt")
        }
        (NoticeLocale::PtBr, ContactKey::Phone) => {
            include_str!("../country_packs/generic/emails/key_changed_phone.pt-BR.txt")
        }
    };
    let (subject, body) = template
        .split_once('\n')
        .expect("key change email has a subject");
    OutboundEmail::new(
        vec![Mailbox::new(to)?],
        subject,
        body.trim()
            .replace("{link}", &url)
            .replace("{organization}", organization_name),
        IdempotencyKey::new(&format!("key_changed.{}", Uuid::new_v4()))?,
    )
}

fn email_digest(
    keys: &DigestKeys,
    organization: OrganizationId,
    email: Option<&str>,
) -> Option<Digest> {
    email.map(|email| keys.proof_key_digest(organization, ProofKind::Email, email))
}

async fn write(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    state: &NoticeState,
    effects: &[Effect],
    context: &AuditContext,
    now: Timestamp,
) -> Result<(), DbError> {
    repo::privacy_notice::put(tx, unit, candidate, state).await?;
    // An open phone row exists only while the notice is `pending` by phone: any other state ends
    // it, and a new phone notice replaces the row of the number it no longer covers.
    if effects.contains(&Effect::PhoneNotice) {
        crate::identity::notice::ensure_row(tx, unit, candidate, now).await?;
    } else if !(state.status == Some(NoticeStatus::Pending)
        && state.outcome == Some(NoticeOutcome::Phone))
    {
        crate::identity::notice::cancel_open(tx, unit, candidate).await?;
    }
    for effect in effects {
        let event = match effect {
            Effect::PhoneNotice => continue,
            Effect::Reopened(address) => AuditEvent::PrivacyNoticeReopened { address: *address },
            Effect::Undelivered(outcome) => {
                AuditEvent::PrivacyNoticeUndelivered { outcome: *outcome }
            }
            Effect::Dispatch(_) => continue,
        };
        audit(tx, unit, candidate, context, event, now).await?;
    }
    Ok(())
}

/// Gives a candidate that was just created in `tx` its notice state. Returns the attempt to send
/// after the commit, if any.
#[allow(clippy::too_many_arguments)]
pub async fn on_created(
    tx: &mut TenantTx,
    keys: &DigestKeys,
    unit: BusinessUnitId,
    candidate: CandidateId,
    email: Option<&str>,
    has_phone: impl Into<PhoneChannel>,
    public_origin: Option<&str>,
    context: &AuditContext,
    now: Timestamp,
) -> Result<Option<Uuid>, DbError> {
    let digest = email_digest(keys, tx.organization_id(), email);
    let (mut state, effects) = NoticeState::on_created(now, digest, has_phone, Uuid::new_v4());
    let attempt = bind_origin(&mut state, &effects, public_origin);
    write(tx, unit, candidate, &state, &effects, context, now).await?;
    Ok(attempt)
}

/// Applies a write that changed the candidate's email, in the write's transaction and under the
/// candidate's lock. Returns the attempt to send after the commit, if any.
#[allow(clippy::too_many_arguments)]
pub async fn after_change(
    tx: &mut TenantTx,
    keys: &DigestKeys,
    unit: BusinessUnitId,
    candidate: CandidateId,
    old_email: Option<&str>,
    new_email: Option<&str>,
    has_phone: impl Into<PhoneChannel>,
    public_origin: Option<&str>,
    context: &AuditContext,
    now: Timestamp,
) -> Result<Option<Uuid>, DbError> {
    let Some(current) = repo::privacy_notice::get(tx, unit, candidate).await? else {
        return Ok(None);
    };
    let organization = tx.organization_id();
    let (mut state, effects) = current.after_change(
        now,
        email_digest(keys, organization, old_email).as_ref(),
        email_digest(keys, organization, new_email).as_ref(),
        has_phone,
        Uuid::new_v4(),
    );
    if state == current {
        return Ok(None);
    }
    let attempt = bind_origin(&mut state, &effects, public_origin);
    write(tx, unit, candidate, &state, &effects, context, now).await?;
    Ok(attempt)
}

/// Applies a write that changed the candidate's phone, in the write's transaction and under the
/// candidate's lock (and the number lock). Returns the email attempt to send after the commit,
/// if the reopened notice goes to an email.
#[allow(clippy::too_many_arguments)]
pub async fn after_phone_change(
    tx: &mut TenantTx,
    keys: &DigestKeys,
    unit: BusinessUnitId,
    candidate: CandidateId,
    old_phone: Option<&str>,
    new_phone: Option<&str>,
    email: Option<&str>,
    phone: impl Into<PhoneChannel>,
    public_origin: Option<&str>,
    context: &AuditContext,
    now: Timestamp,
) -> Result<Option<Uuid>, DbError> {
    let Some(current) = repo::privacy_notice::get(tx, unit, candidate).await? else {
        return Ok(None);
    };
    let organization = tx.organization_id();
    let phone_digest = |phone: Option<&str>| {
        phone.map(|phone| keys.proof_key_digest(organization, ProofKind::Phone, phone))
    };
    let (mut state, effects) = current.after_phone_change(
        now,
        phone_digest(old_phone).as_ref(),
        phone_digest(new_phone).as_ref(),
        email_digest(keys, organization, email).as_ref(),
        phone,
        Uuid::new_v4(),
    );
    if state == current && !effects.contains(&Effect::PhoneNotice) {
        // The number moved but the notice is not owed by phone: the old row, if any, still ends.
        crate::identity::notice::cancel_open(tx, unit, candidate).await?;
        return Ok(None);
    }
    let attempt = bind_origin(&mut state, &effects, public_origin);
    write(tx, unit, candidate, &state, &effects, context, now).await?;
    Ok(attempt)
}

fn bind_origin(
    state: &mut NoticeState,
    effects: &[Effect],
    public_origin: Option<&str>,
) -> Option<Uuid> {
    let attempt = state.attempt.as_mut()?;
    if !effects.contains(&Effect::Dispatch(attempt.id)) {
        return None;
    }
    let origin = parse_origin(public_origin?, "PUBLIC_ORIGIN").ok()?;
    attempt.origin = Some(origin);
    Some(attempt.id)
}

/// Why a notice could not be recorded.
#[derive(Debug, thiserror::Error)]
pub enum RecordError {
    /// The notice was already `sent` or `recorded`: `409`.
    #[error("the privacy notice was already given")]
    AlreadyGiven,
    /// The candidate was never owed a notice (their data was collected from them).
    #[error("no privacy notice is owed")]
    NotOwed,
    #[error(transparent)]
    Database(#[from] DbError),
}

/// Records that staff gave the notice outside Veytor, on `given_on`. Under the candidate's lock.
/// A notice that is `sent` or already `recorded` is [`RecordError::AlreadyGiven`].
#[expect(clippy::too_many_arguments)]
pub async fn record(
    tx: &mut TenantTx,
    unit: BusinessUnitId,
    candidate: CandidateId,
    received_via: ReceivedVia,
    given_on: Timestamp,
    context: &AuditContext,
    now: Timestamp,
    stages: &dyn crate::pipeline::automations::StageEntryDispatch,
) -> Result<NoticeState, RecordError> {
    let current = repo::privacy_notice::get(tx, unit, candidate)
        .await?
        .ok_or(RecordError::NotOwed)?;
    match current.status {
        None => return Err(RecordError::NotOwed),
        Some(NoticeStatus::Sent | NoticeStatus::Recorded) => return Err(RecordError::AlreadyGiven),
        Some(_) => {}
    }
    let recorded = NoticeState {
        status: Some(NoticeStatus::Recorded),
        outcome: Some(NoticeOutcome::received(received_via)),
        at: Some(given_on),
        address: None,
        reopened_at: None,
        attempt: None,
        claim: None,
        legacy_redelivery: false,
        ..current
    };
    repo::privacy_notice::put(tx, unit, candidate, &recorded).await?;
    repo::outreach::notice::record_other(tx, unit, candidate, given_on, None, stages).await?;
    audit(
        tx,
        unit,
        candidate,
        context,
        AuditEvent::PrivacyNoticeRecorded { received_via },
        now,
    )
    .await?;
    Ok(recorded)
}

/// What the dispatch of one attempt did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dispatched {
    /// The provider accepted the attempt and the notice is `sent`.
    Sent,
    /// The provider failed in a way that proves nothing was sent: the attempt stays `pending`, and
    /// the next sweep sends it again.
    Retry,
    /// The outcome is unknown: the notice is `ambiguous`.
    Uncertain,
    /// Nothing to send, or it was not this dispatcher's to send: the candidate is gone or
    /// anonymized, the attempt is no longer the current one, or another dispatcher holds its
    /// claim. No provider call was made.
    Skipped,
    /// The provider accepted the attempt but it is no longer the current one (a correction, a
    /// staff record or an erasure came first). Nothing is written.
    Late,
}

/// Dispatches candidate notices through a configured email sender.
#[derive(Clone)]
pub struct Dispatcher {
    pub pool: PgPool,
    pub keys: DigestKeys,
    pub sender: Arc<dyn EmailSender>,
    pub clock: Arc<dyn Clock>,
    /// This dispatcher's canonical `PUBLIC_ORIGIN`.
    pub public_origin: String,
    /// Additional canonical origins explicitly permitted for this shared queue.
    pub trusted_origins: Vec<String>,
    /// The deployment-wide canonical origin assigned to migration-only redelivery attempts.
    pub recovery_origin: Option<String>,
}

/// The data of one email, read under the candidate's lock when the attempt is claimed.
struct Prepared {
    version: i32,
    claim_id: Uuid,
    link: links::CandidateLink,
    to: String,
    locale: crate::country_packs::NoticeLocale,
    organization_slug: String,
    origin: String,
    organization_name: String,
    business_unit_name: String,
    notice: String,
    attempt: Uuid,
    digest: Digest,
}

impl Prepared {
    fn email(&self) -> Result<OutboundEmail, EmailError> {
        let prepared = self;
        let url = prepared
            .link
            .token
            .link(&prepared.origin, &open_path(&prepared.organization_slug));
        emails::build_for_attempt(
            &PortalEmail {
                kind: PortalEmailKind::PrivacyNotice,
                link_id: prepared.link.link_id,
                to: &prepared.to,
                locale: prepared.locale,
                organization_name: &prepared.organization_name,
                business_unit_name: &prepared.business_unit_name,
                link: &url,
                expires_at: prepared.link.expires_at,
                notice: Some(&prepared.notice),
                message_id: &prepared.link.message_id,
            },
            prepared.attempt,
        )
    }
}

impl Dispatcher {
    fn allowed_origins(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.public_origin.as_str())
            .chain(self.trusted_origins.iter().map(String::as_str))
    }

    fn validated_recovery_origin(&self) -> Option<&str> {
        self.recovery_origin.as_deref().filter(|origin| {
            self.allowed_origins().any(|allowed| allowed == *origin)
                && parse_origin(origin, "PRIVACY_NOTICE_RECOVERY_ORIGIN")
                    .is_ok_and(|canonical| canonical == *origin)
        })
    }

    /// Sends the current attempt of a candidate's notice, or the attempt `expected` names.
    ///
    /// 1. In one transaction under the candidate's lock, a **final check** (the candidate is not
    ///    anonymized, the notice is `pending`, nobody holds the claim, the attempt is the
    ///    expected one, and the digest of the current email is the attempt's) and the **claim**.
    ///    The attempt must also name an origin this deployment trusts. The link of the email
    ///    is stored in the same transaction.
    /// 2. The provider is called outside any transaction.
    /// 3. In a second transaction under the lock, the outcome is written only while the claim is
    ///    still this dispatcher's.
    pub async fn dispatch(
        &self,
        organization: OrganizationId,
        unit: BusinessUnitId,
        candidate: CandidateId,
        expected: Option<Uuid>,
        trace_id: Option<TraceId>,
    ) -> Result<Dispatched, DbError> {
        let Some(prepared) = self.claim(organization, unit, candidate, expected).await? else {
            return Ok(Dispatched::Skipped);
        };
        let sent = match prepared.email() {
            Ok(message) => self.sender.send(message).await.map(|_| ()),
            Err(err) => Err(err),
        };
        self.settle(organization, unit, candidate, &prepared, sent, trace_id)
            .await
    }

    async fn claim(
        &self,
        organization: OrganizationId,
        unit: BusinessUnitId,
        candidate: CandidateId,
        expected: Option<Uuid>,
    ) -> Result<Option<Prepared>, DbError> {
        let now = self.clock.now();
        let mut tx =
            TenantTx::begin_read_committed(&self.pool, &TenantScope::new(organization)).await?;
        let Some(stored) = repo::candidates::get_for_update(&mut tx, unit, candidate).await? else {
            return Ok(None);
        };
        let Some(fields) = stored.fields() else {
            return Ok(None);
        };
        let Some(mut state) = repo::privacy_notice::get(&mut tx, unit, candidate).await? else {
            return Ok(None);
        };
        if state.status != Some(NoticeStatus::Pending) || state.claim.is_some() {
            return Ok(None);
        }
        let current = email_digest(&self.keys, organization, fields.email.as_deref());
        if state.legacy_redelivery && expected.is_none() {
            let (Some(digest), Some(origin)) = (current, self.validated_recovery_origin()) else {
                return Ok(None);
            };
            state.attempt = Some(Attempt {
                id: Uuid::new_v4(),
                digest,
                origin: Some(origin.to_owned()),
            });
            state.legacy_redelivery = false;
        }
        let Some(attempt) = state.attempt.as_ref() else {
            return Ok(None);
        };
        let Some(origin) = attempt.origin.as_deref().filter(|origin| {
            self.allowed_origins().any(|allowed| allowed == *origin)
                && parse_origin(origin, "PUBLIC_ORIGIN").is_ok_and(|canonical| canonical == *origin)
        }) else {
            return Ok(None);
        };
        let origin = origin.to_owned();
        let attempt_id = attempt.id;
        let digest = attempt.digest;
        if expected.is_some_and(|expected| expected != attempt_id) || current != Some(digest) {
            return Ok(None);
        }

        let claim_id = Uuid::new_v4();
        state.claim = Some(Claim {
            id: claim_id,
            at: now,
        });
        repo::privacy_notice::put(&mut tx, unit, candidate, &state).await?;

        let message_id = format!("{}@{}", attempt_id.simple(), message_domain(&origin));
        let prepared = self
            .prepare_email(
                &mut tx, stored, origin, claim_id, attempt_id, digest, message_id, now,
            )
            .await?;
        tx.commit().await?;
        Ok(Some(prepared))
    }

    pub(crate) async fn backstop_email(
        &self,
        tx: &mut TenantTx,
        stored: repo::candidates::Candidate,
        send: Uuid,
        message_id: String,
    ) -> Result<(OutboundEmail, i32), DbError> {
        let email = stored.email.as_ref().ok_or(sqlx::Error::RowNotFound)?;
        let digest = self
            .keys
            .proof_key_digest(tx.organization_id(), ProofKind::Email, email);
        let prepared = self
            .prepare_email(
                tx,
                stored,
                self.public_origin.clone(),
                send,
                send,
                digest,
                message_id,
                self.clock.now(),
            )
            .await?;
        let message = prepared
            .email()
            .map_err(|_| DbError::Query("invalid notice email".into()))?;
        Ok((message, prepared.version))
    }

    #[allow(clippy::too_many_arguments)]
    async fn prepare_email(
        &self,
        tx: &mut TenantTx,
        stored: repo::candidates::Candidate,
        origin: String,
        claim_id: Uuid,
        attempt_id: Uuid,
        digest: Digest,
        message_id: String,
        now: Timestamp,
    ) -> Result<Prepared, DbError> {
        let unit = stored.business_unit_id;
        let candidate = stored.id;
        let fields = stored.fields().ok_or(sqlx::Error::RowNotFound)?;
        let to = fields.email.clone().ok_or(sqlx::Error::RowNotFound)?;
        let organization_row = repo::organizations::current(tx)
            .await?
            .ok_or_else(|| DbError::Query("the organization is gone".into()))?;
        let controller = repo::business_units::get(tx, unit)
            .await?
            .ok_or_else(|| DbError::Query("the business unit is gone".into()))?;
        let unit_country = CountryCode::parse(&controller.country_code).ok_or_else(|| {
            DbError::Query("a business unit holds an unknown country code".into())
        })?;
        let profile = effective_profile(unit_country, fields.country);
        let portal_url = format!("{}{}", origin, portal_path(&organization_row.slug));
        let template = profile.notices.get(NoticeKind::Privacy, fields.locale);
        let version = i32::try_from(template.version())
            .map_err(|_| DbError::Query("invalid notice version".into()))?;
        let notice = template.render(&NoticeValues {
            organization_name: organization_row.name.clone(),
            business_unit_name: controller.name.clone(),
            privacy_contact: controller
                .privacy_contact_email
                .clone()
                .unwrap_or_else(|| portal_url.clone()),
            retention_days: retention_days(&profile, controller.retention_days),
            portal_url,
        });
        let link = links::create_notice_link(tx, &self.keys, unit, candidate, &to, now, message_id)
            .await?;
        Ok(Prepared {
            version,
            claim_id,
            link,
            to,
            locale: fields.locale,
            organization_slug: organization_row.slug,
            origin,
            organization_name: organization_row.name,
            business_unit_name: controller.name,
            notice,
            attempt: attempt_id,
            digest,
        })
    }

    async fn settle(
        &self,
        organization: OrganizationId,
        unit: BusinessUnitId,
        candidate: CandidateId,
        prepared: &Prepared,
        sent: Result<(), EmailError>,
        trace_id: Option<TraceId>,
    ) -> Result<Dispatched, DbError> {
        let now = self.clock.now();
        let mut tx =
            TenantTx::begin_read_committed(&self.pool, &TenantScope::new(organization)).await?;
        // Anonymized, or gone: nothing to write, and the erased candidate's notice columns are
        // already null.
        let Some(stored) = repo::candidates::get_for_update(&mut tx, unit, candidate).await? else {
            return Ok(Dispatched::Late);
        };
        let Some(fields) = stored.fields() else {
            return Ok(Dispatched::Late);
        };
        let Some(mut state) = repo::privacy_notice::get(&mut tx, unit, candidate).await? else {
            return Ok(Dispatched::Late);
        };
        let still_ours = state.status == Some(NoticeStatus::Pending)
            && state
                .claim
                .is_some_and(|claim| claim.id == prepared.claim_id)
            && state.attempt.as_ref().is_some_and(|attempt| {
                attempt.id == prepared.attempt && attempt.digest == prepared.digest
            });
        let audit_context = AuditContext {
            actor: Actor::System,
            trace_id,
        };
        let outcome = match sent {
            Ok(()) if still_ours => {
                // Only the acceptance of the attempt that is still current binds the address, and
                // only while the candidate still holds the email it went to.
                let current = email_digest(&self.keys, organization, fields.email.as_deref());
                if current.as_ref() != Some(&prepared.digest) {
                    return Ok(Dispatched::Late);
                }
                state = NoticeState {
                    status: Some(NoticeStatus::Sent),
                    outcome: Some(NoticeOutcome::Email),
                    at: Some(now),
                    address: Some(("email".to_owned(), prepared.digest)),
                    reopened_at: None,
                    attempt: None,
                    claim: None,
                    ..state
                };
                repo::privacy_notice::put(&mut tx, unit, candidate, &state).await?;
                audit(
                    &mut tx,
                    unit,
                    candidate,
                    &audit_context,
                    AuditEvent::PrivacyNoticeSent { channel: "email" },
                    now,
                )
                .await?;
                audit(
                    &mut tx,
                    unit,
                    candidate,
                    &audit_context,
                    AuditEvent::PortalLinkSent {
                        link_id: prepared.link.link_id,
                        reason: LinkReason::PrivacyNotice,
                    },
                    now,
                )
                .await?;
                Dispatched::Sent
            }
            Ok(()) => Dispatched::Late,
            // The provider's reply was lost or it failed on its side: the message may have been
            // accepted. It is never sent again by itself.
            Err(EmailError::Unavailable) if still_ours => {
                state.status = Some(NoticeStatus::Ambiguous);
                state.outcome = Some(NoticeOutcome::Email);
                state.claim = None;
                repo::privacy_notice::put(&mut tx, unit, candidate, &state).await?;
                audit(
                    &mut tx,
                    unit,
                    candidate,
                    &audit_context,
                    AuditEvent::PrivacyNoticeAmbiguous { channel: "email" },
                    now,
                )
                .await?;
                Dispatched::Uncertain
            }
            // The provider refused it, or it never left: nothing was sent, and the same attempt
            // goes again at the next sweep.
            Err(_) if still_ours => {
                repo::privacy_notice::release_rejected(&mut tx, unit, candidate).await?;
                Dispatched::Retry
            }
            Err(_) => Dispatched::Late,
        };
        tx.commit().await?;
        Ok(outcome)
    }
}

/// What one sweep of one organization did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SweepReport {
    pub sent: u64,
    pub retry: u64,
    pub uncertain: u64,
    pub skipped: u64,
    /// Claims that ended with no outcome and were marked `ambiguous`.
    pub abandoned: u64,
}

/// The daily notice sweep of one organization: every `pending` notice that nobody holds is
/// dispatched if its attempt has a trusted origin. A claim that has no
/// outcome after [`STALE_CLAIM`] is marked `ambiguous`: the provider may have been called.
pub async fn sweep(
    dispatcher: &Dispatcher,
    organization: OrganizationId,
) -> Result<SweepReport, DbError> {
    let now = dispatcher.clock.now();
    let scope = TenantScope::new(organization);
    let mut report = SweepReport::default();
    let abandoned_before = now
        .checked_sub(STALE_CLAIM)
        .unwrap_or(Timestamp::UNIX_EPOCH);
    let mut tx = TenantTx::begin(&dispatcher.pool, &scope).await?;
    let cutoff = repo::privacy_notice::sweep_cutoff(&mut tx).await?;
    let stale = repo::privacy_notice::stale_claims(&mut tx, abandoned_before, SWEEP_BATCH).await?;
    let origins: Vec<_> = dispatcher.allowed_origins().collect();
    let recover_legacy = dispatcher.validated_recovery_origin().is_some();
    if !recover_legacy && repo::privacy_notice::legacy_recovery_needed(&mut tx).await? {
        tracing::warn!(
            "legacy notice redelivery requires a valid, trusted PRIVACY_NOTICE_RECOVERY_ORIGIN"
        );
    }
    tx.commit().await?;
    for (unit, candidate) in stale {
        let mut tx = TenantTx::begin_read_committed(&dispatcher.pool, &scope).await?;
        let Some(stored) = repo::candidates::get_for_update(&mut tx, unit, candidate).await? else {
            continue;
        };
        if stored.is_anonymized() {
            continue;
        }
        let Some(mut state) = repo::privacy_notice::get(&mut tx, unit, candidate).await? else {
            continue;
        };
        // Re-read under the lock: it may have settled since the list was made.
        if state.status != Some(NoticeStatus::Pending)
            || !state
                .claim
                .is_some_and(|claim| claim.at <= abandoned_before)
        {
            continue;
        }
        state.status = Some(NoticeStatus::Ambiguous);
        state.outcome = Some(NoticeOutcome::Email);
        state.claim = None;
        repo::privacy_notice::put(&mut tx, unit, candidate, &state).await?;
        audit(
            &mut tx,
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
        tx.commit().await?;
        report.abandoned += 1;
    }
    // Rejections persist their new position and move behind untried notices even if the
    // current job is cancelled. Only rejections before this run's cutoff can be retried.
    let mut after = None;
    loop {
        let mut tx = TenantTx::begin(&dispatcher.pool, &scope).await?;
        let pending = repo::privacy_notice::pending(
            &mut tx,
            SWEEP_BATCH,
            &origins,
            recover_legacy,
            cutoff,
            after,
        )
        .await?;
        tx.commit().await?;
        let Some(last) = pending.last().copied() else {
            break;
        };
        after = Some(last);
        for item in pending {
            match dispatcher
                .dispatch(organization, item.unit, item.candidate, item.attempt, None)
                .await?
            {
                Dispatched::Sent => report.sent += 1,
                Dispatched::Retry => report.retry += 1,
                Dispatched::Uncertain => report.uncertain += 1,
                Dispatched::Skipped | Dispatched::Late => report.skipped += 1,
            }
        }
    }
    Ok(report)
}

#[cfg(test)]
mod tests;
