//! The sending job of a challenge (ADR 0010 section 5, **Delivery claim**).
//!
//! [`deliver`] carries the challenge ID and nothing else. It claims the delivery and reserves the
//! quota (committed before the provider is called), runs the last check that authorizes the
//! dispatch, derives the code, makes the one call and writes its outcome. A call that may have
//! reached the provider is never repeated; a definitive non-acceptance is retried with the same
//! code, for at most [`MAX_ATTEMPTS`] attempts in all.

use sqlx::Row;
use uuid::Uuid;

use crate::ai::Clock;
use crate::candidates::identity::DigestKeys;
use crate::country_packs::NoticeLocale;
use crate::db::DbError;
use crate::identity::channel::{CodeChannel, CodeMessage, CodeSendError};
use crate::identity::delivery::{
    Claimed, Dispatch, MAX_ATTEMPTS, NotClaimed, Outcome, SubmissionDirectory, authorize_dispatch,
    claim_in_scope, record_outcome,
};
use crate::ids::OrganizationId;
use crate::tenancy::SystemTx;

/// What one run of the job did. It is a log fact and a test assertion, never a response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivered {
    /// The provider accepted the message.
    Sent,
    /// The call may have reached the provider: the delivery is `ambiguous` and is not retried.
    Ambiguous,
    /// Nothing was sent: the challenge is gone, held by nobody, taken by another worker, refused
    /// by a quota limit or revoked before the call.
    NotSent,
}

/// The inputs the job needs besides the pool.
pub struct Sender<'a> {
    pub keys: &'a DigestKeys,
    pub channel: &'a dyn CodeChannel,
    pub clock: &'a dyn Clock,
    /// The public origin the recovery link is built from.
    pub origin: &'a str,
    /// The submissions a confirmation challenge's unit and number are read from.
    pub submissions: &'a dyn SubmissionDirectory,
}

/// Delivers the code of `challenge_id`. Safe to run twice and to run concurrently: only the worker
/// whose claim returned the row calls the provider.
pub async fn deliver(
    pool: &sqlx::PgPool,
    sender: &Sender<'_>,
    challenge_id: Uuid,
) -> Result<Delivered, DbError> {
    // One more pass than the attempts: a pass that finds a new UTC day claims again.
    for _ in 0..=MAX_ATTEMPTS {
        let claimed =
            match claim_in_scope(pool, challenge_id, sender.clock.now(), sender.submissions).await?
            {
                Ok(claimed) => claimed,
                Err(NotClaimed::Gone | NotClaimed::NoHolders | NotClaimed::Taken)
                | Err(NotClaimed::QuotaExhausted) => return Ok(Delivered::NotSent),
            };
        match authorize_dispatch(pool, challenge_id, sender.clock.now()).await? {
            Dispatch::Go => {}
            Dispatch::NewDay => continue,
            Dispatch::Failed | Dispatch::NotClaimed => return Ok(Delivered::NotSent),
        }
        let message = message_for(pool, sender, &claimed).await?;
        let locale = NoticeLocale::parse(&claimed.locale).unwrap_or(NoticeLocale::EnUs);
        let answer = sender
            .channel
            .send_code(
                claimed.organization,
                &claimed.destination,
                locale,
                &message,
                challenge_id,
            )
            .await;
        let outcome = match answer {
            Ok(_) => Outcome::Sent,
            // No channel, or a definitive refusal: the provider never held the message.
            Err(CodeSendError::Unavailable | CodeSendError::NotSent) => Outcome::NotSent,
            Err(CodeSendError::Ambiguous) => Outcome::Ambiguous,
        };
        record_outcome(pool, challenge_id, outcome, sender.clock.now()).await?;
        match outcome {
            Outcome::Sent => return Ok(Delivered::Sent),
            Outcome::Ambiguous => return Ok(Delivered::Ambiguous),
            Outcome::NotSent if claimed.attempt >= MAX_ATTEMPTS => return Ok(Delivered::NotSent),
            Outcome::NotSent => {}
        }
    }
    Ok(Delivered::NotSent)
}

/// Derives the code, and the recovery link for a recovery challenge, when the job sends.
async fn message_for(
    pool: &sqlx::PgPool,
    sender: &Sender<'_>,
    claimed: &Claimed,
) -> Result<CodeMessage, DbError> {
    let mut tx = SystemTx::begin_read_committed(pool).await?;
    let row = sqlx::query(
        "SELECT c.code_nonce, o.slug, o.name FROM identity_challenges c
         JOIN organizations o ON o.id = c.organization_id WHERE c.id = $1",
    )
    .bind(claimed.challenge_id)
    .fetch_one(tx.conn())
    .await?;
    tx.rollback().await?;
    let nonce: Vec<u8> = row.get("code_nonce");
    let slug: String = row.get("slug");
    let organization_name: String = row.get("name");
    let organization: OrganizationId = claimed.organization;
    let code = sender
        .keys
        .challenge_code(organization, claimed.challenge_id, &nonce);
    if claimed.purpose == "recovery" {
        let handle = sender
            .keys
            .recovery_handle(organization, claimed.challenge_id, &nonce);
        let link = format!(
            "{}/privacy/{}/recover#{}",
            sender.origin.trim_end_matches('/'),
            slug,
            handle.expose()
        );
        return Ok(CodeMessage::Recovery { code, link });
    }
    Ok(CodeMessage::Code {
        code,
        organization_name,
    })
}
