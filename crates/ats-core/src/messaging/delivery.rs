//! Delivery of one outbound message (spec §7.7, §7.8; ADR 0018 A4), with the claim, send, and
//! fenced result write of ADR 0008 §2: a guarded transaction claims the message and counts the
//! attempt, the send happens after it commits with no lock held, and a second transaction writes
//! the result only while the claim is still this delivery's.
//!
//! The page token and the button payloads are derived here, into what is sent; the stored row
//! keeps its placeholders.

use std::sync::Arc;
use std::time::{Duration, Instant};

use jiff::Timestamp;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::accounts::{SecretError, decrypt_secret};
use super::inbound::{self, Held, Services};
use super::session::{Digit, SessionStatus};
use super::{
    ChannelAccount, ChannelKind, MessagingChannel, OutboundBody, OutboundMessage, SendFailure,
    Sent, WindowDecision, window,
};
use crate::country_packs::messaging::{MessageKind, fill, placeholders};
use crate::db::DbError;
use crate::ids::{ChannelAccountId, OrganizationId};
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject};
use crate::queue::MessageDeliveryInput;
use crate::repo::{self, messaging_sessions as sessions};
use crate::secret::Secret;
use crate::secrets::SecretKeys;
use crate::tenancy::{TenantScope, TenantTx};

/// The attempts one message gets.
const MAX_ATTEMPTS: i16 = 5;
/// How long a claim lasts.
const CLAIM: Duration = Duration::from_secs(45);
/// How long one send may take, inside its claim.
pub const SEND_DEADLINE: Duration = Duration::from_secs(15);
/// The pauses before each further try to write a send's result, when the provider may have
/// accepted the message: a result that stays unwritten repeats the send once the claim expires.
const RECORD_RETRY_PAUSES: [Duration; 3] = [
    Duration::from_millis(100),
    Duration::from_millis(500),
    Duration::from_secs(2),
];

/// Writes the record of a send. When `retry` is set, a write that fails is
/// tried again after each of [`RECORD_RETRY_PAUSES`].
pub(crate) async fn record_send<T, E, Fut>(
    retry: bool,
    mut write: impl FnMut() -> Fut,
) -> Result<T, E>
where
    Fut: Future<Output = Result<T, E>> + Send,
{
    let mut pauses =
        RECORD_RETRY_PAUSES
            .into_iter()
            .take(if retry { RECORD_RETRY_PAUSES.len() } else { 0 });
    loop {
        match (write().await, pauses.next()) {
            (Err(_), Some(pause)) => tokio::time::sleep(pause).await,
            (written, _) => return written,
        }
    }
}

/// What a delivery needs besides the database.
pub struct Settings<'a> {
    pub session: Services<'a>,
    /// One channel per kind.
    pub channels: &'a [Arc<dyn MessagingChannel>],
    pub secret_keys: Option<&'a SecretKeys>,
    /// The origin of the answer page's links.
    pub public_origin: &'a str,
    /// `SCREENING_REPLY_DAYS`.
    pub reply_days: u32,
    pub lock_timeout: Duration,
    pub monotonic: &'a (dyn Fn() -> Instant + Send + Sync),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Sent,
    /// The message must not go, and is marked so.
    Skipped,
    /// The message ended `failed`.
    Failed,
    /// Still deliverable: try again later.
    Retry,
    /// Another delivery holds it.
    Busy,
    /// Nothing to do.
    Nothing,
}

/// A claim that may send.
struct Claimed {
    token: Uuid,
    account: Option<ChannelAccount>,
    channel: Arc<dyn MessagingChannel>,
    message: OutboundMessage,
    window: WindowDecision,
    address_hash: Option<[u8; 32]>,
    since: Instant,
}

enum Guarded {
    Send(Box<Claimed>),
    Done(Outcome),
}

