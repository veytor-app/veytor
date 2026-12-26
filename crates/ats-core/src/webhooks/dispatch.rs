//! Delivery attempts: claim, admit, send, write (ADR 0020 B3), the recovery of lost attempts,
//! and the 30-day sweep.

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use jiff::Timestamp;
use serde::Serialize;
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use super::endpoints::secret_context;
use super::places::{Place, Places};
use super::settings::{Target, WebhookSettings};
use super::signing::{MAX_ATTEMPTS, retry_delay, signature};
use super::transport::{Admission, Attempt, Outcome, SendError, WebhookTransport};
use super::{DispatchInput, TEST_EVENT, WebhookQueue};
use crate::ai::Clock;
use crate::db::DbError;
use crate::ids::{OrganizationId, WebhookDeliveryId, WebhookEndpointId};
use crate::repo::webhooks as repository;
use crate::repo::webhooks::{AttemptResult, EndpointRow, EventRow, timestamp};
use crate::secrets::SecretKeys;
use crate::tenancy::{SystemTx, TenantScope, TenantTx};

/// How long a claim lasts: a lost attempt is retried after it.
pub const CLAIM: Duration = Duration::from_secs(15 * 60);
/// One attempt, from name resolution to the end of the response.
pub const ATTEMPT_BUDGET: Duration = Duration::from_secs(10);
/// How long a delivery may be overdue before recovery enqueues it again.
const OVERDUE_AFTER: Duration = Duration::from_secs(15 * 60);
/// How long events and their deliveries are kept.
pub const RETENTION: Duration = Duration::from_secs(30 * 24 * 60 * 60);
const BATCH: i64 = 500;
/// How long a task waits that found no place.
pub const PUT_BACK: Duration = Duration::from_secs(5);

/// The body of spec §7.6. The same event always serializes to the same bytes.
#[derive(Serialize)]
struct Payload<'a> {
    id: Uuid,
    r#type: &'a str,
    created_at: String,
    organization_id: Uuid,
    business_unit_id: Option<Uuid>,
    data: &'a Value,
}

fn body(organization: OrganizationId, event: &EventRow) -> Vec<u8> {
    serde_json::to_vec(&Payload {
        id: event.id,
        r#type: &event.r#type,
        created_at: timestamp(event.created_at).to_string(),
        organization_id: organization.as_uuid(),
        business_unit_id: event.business_unit_id,
        data: &event.data,
    })
    .expect("IDs, strings, and JSON values serialize")
}

/// An attempt that could not be made. The claim then expires, which counts it as failed.
#[derive(Debug, thiserror::Error)]
pub enum DispatchError {
    #[error(transparent)]
    Db(#[from] DbError),
    #[error("the webhook signing secret could not be read")]
    Secret,
}

struct Claimed {
    token: Uuid,
    attempt: i32,
    endpoint: EndpointRow,
    event: EventRow,
    /// Held until the attempt ends.
    _place: Place,
}

/// Why admission refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refusal {
    /// The claim is too close to its end: the delivery is left to be claimed again.
    Expiring,
    /// The delivery or its endpoint no longer qualifies.
    Cancelled,
    UrlChanged,
}

struct Gate<'a> {
    dispatcher: &'a Dispatcher,
    scope: &'a TenantScope,
    delivery: WebhookDeliveryId,
    claimed: &'a Claimed,
    url: &'a str,
    since_claim: Instant,
    remaining: Duration,
    refusal: Mutex<Option<Refusal>>,
}

impl Gate<'_> {
    async fn check(&self) -> Result<(), Refusal> {
        let elapsed = (self.dispatcher.monotonic)().saturating_duration_since(self.since_claim);
        if elapsed + self.remaining >= CLAIM {
            return Err(Refusal::Expiring);
        }
        // A read that cannot be made never admits.
        let (delivery, endpoint) = self.read().await.map_err(|_| Refusal::Expiring)?;
        let (Some(delivery), Some(endpoint)) = (delivery, endpoint) else {
            return Err(Refusal::Cancelled);
        };
        let test = delivery.event_type == TEST_EVENT;
        if delivery.status != "pending"
            || delivery.claim_token != Some(self.claimed.token)
            || !(endpoint.enabled || test)
        {
            return Err(Refusal::Cancelled);
        }
        if endpoint.url != self.url {
            return Err(Refusal::UrlChanged);
        }
        Ok(())
    }

    async fn read(
        &self,
    ) -> Result<(Option<repository::DeliveryRow>, Option<EndpointRow>), DbError> {
        let mut tx = TenantTx::begin_read_committed(&self.dispatcher.pool, self.scope).await?;
        let delivery = repository::get_delivery(&mut tx, self.delivery).await?;
        let endpoint = repository::get_endpoint(
            &mut tx,
            WebhookEndpointId::from_uuid(self.claimed.endpoint.id),
        )
        .await?;
        tx.commit().await?;
        Ok((delivery, endpoint))
    }
}

