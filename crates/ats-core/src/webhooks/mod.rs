//! Signed webhooks for the human gates (MCP and webhooks spec §6.4 to §6.7; ADR 0020 B3 to B5):
//! the outbox ([`emit`]), the endpoints ([`endpoints`]), and the dispatcher ([`dispatch`]).
//!
//! Nothing here logs, returns in an error, or puts in a job a URL, a secret, or a response.

pub mod address;
pub mod dispatch;
pub mod endpoints;
pub mod places;
pub mod settings;
pub mod signing;
pub mod transport;

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::db::DbError;
use crate::ids::{
    BusinessUnitId, JobApprovalId, JobId, UserId, WebhookDeliveryId, WebhookEndpointId,
    WebhookEventId,
};
use crate::repo::webhooks as repository;
use crate::tenancy::TenantTx;

/// Underway queue of delivery attempts (ADR 0020 B3).
pub const DISPATCH_QUEUE: &str = "webhooks.dispatch";

/// The events an endpoint can subscribe to.
pub const SUBSCRIBABLE_EVENTS: [&str; 3] = [
    "job.approval_requested",
    "shortlist.ready_for_review",
    "offer.approval_requested",
];

/// The event of the settings page. It is sent on request and never subscribed to.
pub const TEST_EVENT: &str = "webhook.test";

/// A queued attempt: IDs only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DispatchInput {
    pub organization_id: Uuid,
    pub delivery_id: Uuid,
}

pub type QueueFuture<'a> = Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>>;

/// Enqueues an attempt on the caller's own transaction, to run after `delay`.
pub trait WebhookQueue: Send + Sync {
    fn enqueue<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a DispatchInput,
        delay: Duration,
    ) -> QueueFuture<'a>;
}

/// A gate change that endpoints are told about. A variant holds only the IDs, statuses, and
/// counts of spec §7.6, so no event can carry candidate data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GateEvent {
    JobApprovalRequested {
        business_unit_id: BusinessUnitId,
        job_id: JobId,
        approval_id: JobApprovalId,
        /// `None` when an API key submitted the job.
        submitted_by_user_id: Option<UserId>,
    },
}

impl GateEvent {
    pub const fn event_type(&self) -> &'static str {
        match self {
            Self::JobApprovalRequested { .. } => "job.approval_requested",
        }
    }

    const fn business_unit_id(&self) -> BusinessUnitId {
        match self {
            Self::JobApprovalRequested {
                business_unit_id, ..
            } => *business_unit_id,
        }
    }

    fn data(&self) -> Value {
        match self {
            Self::JobApprovalRequested {
                job_id,
                approval_id,
                submitted_by_user_id,
                ..
            } => json!({
                "job_id": job_id,
                "approval_id": approval_id,
                "submitted_by_user_id": submitted_by_user_id,
            }),
        }
    }
}

/// Writes the event and one delivery per subscribed, enabled endpoint, and enqueues their
/// attempts, in the gate change's own transaction. Call it last: webhook rows come last in the
/// lock order. With no subscribed endpoint it writes nothing.
pub async fn emit(
    tx: &mut TenantTx,
    queue: &dyn WebhookQueue,
    event: GateEvent,
    now: Timestamp,
) -> Result<(), DbError> {
    let endpoints = repository::lock_subscribers(tx, event.event_type()).await?;
    if endpoints.is_empty() {
        return Ok(());
    }
    let id = WebhookEventId::new();
    repository::insert_event(
        tx,
        id,
        Some(event.business_unit_id()),
        event.event_type(),
        &event.data(),
        now,
    )
    .await?;
    for endpoint in endpoints {
        deliver(tx, queue, endpoint, id.as_uuid(), None, now).await?;
    }
    Ok(())
}

/// One pending delivery of `event` to `endpoint`, with its attempt enqueued.
async fn deliver(
    tx: &mut TenantTx,
    queue: &dyn WebhookQueue,
    endpoint: WebhookEndpointId,
    event: Uuid,
    redelivery_of: Option<WebhookDeliveryId>,
    now: Timestamp,
) -> Result<WebhookDeliveryId, DbError> {
    let id = WebhookDeliveryId::new();
    repository::insert_delivery(tx, id, endpoint, event, redelivery_of, now).await?;
    let input = DispatchInput {
        organization_id: tx.organization_id().as_uuid(),
        delivery_id: id.as_uuid(),
    };
    queue.enqueue(tx.conn(), &input, Duration::ZERO).await?;
    Ok(id)
}