/// Delivers the message of `input`, once at most per call.
pub async fn deliver(
    pool: &PgPool,
    settings: &Settings<'_>,
    input: MessageDeliveryInput,
) -> Result<Outcome, DbError> {
    let scope = TenantScope::new(OrganizationId::from_uuid(input.organization_id));
    let mut tx = TenantTx::begin_guarded(pool, &scope, settings.lock_timeout).await?;
    let guarded = claim(&mut tx, settings, input.message_id).await?;
    tx.commit().await?;
    let claimed = match guarded {
        Guarded::Send(claimed) => claimed,
        Guarded::Done(outcome) => return Ok(outcome),
    };

    // Send only when the whole deadline fits in the claim and in the provider's window.
    let elapsed = (settings.monotonic)().saturating_duration_since(claimed.since);
    let needed = elapsed + SEND_DEADLINE;
    let in_window = match claimed.window {
        WindowDecision::FreeForm { remaining } => needed < remaining,
        WindowDecision::NotApplicable | WindowDecision::TemplateRequired => true,
    };
    if needed >= CLAIM || !in_window {
        return Ok(Outcome::Retry);
    }
    let send = claimed
        .channel
        .send(claimed.account.as_ref(), &claimed.message, claimed.window);
    let result = tokio::time::timeout(SEND_DEADLINE, send)
        .await
        .unwrap_or(Err(SendFailure::Retryable));

    // A retryable failure sends again anyway, so only the other results are worth another try.
    record_send(!matches!(result, Err(SendFailure::Retryable)), || async {
        let mut tx = TenantTx::begin_guarded(pool, &scope, settings.lock_timeout).await?;
        let outcome = record(
            &mut tx,
            settings,
            input.message_id,
            &claimed,
            result.as_ref(),
        )
        .await?;
        tx.commit().await?;
        Ok(outcome)
    })
    .await
}

fn invalid(what: &'static str) -> DbError {
    DbError::Query(format!("a screening delivery found an unknown {what}").into())
}

fn is_prompt(role: &str) -> bool {
    matches!(role, "opening" | "question" | "follow_up" | "resume")
}

async fn claim(
    tx: &mut TenantTx,
    settings: &Settings<'_>,
    message: Uuid,
) -> Result<Guarded, DbError> {
    let done = |outcome| Ok(Guarded::Done(outcome));
    let Some(subject) = sessions::message_subject(tx, message).await? else {
        return done(Outcome::Nothing);
    };
    let held = inbound::load(tx, &subject).await?;
    let Some(row) = sessions::lock_delivery_unless_held(tx, held.unit, message).await? else {
        return done(Outcome::Busy);
    };
    match row.delivery_status.as_str() {
        "pending" => {}
        "sending" if row.claim_is_live => return done(Outcome::Busy),
        "sending" => {}
        _ => return done(Outcome::Nothing),
    }
    // The first question follows the acknowledgement (spec §7.8). The recovery sweep may bring
    // its job early.
    if row.role == "question"
        && sessions::acknowledgement_outstanding(tx, held.unit, held.id).await?
    {
        return done(Outcome::Nothing);
    }
    let facts = sessions::send_facts(tx, held.unit, held.id)
        .await?
        .ok_or_else(|| invalid("session"))?;
    // The monotonic clock before the database clock: the time spent from here on, lock waits
    // included, comes off the window (ADR 0018 A4).
    let since = (settings.monotonic)();
    let now = sessions::database_now(tx).await?;

    // The two messages a session still owes once it has ended (spec §7.8).
    let acknowledgement = row.role == "opt_out_ack" && held.status == SessionStatus::OptedOut;
    let owed =
        acknowledgement || (row.role == "closing" && held.status == SessionStatus::Completed);
    let overdue = matches!(row.role.as_str(), "question" | "follow_up" | "resume")
        && held.row.reply_due_at.is_some_and(|due| now >= due);
    let skip = if held.anonymized || facts.recipient_address.is_none() {
        Some("candidate_erased")
    } else if (!held.status.is_open() && !owed) || overdue {
        Some("session_ended")
    } else if row.role == "resume" && !held.row.resume_pending {
        // The candidate has written since: the reminder has nothing left to ask for.
        Some("window_closed")
    } else {
        None
    };
    if let Some(reason) = skip {
        sessions::set_delivery(tx, held.unit, message, "skipped", Some(reason), None).await?;
        return done(Outcome::Skipped);
    }
    let recipient = facts
        .recipient_address
        .ok_or_else(|| invalid("recipient"))?;

    let account_id = facts.account_id.map(ChannelAccountId::from_uuid);
    // A disabled account claims nothing (ADR 0018 A4). The sweep expires its open sessions and
    // skips their messages; what an ended session still owes is skipped here, or it would be
    // enqueued again for good.
    if let Some(id) = account_id
        && !sessions::lock_active_account(tx, id).await?
    {
        if !owed {
            return done(Outcome::Nothing);
        }
        let reason = Some("session_ended");
        sessions::set_delivery(tx, held.unit, message, "skipped", reason, None).await?;
        return done(Outcome::Skipped);
    }
    let Some(channel) = settings
        .channels
        .iter()
        .find(|channel| channel.kind() == held.channel)
    else {
        return done(Outcome::Retry);
    };
    let account = match account_id {
        Some(id) => Some(account(tx, settings.secret_keys, id).await?),
        None => None,
    };
    let address_hash = facts
        .address_hash
        .and_then(|hash| <[u8; 32]>::try_from(hash).ok());
    if let Some(hash) = address_hash {
        sessions::lock_address(tx, &hash).await?;
        if !acknowledgement
            && sessions::suppression(tx, held.channel, &hash)
                .await?
                .is_some()
        {
            sessions::set_delivery(tx, held.unit, message, "skipped", Some("suppressed"), None)
                .await?;
            // A stop that reached the number outside this session ends it too.
            if held.status.is_open() {
                end(tx, &held, SessionStatus::OptedOut, None, now).await?;
            }
            return done(Outcome::Skipped);
        }
    }

    let last_inbound = facts
        .last_inbound_at_micros
        .and_then(|micros| Timestamp::from_microsecond(micros).ok());
    let window = window::outbound_kind(now, last_inbound, channel.capabilities());
    if row.template.is_none() && window == WindowDecision::TemplateRequired {
        sessions::set_delivery(
            tx,
            held.unit,
            message,
            "skipped",
            Some("window_closed"),
            None,
        )
        .await?;
        resume(tx, settings, &held, account.as_ref(), now).await?;
        // Without a reminder to replace it, the question still goes its own way.
        release_question(tx, settings, &held, &row.role).await?;
        return done(Outcome::Skipped);
    }
    if row.attempts >= MAX_ATTEMPTS {
        fail(tx, &held, message, &row.role, now).await?;
        release_question(tx, settings, &held, &row.role).await?;
        return done(Outcome::Failed);
    }

    let outbound = OutboundMessage {
        recipient: Secret::new(recipient),
        body: body(settings, &held, &row)?,
    };
    let token = sessions::claim(tx, held.unit, message, CLAIM).await?;
    Ok(Guarded::Send(Box::new(Claimed {
        token,
        account,
        channel: Arc::clone(channel),
        message: outbound,
        window,
        address_hash,
        since,
    })))
}

