//! An organization's webhook endpoints, their test events, and their delivery log (MCP and
//! webhooks spec §7.5). Each write locks the endpoint row first, then its deliveries, and
//! appends its audit row, which never holds the URL or the secret.

use jiff::Timestamp;
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::json;
use uuid::Uuid;

use super::settings::{UrlRule, WebhookSettings};
use super::{SUBSCRIBABLE_EVENTS, TEST_EVENT, WebhookQueue, deliver};
use crate::auth::api_keys::base32;
use crate::business_units::FieldIssue;
use crate::db::DbError;
use crate::ids::{OrganizationId, UserId, WebhookDeliveryId, WebhookEndpointId, WebhookEventId};
use crate::privacy::audit::{Actor, AuditEvent, NewAuditEntry, Subject, TraceId};
use crate::repo;
use crate::repo::webhooks::{self as repository, DeliveryRow, EndpointFields, EndpointRow};
use crate::secret::Secret;
use crate::secrets::{EncryptError, SecretContext, SecretKeys};
use crate::tenancy::TenantTx;

/// The most endpoints one organization has.
pub const MAX_ENDPOINTS: i64 = 10;
pub const MAX_DESCRIPTION_CHARS: usize = 200;

/// Where an endpoint's secret is stored: it decrypts only in that endpoint's row.
pub fn secret_context(organization_id: OrganizationId, id: WebhookEndpointId) -> SecretContext {
    SecretContext {
        organization_id,
        table: "webhook_endpoints",
        column: "secret_ciphertext",
        row_id: Some(id.as_uuid()),
    }
}

/// Who changes an endpoint, and when. Only a user does.
#[derive(Debug, Clone)]
pub struct Context {
    pub by: UserId,
    pub trace_id: Option<TraceId>,
    pub now: Timestamp,
}

