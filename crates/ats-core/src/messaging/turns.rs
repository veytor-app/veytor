//! The turns of a screening session and its sweep (spec §7.9; ADR 0018 A3, A7).
//!
//! A turn job has two transactions: [`plan`] reads the turn's messages and claims the execution,
//! and [`commit`] decides only if the session, the turn, the messages, and the claim are still
//! the ones it read. Whatever is slow goes between them, with no lock held.

use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use sqlx::PgPool;
use uuid::Uuid;

use super::delivery;
use super::inbound::{self, Held, Outgoing, Services};
use super::session::SessionStatus;
use crate::country_packs::messaging::MessageKind;
use crate::db::DbError;
use crate::ids::{ChannelAccountId, OrganizationId};
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject};
use crate::queue::{MessageDeliveryInput, ScreeningTurnInput};
use crate::repo::{self, messaging_sessions as sessions};
use crate::tenancy::{TenantScope, TenantTx};

/// How long a turn execution holds its claim.
const TURN_LEASE: Duration = Duration::from_secs(300);
/// The attempts to commit a provider's answer while another transaction holds a lock. Each waits
/// at most the lock timeout, so all of them end well inside [`TURN_LEASE`].
const ANSWER_COMMIT_ATTEMPTS: u32 = 5;
/// How long a message stays deliverable before the sweep looks for its task.
const DELIVERY_GRACE: SignedDuration = SignedDuration::from_mins(15);
/// The sessions or messages of one kind that one sweep of an organization handles.
const BATCH: i64 = 200;

/// What a turn job read, and the claim it holds. IDs only.
pub struct Plan {
    pub(super) input: ScreeningTurnInput,
    pub(super) token: Uuid,
    pub(super) scoring_spent: bool,
    pub(super) messages: Vec<(Uuid, bool)>,
}

/// Handles one turn: nothing happens when a newer message, an end, or an advance overtook it.
/// Returns whether a decision was committed.
pub async fn handle(
    pool: &PgPool,
    services: &Services<'_>,
    lock_timeout: Duration,
    input: ScreeningTurnInput,
) -> Result<bool, DbError> {
    match plan(pool, lock_timeout, input).await? {
        Some(plan) => commit(pool, services, lock_timeout, plan).await,
        None => Ok(false),
    }
}

/// Handle the slow steps before the ordinary fenced turn decision.
pub async fn handle_audio(
    pool: &PgPool,
    services: &Services<'_>,
    lock_timeout: Duration,
    input: ScreeningTurnInput,
    audio: &super::audio::Settings<'_>,
) -> Result<bool, DbError> {
    let Some(plan) = plan(pool, lock_timeout, input).await? else {
        return Ok(false);
    };
    if !super::audio::process(pool, services, lock_timeout, &plan, audio).await? {
        return Ok(false);
    }
    let pending = super::scoring::dispatch(pool, lock_timeout, &plan, audio.gateway).await?;
    commit_decision(pool, services, lock_timeout, plan, pending).await
}

/// The session of the turn under its locks, when it still waits for this turn's decision.
pub(super) async fn current(
    tx: &mut TenantTx,
    input: &ScreeningTurnInput,
) -> Result<Option<Held>, DbError> {
    let Some(subject) = sessions::session_subject(tx, input.session_id).await? else {
        return Ok(None);
    };
    let held = inbound::load(tx, &subject).await?;
    if !held.status.is_open()
        || held.anonymized
        || held.recipient_unverified
        || held.turn != input.turn
    {
        return Ok(None);
    }
    // A disabled account commits nothing; the sweep expires its sessions (ADR 0018 A4).
    let account = sessions::send_facts(tx, held.unit, held.id)
        .await?
        .and_then(|facts| facts.account_id);
    if let Some(account) = account
        && !sessions::lock_active_account(tx, ChannelAccountId::from_uuid(account)).await?
    {
        return Ok(None);
    }
    Ok(Some(held))
}

