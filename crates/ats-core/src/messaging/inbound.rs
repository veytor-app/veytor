//! What an inbound message does (async screening spec §6, §7.6): one transaction finds the open
//! session of the sender, stores the message once, and moves the session. The rules themselves
//! are in [`super::session`].

use std::time::Duration;

use jiff::Timestamp;
use serde_json::Value;
use uuid::Uuid;

use super::ChannelKind;
use super::hash_key::HashKey;
use super::session::{
    self, Choice, Decision, Inbound, Prompt, PromptRef, Reply, SessionStatus, SessionView,
};
use super::tokens::PageTokenKey;
use crate::candidates::identity::normalize_phone;
use crate::country_packs::messaging::{MessageKind, fill};
use crate::country_packs::{
    CountryCode, CountryPack, CountryPackRegistry, NoticeKind, NoticeLocale, Purpose,
};
use crate::db::DbError;
use crate::ids::{BusinessUnitId, CandidateId, ChannelAccountId, ConsentId, JobId};
use crate::pipeline::applications::record_activity;
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject};
use crate::privacy::consents::{
    ConsentAction, ConsentRecord, ConsentSource, ConsentState, NoticeIdentity, next_occurred_at,
};
use crate::queue::{
    MessageDeliveryInput, MessageDeliveryQueue, ScreeningTurnInput, ScreeningTurnQueue,
};
use crate::repo::{self, messaging_sessions as sessions};
use crate::secret::Secret;
use crate::tenancy::TenantTx;

/// The account a message arrived on, taken from a verified webhook.
#[derive(Debug, Clone, Copy)]
pub struct Account {
    pub id: ChannelAccountId,
    /// `whatsapp` or `sms`.
    pub channel: ChannelKind,
}

/// What a message carries.
pub enum Content {
    Text(Secret<String>),
    Audio,
    /// An image, a reaction, a location: nothing the screening uses.
    Other,
}

/// One message as the adapter read it. It holds candidate data: no `Debug`.
pub struct InboundEvent {
    /// The sender's number.
    pub sender: Secret<String>,
    pub provider_message_id: Secret<String>,
    /// The provider's timestamp and its precision.
    pub received_at: Timestamp,
    pub precision: Duration,
    pub content: Content,
    /// The provider's ID of the message this one replies to.
    pub context_id: Option<Secret<String>>,
    /// The payload of the quick-reply button the candidate pressed.
    pub button_payload: Option<Secret<String>>,
}

/// The keys and queues the state machine needs.
pub struct Services<'a> {
    pub hash_key: &'a HashKey,
    pub delivery: &'a dyn MessageDeliveryQueue,
    pub turns: &'a dyn ScreeningTurnQueue,
    pub page_key: &'a PageTokenKey,
}

/// What happened to the message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Received {
    /// No open session holds the sender: nothing of the message is stored.
    NoSession,
    /// The provider delivered it before.
    Duplicate,
    Stored(Uuid),
}

/// A session with its locks held and what was read under them.
pub(super) struct Held {
    pub(super) unit: BusinessUnitId,
    pub(super) id: Uuid,
    pub(super) candidate: CandidateId,
    pub(super) anonymized: bool,
    pub(super) channel: ChannelKind,
    pub(super) status: SessionStatus,
    pub(super) locale: NoticeLocale,
    pub(super) turn: i32,
    pack: &'static dyn CountryPack,
    organization_name: String,
    pub(super) job_title: String,
    pub(super) questions: Vec<Value>,
    notices: Value,
    pub(super) prompts: Vec<sessions::OutboundRow>,
    pub(super) row: Flags,
}

/// What the session row says about its current turn.
#[derive(Clone, Copy)]
pub(super) struct Flags {
    pub(super) resume_pending: bool,
    follow_up_pending: bool,
    pub(super) reply_due_at: Option<Timestamp>,
}

impl Held {
    pub(super) fn pack(&self) -> &'static dyn CountryPack {
        self.pack
    }

    pub(super) fn current(&self) -> Option<&sessions::OutboundRow> {
        self.prompts.last()
    }

    fn openings(&self) -> impl Iterator<Item = &sessions::OutboundRow> {
        self.prompts.iter().filter(|row| row.role == "opening")
    }
}