#[derive(Debug, thiserror::Error)]
pub enum EndpointError {
    #[error("the webhook endpoint was not found")]
    NotFound,
    #[error("the organization has the most endpoints it can have")]
    Limit,
    #[error("the endpoint is invalid")]
    Invalid(Vec<FieldIssue>),
    #[error("the webhook URL was rejected")]
    Url(UrlRule),
    #[error("secret encryption is not configured")]
    EncryptionNotConfigured,
    #[error("the delivery is still pending")]
    StillPending,
    #[error("the webhook endpoint is disabled")]
    Disabled,
    #[error(transparent)]
    Encrypt(#[from] EncryptError),
    #[error(transparent)]
    Db(#[from] DbError),
}

/// A new endpoint as a person submits it.
#[derive(Clone)]
pub struct NewEndpoint {
    pub url: String,
    pub description: Option<String>,
    pub events: Vec<String>,
    pub enabled: bool,
}

/// The fields a change names. `description` distinguishes "leave it" from "clear it".
#[derive(Clone, Default)]
pub struct EndpointChange {
    pub url: Option<String>,
    pub description: Option<Option<String>>,
    pub events: Option<Vec<String>>,
    pub enabled: Option<bool>,
}

fn checked_events(events: &[String]) -> Result<Vec<String>, FieldIssue> {
    let chosen: Vec<String> = SUBSCRIBABLE_EVENTS
        .into_iter()
        .filter(|known| events.iter().any(|event| event == known))
        .map(str::to_owned)
        .collect();
    let all_known = events
        .iter()
        .all(|event| SUBSCRIBABLE_EVENTS.contains(&event.as_str()));
    if chosen.is_empty() || !all_known {
        return Err(FieldIssue {
            pointer: "/events",
            code: "events.invalid",
            message: "Choose at least one of the supported events.",
        });
    }
    Ok(chosen)
}

fn checked_description(description: Option<String>) -> Result<Option<String>, FieldIssue> {
    let description = description
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty());
    if description
        .as_ref()
        .is_some_and(|text| text.chars().count() > MAX_DESCRIPTION_CHARS)
    {
        return Err(FieldIssue {
            pointer: "/description",
            code: "description.too_long",
            message: "Enter a description of at most 200 characters.",
        });
    }
    Ok(description)
}

/// `whsec_` and 32 random bytes in lowercase base32, with its ciphertext for `id`.
fn new_secret(
    keys: Option<&SecretKeys>,
    organization: OrganizationId,
    id: WebhookEndpointId,
) -> Result<(Secret<String>, Vec<u8>), EndpointError> {
    let keys = keys.ok_or(EndpointError::EncryptionNotConfigured)?;
    let mut bytes = [0u8; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| EncryptError)?;
    let secret = Secret::new(format!("whsec_{}", base32(&bytes)));
    let ciphertext = keys.encrypt(
        secret.expose().as_bytes(),
        &secret_context(organization, id),
    )?;
    Ok((secret, ciphertext))
}

async fn audit(
    tx: &mut TenantTx,
    ctx: &Context,
    id: WebhookEndpointId,
    event: AuditEvent,
) -> Result<(), DbError> {
    repo::audit_logs::append(
        tx,
        &NewAuditEntry {
            business_unit_id: None,
            actor: Actor::User(ctx.by),
            subject: Subject::WebhookEndpoint(id),
            event,
            trace_id: ctx.trace_id.clone(),
            occurred_at: ctx.now,
        },
    )
    .await?;
    Ok(())
}

async fn locked(tx: &mut TenantTx, id: WebhookEndpointId) -> Result<EndpointRow, EndpointError> {
    repository::lock_endpoint(tx, id)
        .await?
        .ok_or(EndpointError::NotFound)
}

/// Creates an endpoint. The secret is returned here and by [`rotate_secret`] only.
pub async fn create(
    tx: &mut TenantTx,
    ctx: &Context,
    keys: Option<&SecretKeys>,
    settings: &WebhookSettings,
    new: NewEndpoint,
) -> Result<(EndpointRow, Secret<String>), EndpointError> {
    let events = checked_events(&new.events);
    let description = checked_description(new.description);
    let (events, description) = match (events, description) {
        (Ok(events), Ok(description)) => (events, description),
        (events, description) => {
            return Err(EndpointError::Invalid(
                [events.err(), description.err()]
                    .into_iter()
                    .flatten()
                    .collect(),
            ));
        }
    };
    let target = settings.check(&new.url).map_err(EndpointError::Url)?;
    let id = WebhookEndpointId::new();
    let (secret, ciphertext) = new_secret(keys, tx.organization_id(), id)?;
    // Serializes creations, so two cannot both take the last place.
    repo::organizations::lock(tx).await?;
    if repository::count_endpoints(tx).await? >= MAX_ENDPOINTS {
        return Err(EndpointError::Limit);
    }
    let fields = EndpointFields {
        url: target.as_str(),
        description: description.as_deref(),
        events: &events,
        enabled: new.enabled,
    };
    let row = repository::insert_endpoint(tx, id, fields, &ciphertext, ctx.by, ctx.now).await?;
    audit(tx, ctx, id, AuditEvent::WebhookEndpointCreated).await?;
    Ok((row, secret))
}

pub async fn list(tx: &mut TenantTx) -> Result<Vec<EndpointRow>, DbError> {
    repository::list_endpoints(tx).await
}

pub async fn get(tx: &mut TenantTx, id: WebhookEndpointId) -> Result<EndpointRow, EndpointError> {
    repository::get_endpoint(tx, id)
        .await?
        .ok_or(EndpointError::NotFound)
}

/// Changes the named fields. Disabling cancels the pending deliveries.
pub async fn update(
    tx: &mut TenantTx,
    ctx: &Context,
    settings: &WebhookSettings,
    id: WebhookEndpointId,
    change: EndpointChange,
) -> Result<EndpointRow, EndpointError> {
    let current = locked(tx, id).await?;
    let mut issues = Vec::new();
    let events = match change.events.as_deref().map(checked_events) {
        Some(Ok(events)) => events,
        Some(Err(issue)) => {
            issues.push(issue);
            Vec::new()
        }
        None => current.events.clone(),
    };
    let description = match change.description.map(checked_description) {
        Some(Ok(description)) => description,
        Some(Err(issue)) => {
            issues.push(issue);
            None
        }
        None => current.description.clone(),
    };
    if !issues.is_empty() {
        return Err(EndpointError::Invalid(issues));
    }
    let url = match change.url {
        Some(url) => settings
            .check(&url)
            .map_err(EndpointError::Url)?
            .as_str()
            .to_owned(),
        None => current.url.clone(),
    };
    let enabled = change.enabled.unwrap_or(current.enabled);
    let changed: Vec<&'static str> = [
        ("url", url != current.url),
        ("description", description != current.description),
        ("events", events != current.events),
        ("enabled", enabled != current.enabled),
    ]
    .into_iter()
    .filter_map(|(name, changed)| changed.then_some(name))
    .collect();
    if changed.is_empty() {
        return Ok(current);
    }
    let fields = EndpointFields {
        url: &url,
        description: description.as_deref(),
        events: &events,
        enabled,
    };
    let row = repository::update_endpoint(tx, id, fields, ctx.by, ctx.now).await?;
    // Only the change to disabled: a disabled endpoint can hold a pending test delivery.
    if current.enabled && !enabled {
        repository::cancel_pending(tx, id).await?;
    }
    audit(
        tx,
        ctx,
        id,
        AuditEvent::WebhookEndpointUpdated { fields: changed },
    )
    .await?;
    Ok(row)
}