/// Claims the execution of the turn for its latest message.
pub async fn plan(
    pool: &PgPool,
    lock_timeout: Duration,
    input: ScreeningTurnInput,
) -> Result<Option<Plan>, DbError> {
    let scope = TenantScope::new(OrganizationId::from_uuid(input.organization_id));
    let mut tx = TenantTx::begin_guarded(pool, &scope, lock_timeout).await?;
    let Some(held) = current(&mut tx, &input).await? else {
        return Ok(None);
    };
    let messages = sessions::turn_inputs(&mut tx, held.unit, held.id, held.turn).await?;
    if messages.last().map(|(id, _)| *id) != Some(input.trigger_message_id) {
        return Ok(None);
    }
    let Some((token, scoring_spent)) = sessions::claim_turn(
        &mut tx,
        held.unit,
        held.id,
        TURN_LEASE,
        input.trigger_message_id,
    )
    .await?
    else {
        return Ok(None);
    };
    tx.commit().await?;
    Ok(Some(Plan {
        input,
        token,
        scoring_spent,
        messages,
    }))
}

/// Commits the turn's decision, unless something overtook the plan.
pub async fn commit(
    pool: &PgPool,
    services: &Services<'_>,
    lock_timeout: Duration,
    plan: Plan,
) -> Result<bool, DbError> {
    commit_decision(pool, services, lock_timeout, plan, None).await
}

async fn commit_decision(
    pool: &PgPool,
    services: &Services<'_>,
    lock_timeout: Duration,
    plan: Plan,
    pending: Option<super::scoring::Pending>,
) -> Result<bool, DbError> {
    // The trigger is spent, so a retried job cannot ask the provider again: keep its answer and
    // retry here. Only a lock timeout is known to have written nothing.
    let mut attempts = if pending.is_some() {
        ANSWER_COMMIT_ATTEMPTS
    } else {
        1
    };
    loop {
        let result = try_commit(pool, services, lock_timeout, &plan, pending.as_ref()).await;
        attempts -= 1;
        if !matches!(result, Err(DbError::LockTimeout)) || attempts == 0 {
            return result;
        }
    }
}

async fn try_commit(
    pool: &PgPool,
    services: &Services<'_>,
    lock_timeout: Duration,
    plan: &Plan,
    pending: Option<&super::scoring::Pending>,
) -> Result<bool, DbError> {
    let scope = TenantScope::new(OrganizationId::from_uuid(plan.input.organization_id));
    let mut tx = TenantTx::begin_guarded(pool, &scope, lock_timeout).await?;
    let current = current(&mut tx, &plan.input).await?;
    let Some(held) = current else {
        if let Some(pending) = pending
            && let Some(subject) = sessions::session_subject(&mut tx, plan.input.session_id).await?
        {
            let held = inbound::load(&mut tx, &subject).await?;
            pending.finish(&mut tx, &held, plan, false).await?;
            tx.commit().await?;
        }
        return Ok(false);
    };
    let messages = sessions::turn_inputs(&mut tx, held.unit, held.id, held.turn).await?;
    let winner = messages == plan.messages
        && sessions::release_turn(&mut tx, held.unit, held.id, plan.token).await?;
    let probe = if let Some(pending) = pending {
        pending.finish(&mut tx, &held, plan, winner).await?
    } else {
        None
    };
    if !winner {
        tx.commit().await?;
        return Ok(false);
    }
    let now = sessions::database_now(&mut tx).await?;
    let resend = messages
        .last()
        .is_some_and(|(_, resume_reply)| *resume_reply);
    if let Some(body) = probe {
        let turn = held.turn + 1;
        inbound::send(
            &mut tx,
            services,
            &held,
            Outgoing {
                role: "follow_up",
                turn,
                question_id: held.current().and_then(|row| row.question_id),
                body: &body,
            },
            now,
        )
        .await?;
        sessions::set_follow_up(&mut tx, held.unit, held.id, true).await?;
        sessions::advance(
            &mut tx,
            held.unit,
            held.id,
            sessions::Progress {
                status: held.status.as_str(),
                turn,
                ai_review: None,
                ai_review_refusal: None,
                current_question_index: None,
                resume_pending: held.row.resume_pending,
                last_inbound_at: None,
                ended_at: None,
            },
        )
        .await?;
    } else {
        if held.row.follow_up_pending && !resend {
            sessions::set_follow_up(&mut tx, held.unit, held.id, false).await?;
        }
        decide(&mut tx, services, &held, resend, now).await?;
    }
    tx.commit().await?;
    Ok(true)
}