fn invalid(what: &'static str) -> DbError {
    DbError::Query(format!("a screening session holds an unknown {what}").into())
}

fn timestamp(micros: Option<i64>) -> Option<Timestamp> {
    micros.and_then(|micros| Timestamp::from_microsecond(micros).ok())
}

fn is_sent(row: &sessions::OutboundRow) -> bool {
    matches!(row.delivery_status.as_str(), "sent" | "delivered" | "read")
}

/// Handles one inbound message in the caller's transaction, which the caller commits only on
/// success. `now` is the database clock.
///
/// Locks in the order candidate, job, application, session, then the number (for a grant) or the
/// address (for a stop) last (ADR 0018 A4).
pub async fn receive(
    tx: &mut TenantTx,
    services: &Services<'_>,
    account: Account,
    event: InboundEvent,
    now: Timestamp,
) -> Result<Received, DbError> {
    let Ok(sender) = normalize_phone(event.sender.expose(), None) else {
        return Ok(Received::NoSession);
    };
    let organization = tx.organization_id();
    let address_hash = services
        .hash_key
        .address_digest(organization, account.channel, &sender);
    let text = match &event.content {
        Content::Text(text) => Some(text.expose().as_str()),
        Content::Audio | Content::Other => None,
    };
    let Some(held) = lock(tx, account, &address_hash).await? else {
        // Nothing of an unknown sender's message is kept, but a stop request is honoured.
        if text.is_some_and(|text| is_stop(text, CountryPackRegistry::packs())) {
            sessions::lock_address(tx, &address_hash).await?;
            sessions::suppress(tx, account.channel, &address_hash, None, "keyword", now).await?;
        }
        return Ok(Received::NoSession);
    };

    let hash_of = |id: &str| {
        services
            .hash_key
            .message_id_digest(organization, account.channel, account.id, id)
    };
    let context = event.context_id.as_ref().map(|id| hash_of(id.expose()));
    let named = |row: &&sessions::OutboundRow| {
        context.is_some_and(|hash| row.provider_message_hash.as_deref() == Some(&hash[..]))
    };
    // A quick-reply button of an opening carries the choice and binds it to the session.
    let pressed = event
        .button_payload
        .as_ref()
        .filter(|_| account.channel == ChannelKind::Whatsapp)
        .and_then(|payload| services.page_key.verify_choice(held.id, payload.expose()));
    let opening_bound = pressed.is_some() || held.openings().any(|row| named(&row));
    let current_is_opening = held.current().is_some_and(|row| row.role == "opening");
    // Every opening asks the same choice, so a reply to an earlier one answers the current one.
    let prompt_context =
        if (opening_bound && current_is_opening) || held.current().filter(named).is_some() {
            Some(PromptRef::Current)
        } else {
            (pressed.is_some() || held.prompts.iter().any(|row| named(&row)))
                .then_some(PromptRef::Older)
        };
    let reply = text
        .map(|text| session::classify_reply(text, stop_keywords(std::slice::from_ref(&held.pack))));
    let reply = match pressed {
        Some(digit) if reply != Some(Reply::Stop) => Some(Reply::Choice(digit)),
        _ => reply,
    };
    let counted = sessions::counted(tx, held.unit, held.id, held.turn).await?;
    let view = SessionView {
        status: held.status,
        channel: held.channel,
        prompt: Prompt {
            first_claimed_at: held
                .current()
                .and_then(|row| timestamp(row.first_claimed_at_micros)),
            sent: held.current().is_some_and(is_sent),
        },
        opening_first_claimed_at: held
            .openings()
            .filter_map(|row| timestamp(row.first_claimed_at_micros))
            .min(),
        resume_pending: held.row.resume_pending,
        reply_due_at: held.row.reply_due_at,
        reprompts: u8::try_from(held.openings().count().saturating_sub(1)).unwrap_or(u8::MAX),
        counted: u8::try_from(counted).unwrap_or(u8::MAX),
    };
    let mut decision = session::decide(
        &view,
        &Inbound {
            reply,
            received_at: event.received_at,
            precision: event.precision,
            context: prompt_context,
            opening_bound,
        },
        now,
    );
    // A candidate with a scheduled erasure can grant nothing: the `1` moves nothing (spec §6.2).
    if matches!(decision, Decision::Choose(_))
        && reply == Some(Reply::Choice(session::Digit::One))
        && repo::privacy_requests::erasure_scheduled(tx, held.unit, held.candidate).await?
    {
        decision = Decision::Ignore { reprompt: false };
    }

    let message = Uuid::new_v4();
    let stored = stored_as(&held, decision, held.row.follow_up_pending);
    let inserted = sessions::insert_inbound(
        tx,
        held.unit,
        sessions::NewInbound {
            id: message,
            session: held.id,
            candidate: held.candidate,
            channel: held.channel,
            role: stored.role,
            turn: stored.turn,
            question_id: stored.question_id,
            content_kind: match event.content {
                Content::Audio => "audio",
                Content::Text(_) | Content::Other => "text",
            },
            body: match (pressed, decision) {
                (_, Decision::OverLimit) => None,
                (Some(session::Digit::One), Decision::Hold) => Some("1"),
                (Some(session::Digit::Two), Decision::Hold) => Some("2"),
                _ => text,
            },
            provider_message_hash: &hash_of(event.provider_message_id.expose()),
            received_at: event.received_at,
            counted: stored.counted,
            held: decision == Decision::Hold,
            now,
        },
    )
    .await?;
    if !inserted {
        return Ok(Received::Duplicate);
    }

    let mut progress = sessions::Progress {
        status: held.status.as_str(),
        turn: held.turn,
        ai_review: None,
        ai_review_refusal: None,
        current_question_index: None,
        resume_pending: held.row.resume_pending,
        last_inbound_at: event.received_at.min(now),
        ended_at: None,
    };
    match decision {
        Decision::OptOut => {
            opt_out(tx, services, &held, &address_hash, now).await?;
            progress.status = SessionStatus::OptedOut.as_str();
            progress.resume_pending = false;
            progress.ended_at = Some(now);
        }
        Decision::Ignore { reprompt: true } => {
            progress.turn += 1;
            let prompt = Uuid::new_v4();
            sessions::repeat_opening(tx, held.unit, held.id, prompt, progress.turn, now).await?;
            deliver(tx, services, prompt).await?;
        }
        Decision::Choose(choice) => {
            choose(tx, services, &held, choice, message, &mut progress, now).await?;
        }
        Decision::ResumeReply => {
            progress.resume_pending = false;
            enqueue_turn(tx, services, &held, message).await?;
        }
        Decision::Answer => enqueue_turn(tx, services, &held, message).await?,
        Decision::Ignore { reprompt: false }
        | Decision::Late
        | Decision::Hold
        | Decision::OverLimit => {}
    }
    let status_changed = progress.status != held.status.as_str();
    let to = progress.status;
    sessions::advance(tx, held.unit, held.id, progress).await?;
    if status_changed {
        audit(
            tx,
            &held,
            AuditEvent::ScreeningStatusChanged {
                session_id: held.id,
                from: held.status.as_str(),
                to,
                end_reason: None,
            },
            now,
        )
        .await?;
    }
    let candidate = repo::candidates::get_for_update(tx, held.unit, held.candidate)
        .await?
        .ok_or_else(|| invalid("candidate"))?;
    record_activity(tx, held.unit, &candidate, now)
        .await
        .map_err(|err| DbError::Query(Box::new(err)))?;
    Ok(Received::Stored(message))
}