/// Deletes the endpoint with its deliveries.
pub async fn delete(
    tx: &mut TenantTx,
    ctx: &Context,
    id: WebhookEndpointId,
) -> Result<(), EndpointError> {
    locked(tx, id).await?;
    repository::delete_endpoint(tx, id).await?;
    audit(tx, ctx, id, AuditEvent::WebhookEndpointDeleted).await?;
    Ok(())
}

/// Replaces the secret at once: the next attempt of every pending delivery uses the new one.
pub async fn rotate_secret(
    tx: &mut TenantTx,
    ctx: &Context,
    keys: Option<&SecretKeys>,
    id: WebhookEndpointId,
) -> Result<(EndpointRow, Secret<String>), EndpointError> {
    locked(tx, id).await?;
    let (secret, ciphertext) = new_secret(keys, tx.organization_id(), id)?;
    let row = repository::rotate_secret(tx, id, &ciphertext, ctx.by, ctx.now)
        .await?
        .ok_or(EndpointError::NotFound)?;
    audit(tx, ctx, id, AuditEvent::WebhookEndpointSecretRotated).await?;
    Ok((row, secret))
}

/// Sends a `webhook.test` event to this endpoint, also when it is disabled.
pub async fn send_test(
    tx: &mut TenantTx,
    ctx: &Context,
    queue: &dyn WebhookQueue,
    id: WebhookEndpointId,
) -> Result<WebhookDeliveryId, EndpointError> {
    locked(tx, id).await?;
    let event = WebhookEventId::new();
    repository::insert_event(
        tx,
        event,
        None,
        TEST_EVENT,
        &json!({ "endpoint_id": id }),
        ctx.now,
    )
    .await?;
    let delivery = deliver(tx, queue, id, event.as_uuid(), None, ctx.now).await?;
    audit(
        tx,
        ctx,
        id,
        AuditEvent::WebhookEndpointTestSent {
            delivery_id: delivery,
        },
    )
    .await?;
    Ok(delivery)
}

/// A new delivery of the same event, with the same body. A disabled endpoint takes only a
/// test event again, as [`send_test`] does: any other delivery would be cancelled.
pub async fn redeliver(
    tx: &mut TenantTx,
    ctx: &Context,
    queue: &dyn WebhookQueue,
    id: WebhookEndpointId,
    original: WebhookDeliveryId,
) -> Result<WebhookDeliveryId, EndpointError> {
    let endpoint = locked(tx, id).await?;
    let delivery = repository::get_delivery(tx, original)
        .await?
        .filter(|delivery| delivery.endpoint_id == id.as_uuid())
        .ok_or(EndpointError::NotFound)?;
    if !endpoint.enabled && delivery.event_type != TEST_EVENT {
        return Err(EndpointError::Disabled);
    }
    if delivery.status == "pending" {
        return Err(EndpointError::StillPending);
    }
    let new = deliver(tx, queue, id, delivery.event_id, Some(original), ctx.now).await?;
    audit(
        tx,
        ctx,
        id,
        AuditEvent::WebhookDeliveryRedelivered {
            delivery_id: new,
            redelivery_of: original,
        },
    )
    .await?;
    Ok(new)
}

/// One page of the delivery log, newest first.
pub async fn deliveries(
    tx: &mut TenantTx,
    id: WebhookEndpointId,
    status: Option<&str>,
    before: Option<(Timestamp, Uuid)>,
    limit: i64,
) -> Result<Vec<DeliveryRow>, EndpointError> {
    get(tx, id).await?;
    Ok(repository::list_deliveries(tx, id, status, before, limit).await?)
}