/// The account with its secrets decrypted.
pub(crate) async fn account(
    tx: &mut TenantTx,
    secret_keys: Option<&SecretKeys>,
    id: ChannelAccountId,
) -> Result<ChannelAccount, DbError> {
    let stored = repo::messaging_accounts::get(tx, id)
        .await?
        .ok_or_else(|| invalid("account"))?;
    let organization = tx.organization_id();
    let open = |column, value: &[u8]| {
        decrypt_secret(secret_keys, organization, column, value)
            .map_err(|err: SecretError| DbError::Query(Box::new(err)))
    };
    Ok(ChannelAccount {
        id,
        kind: stored.kind,
        access_secret: open("access_secret", &stored.access_secret)?,
        webhook_secret: stored
            .webhook_secret
            .as_deref()
            .map(|value| open("webhook_secret", value))
            .transpose()?,
        sender_id: stored.sender_id,
        provider_account_id: stored.provider_account_id,
    })
}

/// What is sent: the stored content with the link filled in, and the choice buttons of an
/// opening template.
fn body(
    settings: &Settings<'_>,
    held: &Held,
    row: &sessions::DeliveryRow,
) -> Result<OutboundBody, DbError> {
    let key = settings.session.page_key;
    let link = format!(
        "{}/screening/open#token={}",
        settings.public_origin.trim_end_matches('/'),
        key.page_token(held.id).expose()
    );
    let filled = |text: &str| Secret::new(fill(text, &[("link", link.as_str())]));
    let Some(template) = &row.template else {
        let text = row.body.as_deref().ok_or_else(|| invalid("body"))?;
        return Ok(OutboundBody::Text(filled(text)));
    };
    let text = |value: &Value| value.as_str().map(str::to_owned);
    let buttons = if row.role == "opening" && held.channel == ChannelKind::Whatsapp {
        vec![
            key.choice_payload(held.id, Digit::One),
            key.choice_payload(held.id, Digit::Two),
        ]
    } else {
        Vec::new()
    };
    Ok(OutboundBody::Template {
        name: text(&template.0["name"]).ok_or_else(|| invalid("template"))?,
        language: text(&template.0["language"]).ok_or_else(|| invalid("template"))?,
        parameters: template.0["parameters"]
            .as_array()
            .ok_or_else(|| invalid("template"))?
            .iter()
            .map(|parameter| parameter.as_str().map(filled))
            .collect::<Option<_>>()
            .ok_or_else(|| invalid("template"))?,
        buttons,
    })
}

