//! The fixed webhook dispatch producer of the protected layout (ADR 0020 B3): the typed work
//! identity is the delivery ID, and the authority to enqueue it is a proof minted in the gate
//! operation's own transaction.

use std::time::Duration;

use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use sqlx::PgConnection;
use sqlx::postgres::types::PgInterval;
use uuid::Uuid;

use crate::db::DbError;
use crate::webhooks::{DISPATCH_QUEUE, DispatchInput, QueueFuture, WebhookQueue};

/// The protected [`WebhookQueue`]. Its MAC key is held by the trusted application process,
/// never by serving SQL. Only the webhook domain operations receive it, after they checked the
/// principal and wrote the delivery.
pub struct ProtectedWebhookQueue {
    installation_id: Uuid,
    generation: Uuid,
    key: [u8; 32],
}

impl std::fmt::Debug for ProtectedWebhookQueue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProtectedWebhookQueue")
            .field("installation_id", &self.installation_id)
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

impl ProtectedWebhookQueue {
    pub const fn new(installation_id: Uuid, generation: Uuid, key: [u8; 32]) -> Self {
        Self {
            installation_id,
            generation,
            key,
        }
    }

    fn proof(&self, login: &str, input: DispatchInput, transaction: &str) -> [u8; 32] {
        let installation = self.installation_id.to_string();
        let generation = self.generation.to_string();
        let organization = input.organization_id.to_string();
        let delivery = input.delivery_id.to_string();
        let fields = [
            "veytor.queue.webhook-dispatch.v1",
            installation.as_str(),
            generation.as_str(),
            login,
            organization.as_str(),
            DISPATCH_QUEUE,
            delivery.as_str(),
            transaction,
        ];
        let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(&self.key)
            .expect("HMAC accepts any key length");
        for field in fields {
            mac.update(&(field.len() as u32).to_be_bytes());
            mac.update(field.as_bytes());
        }
        mac.finalize().into_bytes().into()
    }
}

impl WebhookQueue for ProtectedWebhookQueue {
    fn enqueue<'a>(
        &'a self,
        connection: &'a mut PgConnection,
        input: &'a DispatchInput,
        delay: Duration,
    ) -> QueueFuture<'a> {
        Box::pin(async move {
            let (transaction, login): (String, String) =
                sqlx::query_as("SELECT pg_current_xact_id()::text, session_user::text")
                    .fetch_one(&mut *connection)
                    .await?;
            let proof = self.proof(&login, *input, &transaction);
            sqlx::query("SELECT queue_runtime.authorize_webhook_dispatch($1,$2,$3,$4)")
                .bind(input.organization_id)
                .bind(input.delivery_id)
                .bind(self.generation)
                .bind(proof.as_slice())
                .execute(&mut *connection)
                .await?;
            let delay = PgInterval {
                months: 0,
                days: 0,
                microseconds: i64::try_from(delay.as_micros())
                    .map_err(|_| DbError::Query("a webhook retry delay is out of range".into()))?,
            };
            sqlx::query("SELECT queue_runtime.enqueue_webhook_dispatch($1,$2,$3)")
                .bind(input.organization_id)
                .bind(input.delivery_id)
                .bind(delay)
                .execute(connection)
                .await?;
            Ok(())
        })
    }
}

/// Known answers of stored or sent digests: a change of the hash libraries must not change them.
#[cfg(test)]
mod known_answers {
    use super::*;

    #[test]
    fn the_dispatch_proof_is_fixed() {
        let queue = ProtectedWebhookQueue::new(
            Uuid::from_u128(1),
            Uuid::from_u128(2),
            std::array::from_fn(|index| index as u8),
        );
        let input = DispatchInput {
            organization_id: Uuid::from_u128(3),
            delivery_id: Uuid::from_u128(4),
        };
        assert_eq!(
            hex::encode(queue.proof("queue_producer", input, "987654")),
            "beafde7a1f351b832ceb370c51c91b34c5decb4e6f32a0f991cb14ffacd89bc0"
        );
    }
}