/// Finds the open session of the address and takes its row locks; `None` when there is none,
/// also when it ended while the locks were awaited.
async fn lock(
    tx: &mut TenantTx,
    account: Account,
    address_hash: &[u8; 32],
) -> Result<Option<Held>, DbError> {
    let Some(subject) = sessions::open_session_of_address(tx, account.id, address_hash).await?
    else {
        return Ok(None);
    };
    let held = load(tx, &subject).await?;
    Ok(held.status.is_open().then_some(held))
}

/// Locks the candidate, the job, the application, and the session, in that order, and reads the
/// session in whatever status it is.
pub(super) async fn load(
    tx: &mut TenantTx,
    subject: &sessions::SessionSubject,
) -> Result<Held, DbError> {
    let unit = BusinessUnitId::from_uuid(subject.business_unit_id);
    let candidate = CandidateId::from_uuid(subject.candidate_id);
    let locked = repo::candidates::get_for_update(tx, unit, candidate)
        .await?
        .ok_or_else(|| invalid("candidate"))?;
    let job = repo::jobs::get_for_share(tx, unit, JobId::from_uuid(subject.job_id))
        .await?
        .ok_or_else(|| invalid("job"))?;
    sessions::lock_application(tx, unit, subject.application_id).await?;
    let row = sessions::lock_session(tx, unit, subject.id)
        .await?
        .ok_or_else(|| invalid("row"))?;
    let status = SessionStatus::parse(&row.status).ok_or_else(|| invalid("status"))?;
    let controller = repo::business_units::get(tx, unit)
        .await?
        .ok_or_else(|| invalid("business unit"))?;
    Ok(Held {
        unit,
        id: subject.id,
        candidate,
        anonymized: locked.anonymized_at.is_some(),
        channel: ChannelKind::parse(&row.channel).ok_or_else(|| invalid("channel"))?,
        status,
        locale: NoticeLocale::parse(&row.locale).ok_or_else(|| invalid("locale"))?,
        turn: row.turn,
        pack: CountryPackRegistry::for_country(job.content.location.country),
        organization_name: controller
            .branding_config
            .display_name
            .unwrap_or(controller.name),
        job_title: job.content.title,
        questions: row
            .questions_snapshot
            .0
            .as_array()
            .cloned()
            .unwrap_or_default(),
        notices: row.notice_snapshot.0,
        row: Flags {
            resume_pending: row.resume_pending,
            follow_up_pending: row.follow_up_pending,
            reply_due_at: timestamp(row.reply_due_at_micros),
        },
        prompts: sessions::prompts(tx, unit, subject.id).await?,
    })
}

