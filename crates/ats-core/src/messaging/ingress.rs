//! The webhook ingress (spec §7.6, ADR 0018 A2): the account of the path, read before any tenant
//! scope exists, and then, once the adapter has authenticated the request, one guarded
//! transaction per event.

use std::time::Duration;

use sqlx::PgPool;

use super::accounts::{self, SecretError, decrypt_secret};
use super::adapters::whatsapp_webhook::{Event, ReceiptStatus};
use super::inbound::{self, Account, Received, Services};
use super::session::SessionStatus;
use super::{ChannelKind, delivery};
use crate::ai::BoxFuture;
use crate::db::DbError;
use crate::ids::{ChannelAccountId, OrganizationId};
use crate::repo::messaging_accounts::{self, WebhookMaterial};
use crate::repo::messaging_sessions as sessions;
use crate::secret::Secret;
use crate::secrets::SecretKeys;
use crate::tenancy::{TenantScope, TenantTx};
use uuid::Uuid;

/// An `active` WhatsApp account as its webhook route needs it.
pub struct WebhookAccount {
    id: ChannelAccountId,
    material: WebhookMaterial,
}

impl WebhookAccount {
    pub async fn load(pool: &PgPool, id: ChannelAccountId) -> Result<Option<Self>, DbError> {
        Ok(messaging_accounts::webhook_material(pool, id)
            .await?
            .map(|material| Self { id, material }))
    }

    pub fn organization_id(&self) -> OrganizationId {
        self.material.organization_id
    }

    /// The Cloud API phone number ID.
    pub fn sender_id(&self) -> &str {
        &self.material.sender_id
    }

    /// The WhatsApp Business Account ID.
    pub fn provider_account_id(&self) -> &str {
        &self.material.provider_account_id
    }

    fn open(
        &self,
        keys: Option<&SecretKeys>,
        column: &'static str,
        stored: Option<&[u8]>,
    ) -> Result<Option<Secret<String>>, SecretError> {
        stored
            .map(|value| decrypt_secret(keys, self.material.organization_id, column, value))
            .transpose()
    }

    /// The app secret that signs the account's webhooks; `None` when none is stored.
    pub fn app_secret(
        &self,
        keys: Option<&SecretKeys>,
    ) -> Result<Option<Secret<String>>, SecretError> {
        let stored = self.material.webhook_secret.as_deref();
        self.open(keys, accounts::WEBHOOK_COLUMN, stored)
    }