/// The window closed on a free-form message: asks the candidate to reply, once, when the session
/// still waits for an answer (spec §7.7).
async fn resume(
    tx: &mut TenantTx,
    settings: &Settings<'_>,
    held: &Held,
    account: Option<&ChannelAccount>,
    now: Timestamp,
) -> Result<(), DbError> {
    let Some(prompt) = held.current() else {
        return Ok(());
    };
    if !held.status.is_open() || held.row.resume_pending {
        return Ok(());
    }
    let id = account.ok_or_else(|| invalid("account"))?.id;
    let template = repo::messaging_accounts::get(tx, id)
        .await?
        .and_then(|account| account.templates.resume);
    // Without the template nothing can reach the candidate: the reply deadline ends it.
    let Some(template) = template else {
        return Ok(());
    };
    let text = held
        .pack()
        .messaging_files()
        .text(MessageKind::Resume, held.locale)
        .ok_or_else(|| invalid("message pack"))?;
    let values = [("job_title", held.job_title.as_str())];
    let parameters: Vec<String> = placeholders(text)
        .map_err(|_| invalid("message pack"))?
        .into_iter()
        .map(|name| fill(&format!("{{{name}}}"), &values))
        .collect();
    // The reminder stands in for every prompt still waiting: the session has one open prompt.
    sessions::skip_pending_prompts(tx, held.unit, held.id, now).await?;
    let message = Uuid::new_v4();
    sessions::insert_outbound(
        tx,
        held.unit,
        sessions::NewOutbound {
            id: message,
            session: held.id,
            candidate: held.candidate,
            channel: held.channel,
            role: "resume",
            turn: held.turn,
            question_id: prompt.question_id,
            body: None,
            template: Some(json!({
                "name": template.name,
                "language": template.languages.code(held.locale),
                "parameters": parameters,
            })),
            now,
        },
    )
    .await?;
    sessions::set_resume_pending(tx, held.unit, held.id).await?;
    let input = MessageDeliveryInput {
        organization_id: tx.organization_id().as_uuid(),
        message_id: message,
    };
    settings.session.delivery.enqueue(tx.conn(), &input).await
}

/// The acknowledgement has its final result: enqueues the question that waited for it. A
/// session that has ended has none left.
async fn release_question(
    tx: &mut TenantTx,
    settings: &Settings<'_>,
    held: &Held,
    role: &str,
) -> Result<(), DbError> {
    if role != "consent_ack" {
        return Ok(());
    }
    match sessions::pending_question(tx, held.unit, held.id).await? {
        Some(question) => inbound::deliver(tx, &settings.session, question).await,
        None => Ok(()),
    }
}

/// Ends the message `failed`; a prompt takes its session with it (spec §7.8). A reminder the
/// candidate has answered meanwhile is no longer the session's prompt.
pub(super) async fn fail(
    tx: &mut TenantTx,
    held: &Held,
    message: Uuid,
    role: &str,
    now: Timestamp,
) -> Result<(), DbError> {
    sessions::set_delivery(tx, held.unit, message, "failed", Some("send_failed"), None).await?;
    let answered = role == "resume" && !held.row.resume_pending;
    if is_prompt(role) && !answered && held.status.is_open() {
        end(
            tx,
            held,
            SessionStatus::Expired,
            Some("delivery_failed"),
            now,
        )
        .await?;
    }
    Ok(())
}

pub(super) async fn end(
    tx: &mut TenantTx,
    held: &Held,
    status: SessionStatus,
    reason: Option<&'static str>,
    now: Timestamp,
) -> Result<(), DbError> {
    sessions::end(tx, held.unit, held.id, status.as_str(), reason, now).await?;
    sessions::skip_pending(tx, held.unit, held.id, now).await?;
    let event = AuditEvent::ScreeningStatusChanged {
        session_id: held.id,
        from: held.status.as_str(),
        to: status.as_str(),
        end_reason: reason,
    };
    audit(tx, held, event, now).await
}