/// Settles the messages that waited for a prompt's send result, now written (spec §6.1, rule 3).
/// The caller holds the session's locks and read `held` after the result.
pub(super) async fn settle(
    tx: &mut TenantTx,
    services: &Services<'_>,
    held: &mut Held,
    now: Timestamp,
) -> Result<(), DbError> {
    // The provider of WhatsApp stamps whole seconds.
    let precision = match held.channel {
        ChannelKind::Whatsapp => Duration::from_secs(1),
        ChannelKind::Sms | ChannelKind::Email => Duration::from_micros(1),
    };
    for mut row in sessions::held(tx, held.unit, held.id).await? {
        let received_at =
            timestamp(Some(row.received_at_micros)).ok_or_else(|| invalid("timestamp"))?;
        let claimed = held
            .current()
            .and_then(|prompt| timestamp(prompt.first_claimed_at_micros));
        let seen = claimed.is_some_and(|at| received_at >= session::floor(at, precision));
        if !held.status.is_open() || row.turn != held.turn || !seen {
            row.role = "ignored".to_owned();
            sessions::release(tx, held.unit, &row, false, true).await?;
            continue;
        }
        if held.status == SessionStatus::InQuestionLoop {
            let counted = sessions::counted(tx, held.unit, held.id, held.turn).await?;
            if counted >= i64::from(session::MAX_COUNTED_PER_ANSWER) {
                row.role = "ignored".to_owned();
                sessions::release(tx, held.unit, &row, false, false).await?;
                continue;
            }
            sessions::release(tx, held.unit, &row, true, true).await?;
            enqueue_turn(tx, services, held, row.id).await?;
            continue;
        }
        let choice = match row
            .body
            .as_deref()
            .map(|text| session::classify_reply(text, []))
        {
            Some(Reply::Choice(session::Digit::One)) if held.channel == ChannelKind::Whatsapp => {
                Some(Choice::AiReview)
            }
            Some(Reply::Choice(_)) => Some(Choice::HumanReview),
            _ => None,
        };
        let refused = choice == Some(Choice::AiReview)
            && repo::privacy_requests::erasure_scheduled(tx, held.unit, held.candidate).await?;
        let Some(choice) = choice.filter(|_| !refused) else {
            row.role = "ignored".to_owned();
            sessions::release(tx, held.unit, &row, false, true).await?;
            continue;
        };
        sessions::release(tx, held.unit, &row, true, true).await?;
        let mut progress = sessions::Progress {
            status: held.status.as_str(),
            turn: held.turn,
            ai_review: None,
            ai_review_refusal: None,
            current_question_index: None,
            resume_pending: false,
            last_inbound_at: received_at.min(now),
            ended_at: None,
        };
        choose(tx, services, held, choice, row.id, &mut progress, now).await?;
        let (status, turn) = (progress.status, progress.turn);
        sessions::advance(tx, held.unit, held.id, progress).await?;
        audit(
            tx,
            held,
            AuditEvent::ScreeningStatusChanged {
                session_id: held.id,
                from: held.status.as_str(),
                to: status,
                end_reason: None,
            },
            now,
        )
        .await?;
        held.status = SessionStatus::parse(status).ok_or_else(|| invalid("status"))?;
        held.turn = turn;
    }
    Ok(())
}