/// The next prompt: the current one again after a resume reply, else the next question, or the
/// closing after the last one.
async fn decide(
    tx: &mut TenantTx,
    services: &Services<'_>,
    held: &Held,
    resend: bool,
    now: Timestamp,
) -> Result<(), DbError> {
    let turn = held.turn + 1;
    let asked = held.current().and_then(|prompt| prompt.question_id);
    let index = asked.and_then(|asked| {
        let asked = asked.to_string();
        held.questions
            .iter()
            .position(|question| question["id"] == asked.as_str())
    });
    let mut progress = sessions::Progress {
        status: held.status.as_str(),
        turn,
        ai_review: None,
        ai_review_refusal: None,
        current_question_index: None,
        resume_pending: held.row.resume_pending,
        last_inbound_at: None,
        ended_at: None,
    };
    let next = match (held.status, resend, index) {
        (SessionStatus::AwaitingConsent, true, _) => {
            let prompt = Uuid::new_v4();
            sessions::repeat_opening(tx, held.unit, held.id, prompt, turn, now).await?;
            inbound::deliver(tx, services, prompt).await?;
            None
        }
        (SessionStatus::InQuestionLoop, true, Some(index)) => Some(index),
        (SessionStatus::InQuestionLoop, false, Some(index)) => Some(index + 1),
        _ => return Ok(()),
    };
    match next {
        Some(index) if index < held.questions.len() => {
            progress.current_question_index = i16::try_from(index).ok();
            if resend && held.row.follow_up_pending {
                let question = held
                    .current()
                    .and_then(|row| row.question_id)
                    .ok_or_else(|| DbError::Query("missing follow-up question".into()))?;
                let body = super::scoring::follow_up_text(held, question)?;
                inbound::send(
                    tx,
                    services,
                    held,
                    Outgoing {
                        role: "follow_up",
                        turn,
                        question_id: Some(question),
                        body: &body,
                    },
                    now,
                )
                .await?;
            } else {
                inbound::ask(tx, services, held, index, turn, now).await?;
            }
        }
        Some(_) => {
            progress.status = SessionStatus::Completed.as_str();
            progress.ended_at = Some(now);
            let body = inbound::message_text(held, MessageKind::Closing)?;
            let closing = Outgoing {
                role: "closing",
                turn,
                question_id: None,
                body: &body,
            };
            inbound::send(tx, services, held, closing, now).await?;
            let event = AuditEvent::ScreeningStatusChanged {
                session_id: held.id,
                from: held.status.as_str(),
                to: SessionStatus::Completed.as_str(),
                end_reason: None,
            };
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
        }
        None => {}
    }
    sessions::advance(tx, held.unit, held.id, progress).await
}

/// What one sweep of an organization did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Swept {
    pub expired: u32,
    pub turns: u32,
    pub deliveries: u32,
}

/// Sweeps every organization that has screening work, one at a time, at the database clock. A
/// failing organization does not stop the others; the first failure is returned at the end.
pub async fn sweep_all(
    pool: &PgPool,
    services: &Services<'_>,
    lock_timeout: Duration,
    upload: super::audio::UploadSettings,
) -> Result<Swept, DbError> {
    let mut total = Swept::default();
    let mut first_error = None;
    for id in sessions::organizations_with_open_work(pool).await? {
        let organization = OrganizationId::from_uuid(id);
        let outcome: Result<Swept, DbError> = async {
            let scope = TenantScope::new(organization);
            let mut tx = TenantTx::begin(pool, &scope).await?;
            let now = sessions::database_now(&mut tx).await?;
            tx.commit().await?;
            let swept = sweep(pool, services, lock_timeout, organization, now).await?;
            sweep_audio(pool, lock_timeout, organization, now, upload).await?;
            Ok(swept)
        }
        .await;
        match outcome {
            Ok(swept) => {
                total.expired += swept.expired;
                total.turns += swept.turns;
                total.deliveries += swept.deliveries;
            }
            Err(error) => {
                first_error.get_or_insert(error);
            }
        }
    }
    first_error.map_or(Ok(total), Err)
}