impl Admission for Gate<'_> {
    fn admit<'a>(&'a self) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
        Box::pin(async move {
            let refusal = self.check().await.err();
            *self.refusal.lock().expect("not poisoned") = refusal;
            refusal.is_none()
        })
    }
}

/// Makes the attempts of one deployment.
#[derive(Clone)]
pub struct Dispatcher {
    pub pool: PgPool,
    pub keys: Option<Arc<SecretKeys>>,
    pub settings: Arc<WebhookSettings>,
    pub clock: Arc<dyn Clock>,
    pub transport: Arc<dyn WebhookTransport>,
    pub queue: Arc<dyn WebhookQueue>,
    pub lock_timeout: Duration,
    /// Measures an attempt against its claim: `Instant::now`, except in tests.
    pub monotonic: Arc<dyn Fn() -> Instant + Send + Sync>,
    /// The share of the 20% retry jitter: random, except in tests.
    pub jitter: Arc<dyn Fn() -> u16 + Send + Sync>,
    /// The places of this process: every clone shares them.
    pub places: Places,
}

impl Dispatcher {
    /// A random jitter share.
    pub fn random_jitter() -> u16 {
        let random = Uuid::new_v4().into_bytes();
        u16::from_le_bytes([random[0], random[1]])
    }

    /// Makes one attempt of a delivery that is due and unclaimed; otherwise does nothing.
    pub async fn attempt(&self, input: DispatchInput) -> Result<(), DispatchError> {
        let scope = TenantScope::new(OrganizationId::from_uuid(input.organization_id));
        let delivery = WebhookDeliveryId::from_uuid(input.delivery_id);
        let since_claim = (self.monotonic)();
        let Some(claimed) = self.claim(&scope, delivery).await? else {
            return Ok(());
        };
        let started = (self.monotonic)();
        let mut url = claimed.endpoint.url.clone();
        let mut restarted = false;
        let outcome = loop {
            let remaining = ATTEMPT_BUDGET
                .saturating_sub((self.monotonic)().saturating_duration_since(started));
            let Ok(target) = self.settings.check(&url) else {
                break Outcome::Failed(SendError::BlockedAddress);
            };
            if remaining.is_zero() {
                break Outcome::Failed(SendError::Timeout);
            }
            let attempt = self.prepare(&scope, delivery, &claimed, target, remaining)?;
            let gate = Gate {
                dispatcher: self,
                scope: &scope,
                delivery,
                claimed: &claimed,
                url: &url,
                since_claim,
                remaining,
                refusal: Mutex::new(None),
            };
            let outcome = self.transport.send(&attempt, &gate).await;
            if outcome != Outcome::NotAdmitted {
                break outcome;
            }
            let refusal = *gate.refusal.lock().expect("not poisoned");
            match refusal {
                Some(Refusal::UrlChanged) if !restarted => {
                    restarted = true;
                    let mut tx = TenantTx::begin(&self.pool, &scope).await?;
                    let endpoint = repository::get_endpoint(
                        &mut tx,
                        WebhookEndpointId::from_uuid(claimed.endpoint.id),
                    )
                    .await?;
                    tx.commit().await?;
                    match endpoint {
                        Some(endpoint) => url = endpoint.url,
                        None => return Ok(()),
                    }
                }
                Some(Refusal::Cancelled) => break Outcome::NotAdmitted,
                _ => return Ok(()),
            }
        };
        self.write(&scope, delivery, &claimed, outcome).await?;
        Ok(())
    }