    /// The token of the subscription handshake; `None` when none is stored.
    pub fn verify_token(
        &self,
        keys: Option<&SecretKeys>,
    ) -> Result<Option<Secret<String>>, SecretError> {
        let stored = self.material.verify_token.as_deref();
        self.open(keys, accounts::VERIFY_COLUMN, stored)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ingest {
    Accepted,
    /// A failed receipt may be about a send whose result is not recorded yet: the provider has
    /// to deliver the webhook again. The other events are applied.
    ResultPending,
    /// The account was disabled or changed after the request was verified.
    Fenced,
}

/// Applies the events of a verified webhook, each in its own transaction, in order.
pub async fn ingest(
    pool: &PgPool,
    services: &Services<'_>,
    lock_timeout: Duration,
    account: &WebhookAccount,
    events: Vec<Event>,
) -> Result<Ingest, DbError> {
    let proceed = || -> BoxFuture<'_, ()> { Box::pin(std::future::ready(())) };
    apply(pool, services, lock_timeout, account, events, &proceed).await
}

/// [`ingest`] with a pause after a failed receipt finds no message, so a test can record the
/// send there.
#[cfg(feature = "test-support")]
pub async fn ingest_pausing(
    pool: &PgPool,
    services: &Services<'_>,
    lock_timeout: Duration,
    account: &WebhookAccount,
    events: Vec<Event>,
    pause: Pause<'_>,
) -> Result<Ingest, DbError> {
    apply(pool, services, lock_timeout, account, events, pause).await
}

type Pause<'a> = &'a (dyn Fn() -> BoxFuture<'a, ()> + Send + Sync);

async fn apply(
    pool: &PgPool,
    services: &Services<'_>,
    lock_timeout: Duration,
    account: &WebhookAccount,
    events: Vec<Event>,
    pause: Pause<'_>,
) -> Result<Ingest, DbError> {
    let scope = TenantScope::new(account.organization_id());
    let from = Account {
        id: account.id,
        channel: ChannelKind::Whatsapp,
        verification_revision: account.material.verification_revision,
    };
    let mut applied = Ingest::Accepted;
    for event in events {
        let mut tx = TenantTx::begin_guarded(pool, &scope, lock_timeout).await?;
        let outcome = match event {
            Event::Message(message) => {
                let now = sessions::database_now(&mut tx).await?;
                match inbound::receive(&mut tx, services, from, message, now).await? {
                    Received::AccountFenced => Ingest::Fenced,
                    _ => Ingest::Accepted,
                }
            }
            Event::Receipt {
                provider_message_id,
                status,
                opted_out,
            } => {
                let id = &provider_message_id;
                receipt(&mut tx, services, from, id, status, opted_out, pause).await?
            }
        };
        match outcome {
            Ingest::Fenced => return Ok(Ingest::Fenced),
            Ingest::ResultPending => applied = Ingest::ResultPending,
            Ingest::Accepted => {}
        }
        tx.commit().await?;
    }
    Ok(applied)
}

/// The message a receipt is about. A failed receipt, which may carry an opt-out, is not dropped
/// while the account has a send whose result is not recorded: `Err` then.
async fn receipt_message(
    tx: &mut TenantTx,
    account: Account,
    hash: &[u8; 32],
    failed: bool,
    pause: Pause<'_>,
) -> Result<Result<Option<sessions::ReceiptTarget>, ResultPending>, DbError> {
    let target = sessions::receipt_target(tx, account.channel, hash).await?;
    if target.is_some() || !failed {
        return Ok(Ok(target));
    }
    pause().await;
    if sessions::has_send_in_flight(tx, account.id).await? {
        return Ok(Err(ResultPending));
    }
    // The send may have been recorded between the two reads.
    Ok(Ok(
        sessions::receipt_target(tx, account.channel, hash).await?
    ))
}

struct ResultPending;

/// Moves a sent message forward; a receipt for an unknown ID does nothing, or asks to be
/// delivered again.
async fn receipt(
    tx: &mut TenantTx,
    services: &Services<'_>,
    account: Account,
    provider_message_id: &Secret<String>,
    status: ReceiptStatus,
    opted_out: bool,
    pause: Pause<'_>,
) -> Result<Ingest, DbError> {
    let hash = services.hash_key.message_id_digest(
        tx.organization_id(),
        account.channel,
        account.id,
        provider_message_id.expose(),
    );
    let failed = opted_out || status == ReceiptStatus::Failed;
    let found = receipt_message(tx, account, &hash, failed, pause).await?;
    let held = match &found {
        Ok(Some(target)) => Some(inbound::load(tx, &target.subject).await?),
        _ => None,
    };
    if !sessions::lock_verified_account(tx, account.id, account.verification_revision).await? {
        return Ok(Ingest::Fenced);
    }
    let target = match found {
        Ok(target) => target,
        Err(ResultPending) => return Ok(Ingest::ResultPending),
    };
    let (Some(target), Some(held)) = (target, held) else {
        return Ok(Ingest::Accepted);
    };
    if opted_out {
        opt_out(tx, &held, target.message).await?;
        return Ok(Ingest::Accepted);
    }
    let (status, from): (_, &[&str]) = match status {
        ReceiptStatus::Sent => return Ok(Ingest::Accepted),
        ReceiptStatus::Delivered => ("delivered", &["sent"]),
        ReceiptStatus::Read => ("read", &["sent", "delivered"]),
        ReceiptStatus::Failed => ("failed", &["sent", "delivered"]),
    };
    let moved = sessions::advance_delivery(tx, held.unit, target.message, status, from).await?;
    // A prompt that failed takes its session with it (spec §7.8), while it is still the one the
    // session waits on.
    let waited_on = held
        .current()
        .is_some_and(|row| row.provider_message_hash.as_deref() == Some(&hash[..]))
        || (target.role == "resume" && held.row.resume_pending);
    if moved && status == "failed" && waited_on {
        let now = sessions::database_now(tx).await?;
        delivery::fail(tx, &held, target.message, &target.role, now).await?;
    }
    Ok(Ingest::Accepted)
}

/// The provider's opt-out suppresses the address and ends the session, whichever message the
/// receipt is about (spec §6.1, ADR 0018 A4). An erased session has no address left to suppress.
async fn opt_out(tx: &mut TenantTx, held: &inbound::Held, message: Uuid) -> Result<(), DbError> {
    let now = sessions::database_now(tx).await?;
    let hash = sessions::send_facts(tx, held.unit, held.id)
        .await?
        .and_then(|facts| facts.address_hash)
        .and_then(|hash| <[u8; 32]>::try_from(hash).ok());
    if let Some(hash) = hash {
        sessions::lock_address(tx, &hash).await?;
        sessions::suppress(tx, held.channel, &hash, Some(held.unit), "provider", now).await?;
    }
    let from = ["sent", "delivered", "read", "failed"];
    if sessions::advance_delivery(tx, held.unit, message, "failed", &from).await? {
        sessions::set_delivery(tx, held.unit, message, "failed", Some("suppressed"), None).await?;
    }
    if held.status.is_open() {
        delivery::end(tx, held, SessionStatus::OptedOut, None, now).await?;
    }
    Ok(())
}