/// Reconcile abandoned uploads and expire attempts for one organization at the sweep clock.
pub async fn sweep_audio(
    pool: &PgPool,
    lock_timeout: Duration,
    organization: OrganizationId,
    now: Timestamp,
    upload: super::audio::UploadSettings,
) -> Result<(), DbError> {
    super::audio::sweep(
        pool,
        &TenantScope::new(organization),
        lock_timeout,
        now,
        upload,
    )
    .await
}

/// Maintains one organization's sessions at `now`: expires the silent ones and those of disabled
/// accounts, and enqueues again the turns and deliveries whose execution was lost. Each item is
/// its own transaction, and a contended one waits for the next sweep.
pub async fn sweep(
    pool: &PgPool,
    services: &Services<'_>,
    lock_timeout: Duration,
    organization: OrganizationId,
    now: Timestamp,
) -> Result<Swept, DbError> {
    let scope = TenantScope::new(organization);
    let mut swept = Swept::default();
    let mut tx = TenantTx::begin(pool, &scope).await?;
    let mut due = Vec::new();
    for kind in [
        sessions::Due::NoReply,
        sessions::Due::AccountDisabled,
        sessions::Due::LostTurn,
    ] {
        let found = sessions::due_sessions(&mut tx, kind, now, BATCH).await?;
        due.extend(found.into_iter().map(|subject| (kind, subject)));
    }
    let before = now
        .checked_sub(DELIVERY_GRACE)
        .map_err(|err| DbError::Query(Box::new(err)))?;
    let stale = sessions::stale_deliveries(&mut tx, before, BATCH).await?;
    tx.commit().await?;

    for (kind, subject) in due {
        let outcome = async {
            let mut tx = TenantTx::begin_guarded(pool, &scope, lock_timeout).await?;
            let held = inbound::load(&mut tx, &subject).await?;
            if !held.status.is_open() {
                return Ok::<_, DbError>(false);
            }
            match kind {
                sessions::Due::NoReply => {
                    // Read again under the lock: a prompt sent since then moved the deadline.
                    if held.row.reply_due_at.is_none_or(|due| due > now) {
                        return Ok(false);
                    }
                    let status = SessionStatus::Expired;
                    delivery::end(&mut tx, &held, status, Some("no_reply"), now).await?;
                }
                sessions::Due::AccountDisabled => {
                    let status = SessionStatus::Expired;
                    delivery::end(&mut tx, &held, status, Some("delivery_failed"), now).await?;
                }
                sessions::Due::LostTurn => {
                    let messages =
                        sessions::turn_inputs(&mut tx, held.unit, held.id, held.turn).await?;
                    let Some((trigger, _)) = messages.last() else {
                        return Ok(false);
                    };
                    inbound::enqueue_turn(&mut tx, services, &held, *trigger).await?;
                }
            }
            tx.commit().await?;
            Ok(true)
        }
        .await;
        match outcome {
            Ok(true) if kind == sessions::Due::LostTurn => swept.turns += 1,
            Ok(true) => swept.expired += 1,
            Ok(false) => {}
            Err(DbError::LockTimeout) => {}
            Err(err) => return Err(err),
        }
    }

    for message in stale {
        let input = MessageDeliveryInput {
            organization_id: organization.as_uuid(),
            message_id: message,
        };
        let mut tx = TenantTx::begin(pool, &scope).await?;
        if services.delivery.is_live(tx.conn(), &input).await? {
            continue;
        }
        services.delivery.enqueue(tx.conn(), &input).await?;
        tx.commit().await?;
        swept.deliveries += 1;
    }
    Ok(swept)
}