    fn prepare(
        &self,
        scope: &TenantScope,
        delivery: WebhookDeliveryId,
        claimed: &Claimed,
        target: Target,
        budget: Duration,
    ) -> Result<Attempt, DispatchError> {
        let organization = scope.organization_id();
        let body = body(organization, &claimed.event);
        // The plaintext lives only for the signature.
        let signature = {
            let secret = self
                .keys
                .as_ref()
                .ok_or(DispatchError::Secret)?
                .decrypt(
                    &claimed.endpoint.secret_ciphertext,
                    &secret_context(
                        organization,
                        WebhookEndpointId::from_uuid(claimed.endpoint.id),
                    ),
                )
                .map_err(|_| DispatchError::Secret)?;
            signature(secret.expose(), self.clock.now().as_second(), &body)
        };
        Ok(Attempt {
            target,
            headers: vec![
                ("content-type", "application/json".to_owned()),
                ("user-agent", "Veytor-Webhooks/1".to_owned()),
                ("x-veytor-event", claimed.event.r#type.clone()),
                ("x-veytor-delivery", delivery.to_string()),
                ("x-veytor-signature", signature),
            ],
            body,
            budget,
        })
    }

    async fn claim(
        &self,
        scope: &TenantScope,
        id: WebhookDeliveryId,
    ) -> Result<Option<Claimed>, DbError> {
        let mut tx = TenantTx::begin_guarded(&self.pool, scope, self.lock_timeout).await?;
        let now = self.clock.now();
        let Some(delivery) = repository::lock_delivery(&mut tx, id).await? else {
            return Ok(None);
        };
        let due = delivery.status == "pending"
            && delivery
                .next_attempt_at
                .is_some_and(|at| timestamp(at) <= now)
            && delivery.claimed_until.is_none_or(|at| timestamp(at) <= now);
        if !due {
            // The queue counts a delay from its own transaction and clock, so a task can come
            // early. It is used up: queue it again for the rest of the wait.
            if delivery.status == "pending"
                && delivery.claimed_until.is_none_or(|at| timestamp(at) <= now)
                && let Some(at) = delivery.next_attempt_at.map(timestamp)
                && at > now
            {
                let input = DispatchInput {
                    organization_id: scope.organization_id().as_uuid(),
                    delivery_id: id.as_uuid(),
                };
                let rest = whole_millis(at.duration_since(now).unsigned_abs());
                self.queue.enqueue(tx.conn(), &input, rest).await?;
                tx.commit().await?;
            }
            return Ok(None);
        }
        if delivery.attempts >= MAX_ATTEMPTS {
            repository::exhaust(&mut tx, id).await?;
            tx.commit().await?;
            return Ok(None);
        }
        let endpoint_id = WebhookEndpointId::from_uuid(delivery.endpoint_id);
        // Before the claim: a delivery with no place only gets a new task and its time, so that
        // recovery does not take it for lost.
        let Some(place) = self.places.take(scope.organization_id(), endpoint_id) else {
            let input = DispatchInput {
                organization_id: scope.organization_id().as_uuid(),
                delivery_id: id.as_uuid(),
            };
            repository::postpone(&mut tx, id, after(now, PUT_BACK)).await?;
            self.queue.enqueue(tx.conn(), &input, PUT_BACK).await?;
            tx.commit().await?;
            return Ok(None);
        };
        let token = Uuid::new_v4();
        let attempt = repository::claim(&mut tx, id, token, after(now, CLAIM), now).await?;
        let endpoint = repository::get_endpoint(&mut tx, endpoint_id).await?;
        let event = repository::get_event(&mut tx, delivery.event_id).await?;
        let (Some(endpoint), Some(event)) = (endpoint, event) else {
            return Ok(None);
        };
        tx.commit().await?;
        Ok(Some(Claimed {
            token,
            attempt,
            endpoint,
            event,
            _place: place,
        }))
    }

    async fn write(
        &self,
        scope: &TenantScope,
        id: WebhookDeliveryId,
        claimed: &Claimed,
        outcome: Outcome,
    ) -> Result<(), DbError> {
        let mut tx = TenantTx::begin_guarded(&self.pool, scope, self.lock_timeout).await?;
        let now = self.clock.now();
        let (result, delay) = self.result(claimed.attempt, outcome, now);
        if repository::write_result(&mut tx, id, claimed.token, result).await?
            && let Some(delay) = delay
        {
            let input = DispatchInput {
                organization_id: scope.organization_id().as_uuid(),
                delivery_id: id.as_uuid(),
            };
            self.queue.enqueue(tx.conn(), &input, delay).await?;
        }
        tx.commit().await
    }

    /// The row an outcome leaves, and the wait before the next attempt when one is due.
    fn result(
        &self,
        attempt: i32,
        outcome: Outcome,
        now: Timestamp,
    ) -> (AttemptResult, Option<Duration>) {
        let failed = AttemptResult {
            status: "failed",
            next_attempt_at: None,
            last_status_code: None,
            last_error: None,
            succeeded_at: None,
        };
        let (mut result, retry, retry_after) = match outcome {
            Outcome::Response {
                status,
                retry_after,
            } => {
                let result = AttemptResult {
                    last_status_code: Some(i32::from(status)),
                    ..failed
                };
                match status {
                    200..=299 => (
                        AttemptResult {
                            status: "succeeded",
                            succeeded_at: Some(now),
                            ..result
                        },
                        false,
                        None,
                    ),
                    300..=399 => (
                        AttemptResult {
                            last_error: Some("redirect"),
                            ..result
                        },
                        false,
                        None,
                    ),
                    _ => (
                        AttemptResult {
                            last_error: Some("http_status"),
                            ..result
                        },
                        matches!(status, 408 | 429 | 500..=599),
                        retry_after
                            .filter(|_| status == 429)
                            .and_then(|value| parse_retry_after(&value, now)),
                    ),
                }
            }
            Outcome::Failed(error) => (
                AttemptResult {
                    last_error: Some(error.as_str()),
                    ..failed
                },
                error != SendError::BlockedAddress,
                None,
            ),
            Outcome::NotAdmitted => (
                AttemptResult {
                    status: "cancelled",
                    ..failed
                },
                false,
                None,
            ),
        };
        if !retry || attempt >= MAX_ATTEMPTS {
            return (result, None);
        }
        let delay = retry_delay(attempt, (self.jitter)(), retry_after);
        result.status = "pending";
        result.next_attempt_at = Some(after(now, delay));
        (result, Some(delay))
    }
}

/// Rounded up to the queue's precision, so that a task does not come early again.
fn whole_millis(wait: Duration) -> Duration {
    let millis = wait.as_micros().div_ceil(1000);
    Duration::from_millis(u64::try_from(millis).unwrap_or(u64::MAX))
}

fn after(at: Timestamp, wait: Duration) -> Timestamp {
    let micros = i64::try_from(wait.as_micros()).unwrap_or(i64::MAX);
    timestamp(at.as_microsecond().saturating_add(micros))
}

fn before(at: Timestamp, span: Duration) -> Timestamp {
    let micros = i64::try_from(span.as_micros()).unwrap_or(i64::MAX);
    timestamp(at.as_microsecond().saturating_sub(micros))
}

/// Seconds, or an HTTP date.
fn parse_retry_after(value: &str, now: Timestamp) -> Option<Duration> {
    let value = value.trim();
    if let Ok(seconds) = value.parse::<u64>() {
        return Some(Duration::from_secs(seconds));
    }
    let at = jiff::fmt::rfc2822::DateTimeParser::new()
        .parse_timestamp(value)
        .ok()?;
    u64::try_from(at.as_second() - now.as_second())
        .ok()
        .map(Duration::from_secs)
}

async fn organizations(pool: &PgPool) -> Result<Vec<Uuid>, DbError> {
    let mut tx = SystemTx::begin(pool).await?;
    let ids = sqlx::query_scalar("SELECT id FROM organizations ORDER BY id")
        .fetch_all(tx.conn())
        .await?;
    tx.commit().await?;
    Ok(ids)
}

/// Enqueues again each pending delivery whose task was lost: overdue by more than 15 minutes
/// with no live claim. Returns how many.
pub async fn recover(
    pool: &PgPool,
    clock: &dyn Clock,
    queue: &dyn WebhookQueue,
    lock_timeout: Duration,
) -> Result<usize, DbError> {
    let mut enqueued = 0;
    for organization in organizations(pool).await? {
        let scope = TenantScope::new(OrganizationId::from_uuid(organization));
        let mut tx = TenantTx::begin_guarded(pool, &scope, lock_timeout).await?;
        let now = clock.now();
        let lost = repository::overdue(&mut tx, before(now, OVERDUE_AFTER), now, BATCH).await?;
        for delivery in &lost {
            let input = DispatchInput {
                organization_id: organization,
                delivery_id: delivery.as_uuid(),
            };
            queue.enqueue(tx.conn(), &input, Duration::ZERO).await?;
        }
        tx.commit().await?;
        enqueued += lost.len();
    }
    Ok(enqueued)
}

/// Deletes events older than 30 days with their deliveries, in batches. Returns how many events.
pub async fn purge(pool: &PgPool, clock: &dyn Clock) -> Result<u64, DbError> {
    let cutoff = before(clock.now(), RETENTION);
    let mut deleted = 0;
    for organization in organizations(pool).await? {
        let scope = TenantScope::new(OrganizationId::from_uuid(organization));
        loop {
            let mut tx = TenantTx::begin(pool, &scope).await?;
            let batch = repository::purge_events(&mut tx, cutoff, BATCH).await?;
            tx.commit().await?;
            deleted += batch;
            if batch < BATCH.unsigned_abs() {
                break;
            }
        }
    }
    Ok(deleted)
}