async fn audit(
    tx: &mut TenantTx,
    held: &Held,
    event: AuditEvent,
    now: Timestamp,
) -> Result<(), DbError> {
    repo::audit_logs::append(
        tx,
        &NewAuditEntry {
            business_unit_id: Some(held.unit),
            actor: Actor::System,
            subject: Subject::Candidate(held.candidate),
            event,
            trace_id: None,
            occurred_at: now,
        },
    )
    .await?;
    Ok(())
}

/// Writes the result of a send, fenced on the claim.
async fn record(
    tx: &mut TenantTx,
    settings: &Settings<'_>,
    message: Uuid,
    claimed: &Claimed,
    result: Result<&Sent, &SendFailure>,
) -> Result<Outcome, DbError> {
    let Some(subject) = sessions::message_subject(tx, message).await? else {
        return Ok(Outcome::Nothing);
    };
    let held = inbound::load(tx, &subject).await?;
    let now = sessions::database_now(tx).await?;
    let opted_out = matches!(result, Err(SendFailure::OptedOut));
    // The provider's opt-out holds whoever owns the claim by now (ADR 0018 A4).
    if opted_out && let Some(hash) = claimed.address_hash {
        sessions::lock_address(tx, &hash).await?;
        sessions::suppress(tx, held.channel, &hash, Some(held.unit), "provider", now).await?;
    }
    let row = sessions::lock_delivery(tx, held.unit, message)
        .await?
        .ok_or_else(|| invalid("message"))?;
    let owned = row.delivery_status == "sending" && row.claim_token == Some(claimed.token);

    if opted_out {
        if owned {
            let status = "failed";
            sessions::set_delivery(tx, held.unit, message, status, Some("suppressed"), None)
                .await?;
        }
        if held.status.is_open() {
            end(tx, &held, SessionStatus::OptedOut, None, now).await?;
        }
        return Ok(Outcome::Failed);
    }

    let sent = match result {
        Ok(sent) => sent,
        Err(failure) => {
            if !owned {
                return Ok(Outcome::Nothing);
            }
            if *failure == SendFailure::Retryable && row.attempts < MAX_ATTEMPTS {
                sessions::set_delivery(tx, held.unit, message, "pending", None, None).await?;
                return Ok(Outcome::Retry);
            }
            fail(tx, &held, message, &row.role, now).await?;
            release_question(tx, settings, &held, &row.role).await?;
            return Ok(Outcome::Failed);
        }
    };
    // An erasure leaves the claim's token, which marks a send not yet audited.
    let erased = row.outcome_code.as_deref() == Some("candidate_erased")
        && row.claim_token == Some(claimed.token);
    if !owned && !erased {
        return Ok(Outcome::Nothing);
    }
    let event = AuditEvent::MessagingMessageSent {
        session_id: held.id,
        message_id: message,
        role: row.role.clone(),
        outcome: if owned { "sent" } else { "sent_after_erasure" },
    };
    audit(tx, &held, event, now).await?;
    if !owned {
        // Clears the token with the audit row, so that a repeated write adds no second one.
        let (status, reason) = ("skipped", Some("candidate_erased"));
        sessions::set_delivery(tx, held.unit, message, status, reason, None).await?;
        return Ok(Outcome::Sent);
    }
    // Email has no account: its message IDs are hashed under the nil account.
    let account = claimed
        .account
        .as_ref()
        .map_or(ChannelAccountId::from_uuid(Uuid::nil()), |account| {
            account.id
        });
    let hash = settings.session.hash_key.message_id_digest(
        tx.organization_id(),
        held.channel,
        account,
        sent.provider_message_id.expose(),
    );
    sessions::set_delivery(tx, held.unit, message, "sent", None, Some(&hash)).await?;
    release_question(tx, settings, &held, &row.role).await?;
    let reply_days = is_prompt(&row.role).then_some(settings.reply_days);
    let opening = row.role == "opening";
    sessions::mark_sent(tx, held.unit, held.id, now, reply_days, opening).await?;
    if opening && held.status == SessionStatus::Initiated {
        let event = AuditEvent::ScreeningStatusChanged {
            session_id: held.id,
            from: held.status.as_str(),
            to: SessionStatus::AwaitingConsent.as_str(),
            end_reason: None,
        };
        audit(tx, &held, event, now).await?;
    }
    if is_prompt(&row.role) {
        inbound::settle(tx, &settings.session, &subject, now).await?;
    }
    Ok(Outcome::Sent)
}