/// The stop keywords of both locales of each pack: a candidate may write either.
fn stop_keywords<'a>(
    packs: &'a [&'static dyn CountryPack],
) -> impl Iterator<Item = &'static str> + 'a {
    packs.iter().flat_map(|pack| {
        NoticeLocale::ALL
            .into_iter()
            .flat_map(|locale| pack.messaging_files().stop_keywords(locale))
    })
}

fn is_stop(text: &str, packs: &[&'static dyn CountryPack]) -> bool {
    session::classify_reply(text, stop_keywords(packs)) == Reply::Stop
}

/// How an inbound message is stored.
struct StoredAs {
    role: &'static str,
    turn: i32,
    question_id: Option<Uuid>,
    counted: bool,
}

fn answer_role(prompt: Option<&str>) -> &'static str {
    match prompt {
        Some("question") => "answer",
        Some("follow_up") => "follow_up_answer",
        _ => "choice",
    }
}

fn stored_as(held: &Held, decision: Decision, follow_up_pending: bool) -> StoredAs {
    let current = held.current();
    let as_current = |role, counted| StoredAs {
        role,
        turn: held.turn,
        question_id: current.and_then(|row| row.question_id),
        counted,
    };
    let in_loop = if follow_up_pending {
        "follow_up_answer"
    } else {
        "answer"
    };
    match decision {
        Decision::OptOut => as_current("opt_out", false),
        Decision::Ignore { .. } | Decision::OverLimit => as_current("ignored", false),
        Decision::ResumeReply => as_current("resume_reply", false),
        Decision::Choose(_) => as_current("choice", true),
        Decision::Answer => as_current(in_loop, true),
        Decision::Hold if held.status == SessionStatus::InQuestionLoop => {
            as_current(in_loop, false)
        }
        Decision::Hold => as_current("choice", false),
        Decision::Late => {
            let previous = held.prompts.iter().rev().find(|row| row.turn < held.turn);
            StoredAs {
                role: answer_role(previous.map(|row| row.role.as_str())),
                turn: previous.map_or(held.turn, |row| row.turn),
                question_id: previous.and_then(|row| row.question_id),
                counted: false,
            }
        }
    }
}

pub(super) async fn deliver(
    tx: &mut TenantTx,
    services: &Services<'_>,
    message: Uuid,
) -> Result<(), DbError> {
    let input = MessageDeliveryInput {
        organization_id: tx.organization_id().as_uuid(),
        message_id: message,
    };
    services.delivery.enqueue(tx.conn(), &input).await
}

pub(super) async fn enqueue_turn(
    tx: &mut TenantTx,
    services: &Services<'_>,
    held: &Held,
    message: Uuid,
) -> Result<(), DbError> {
    let input = ScreeningTurnInput {
        organization_id: tx.organization_id().as_uuid(),
        session_id: held.id,
        turn: held.turn,
        trigger_message_id: message,
    };
    services.turns.enqueue(tx.conn(), &input).await
}

pub(super) async fn audit(
    tx: &mut TenantTx,
    held: &Held,
    event: AuditEvent,
    now: Timestamp,
) -> Result<(), DbError> {
    repo::audit_logs::append(
        tx,
        &NewAuditEntry {
            business_unit_id: Some(held.unit),
            actor: Actor::Candidate(held.candidate),
            subject: Subject::Candidate(held.candidate),
            event,
            trace_id: None,
            occurred_at: now,
        },
    )
    .await?;
    Ok(())
}

/// The pack's message of `kind` with its values filled; `{link}` stays a placeholder.
pub(super) fn message_text(held: &Held, kind: MessageKind) -> Result<String, DbError> {
    let text = held
        .pack
        .messaging_files()
        .text(kind, held.locale)
        .ok_or_else(|| invalid("message pack"))?;
    let question_count = held.questions.len().to_string();
    Ok(fill(
        text,
        &[
            ("organization_name", held.organization_name.as_str()),
            ("job_title", held.job_title.as_str()),
            ("question_count", question_count.as_str()),
        ],
    ))
}

/// A message of the session that is not a repeated opening.
pub(super) struct Outgoing<'a> {
    pub(super) role: &'static str,
    pub(super) turn: i32,
    pub(super) question_id: Option<Uuid>,
    pub(super) body: &'a str,
}

/// Writes one `pending` message of the session and enqueues its delivery.
pub(super) async fn send(
    tx: &mut TenantTx,
    services: &Services<'_>,
    held: &Held,
    message: Outgoing<'_>,
    now: Timestamp,
) -> Result<(), DbError> {
    let id = Uuid::new_v4();
    sessions::insert_outbound(
        tx,
        held.unit,
        sessions::NewOutbound {
            id,
            session: held.id,
            candidate: held.candidate,
            channel: held.channel,
            role: message.role,
            turn: message.turn,
            question_id: message.question_id,
            body: Some(message.body),
            template: None,
            now,
        },
    )
    .await?;
    deliver(tx, services, id).await
}

/// The stop of spec §6.1: the address is suppressed, nothing pending is sent, and the channels
/// whose provider confirms nothing get the acknowledgement.
async fn opt_out(
    tx: &mut TenantTx,
    services: &Services<'_>,
    held: &Held,
    address_hash: &[u8; 32],
    now: Timestamp,
) -> Result<(), DbError> {
    sessions::lock_address(tx, address_hash).await?;
    sessions::suppress(
        tx,
        held.channel,
        address_hash,
        Some(held.unit),
        "keyword",
        now,
    )
    .await?;
    sessions::skip_pending(tx, held.unit, held.id, now).await?;
    if held.channel != ChannelKind::Sms {
        let body = message_text(held, MessageKind::OptOutAck)?;
        let acknowledgement = Outgoing {
            role: "opt_out_ack",
            turn: held.turn,
            question_id: None,
            body: &body,
        };
        send(tx, services, held, acknowledgement, now).await?;
    }
    Ok(())
}

/// The candidate chose (spec §6.2): record the grants if the gate accepts them, acknowledge, and
/// ask the first question.
async fn choose(
    tx: &mut TenantTx,
    services: &Services<'_>,
    held: &Held,
    choice: Choice,
    message: Uuid,
    progress: &mut sessions::Progress,
    now: Timestamp,
) -> Result<(), DbError> {
    let mut acknowledgement = MessageKind::ConsentAck;
    progress.ai_review = Some("declined");
    if choice == Choice::AiReview {
        if grant(tx, held, message, now).await? {
            progress.ai_review = Some("granted");
        } else {
            progress.ai_review_refusal = Some("number_unverified");
            acknowledgement = MessageKind::ConsentAckUnverifiedNumber;
        }
    }
    progress.status = SessionStatus::InQuestionLoop.as_str();
    progress.current_question_index = Some(0);
    progress.turn += 1;

    let body = message_text(held, acknowledgement)?;
    let message = Outgoing {
        role: "consent_ack",
        turn: progress.turn,
        question_id: None,
        body: &body,
    };
    send(tx, services, held, message, now).await?;
    ask(tx, services, held, 0, progress.turn, now).await
}

/// Sends the question at `index` of the session's snapshot as the prompt of `turn`.
pub(super) async fn ask(
    tx: &mut TenantTx,
    services: &Services<'_>,
    held: &Held,
    index: usize,
    turn: i32,
    now: Timestamp,
) -> Result<(), DbError> {
    let question = held
        .questions
        .get(index)
        .ok_or_else(|| invalid("question set"))?;
    let question_id = question["id"]
        .as_str()
        .and_then(|id| Uuid::parse_str(id).ok());
    let text = question["text"]
        .as_str()
        .ok_or_else(|| invalid("question"))?;
    let body = format!("{}\n\n{text}", message_text(held, MessageKind::Prompt)?);
    let message = Outgoing {
        role: "question",
        turn,
        question_id,
        body: &body,
    };
    send(tx, services, held, message, now).await
}

/// Writes the grants of a `1` on a phone channel, or `false` when the grant gate of ADR 0010 §5
/// refuses the proof (spec §5.7). A purpose already active gets no second row.
async fn grant(
    tx: &mut TenantTx,
    held: &Held,
    message: Uuid,
    now: Timestamp,
) -> Result<bool, DbError> {
    // The proof is the earliest of the sent openings, which all carry the same credential.
    let Some(proof) = held
        .openings()
        .filter(|row| is_sent(row))
        .filter_map(|row| row.proof_issue_seq)
        .min()
    else {
        return Ok(false);
    };
    if repo::phone_state::grant_gate(tx, held.unit, held.candidate, proof, now)
        .await?
        .is_err()
    {
        return Ok(false);
    }
    let unit = repo::business_units::get(tx, held.unit)
        .await?
        .ok_or_else(|| invalid("business unit"))?;
    let country = CountryCode::parse(&unit.country_code).ok_or_else(|| invalid("country"))?;
    let minimums = CountryPackRegistry::privacy_profile(country).min_valid_notice_version;
    for purpose in [Purpose::AiScoring, Purpose::InterviewRecording] {
        let latest = repo::privacy_consents::latest(tx, held.unit, held.candidate, purpose).await?;
        let minimum = minimums.get(&purpose).copied().unwrap_or(1);
        if ConsentState::of(latest.as_ref(), now, minimum, false).is_active() {
            continue;
        }
        let notice = shown_notice(&held.notices, purpose)?;
        let record = ConsentRecord {
            id: ConsentId::new(),
            business_unit_id: held.unit,
            candidate_id: held.candidate,
            purpose,
            action: ConsentAction::Granted,
            notice,
            source: ConsentSource::Screening,
            evidence_message_id: Some(message.to_string()),
            expires_at: None,
            occurred_at: next_occurred_at(latest.map(|row| row.occurred_at), now),
        };
        repo::privacy_consents::append(tx, &record).await?;
        audit(
            tx,
            held,
            AuditEvent::ScreeningConsentGranted {
                purpose,
                consent_id: record.id,
                notice_version: record.notice.version,
                session_id: held.id,
            },
            record.occurred_at,
        )
        .await?;
    }
    Ok(true)
}

/// The identity of the notice of `purpose` in the session's snapshot: what the candidate saw.
fn shown_notice(notices: &Value, purpose: Purpose) -> Result<NoticeIdentity, DbError> {
    let kind = NoticeKind::Purpose(purpose).to_string();
    notices
        .as_array()
        .and_then(|list| list.iter().find(|notice| notice["kind"] == kind.as_str()))
        .and_then(|notice| {
            Some(NoticeIdentity {
                pack: notice["pack"].as_str()?.to_owned(),
                version: u32::try_from(notice["version"].as_u64()?).ok()?,
                locale: NoticeLocale::parse(notice["locale"].as_str()?)?,
                sha256: notice["sha256"].as_str()?.to_owned(),
            })
        })
        .ok_or_else(|| invalid("notice snapshot"))
}
