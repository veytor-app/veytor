//! The reading of a verified WhatsApp webhook body (spec §7.6). Call it only after
//! [`verify_signature`](super::whatsapp_signature::verify_signature). Anything that is not for
//! the account, or that cannot be read, is left out: the provider would only send it again.

use std::time::Duration;

use jiff::Timestamp;
use serde_json::Value;

use super::whatsapp_cloud::OPTED_OUT_CODE;
use crate::messaging::inbound::{Content, InboundEvent};
use crate::secret::Secret;

/// What the provider reports about a message the account sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReceiptStatus {
    Sent,
    Delivered,
    Read,
    Failed,
}

impl ReceiptStatus {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "sent" => Some(Self::Sent),
            "delivered" => Some(Self::Delivered),
            "read" => Some(Self::Read),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }
}

/// One event of a webhook, in the order the body lists them.
pub enum Event {
    Message(InboundEvent),
    Receipt {
        provider_message_id: Secret<String>,
        status: ReceiptStatus,
        /// The provider reports that the person opted out of the business's messages.
        opted_out: bool,
    },
}

fn items<'a>(value: &'a Value, member: &str) -> impl Iterator<Item = &'a Value> {
    value[member].as_array().into_iter().flatten()
}

fn secret(value: &Value) -> Option<Secret<String>> {
    value
        .as_str()
        .filter(|text| !text.is_empty())
        .map(|text| Secret::new(text.to_owned()))
}

/// The events of `body` for the account of the business account `provider_account_id` and the
/// phone number `sender_id`.
pub fn parse(body: &[u8], provider_account_id: &str, sender_id: &str) -> Vec<Event> {
    let Ok(root) = serde_json::from_slice::<Value>(body) else {
        return Vec::new();
    };
    let values = items(&root, "entry")
        .filter(|entry| entry["id"].as_str() == Some(provider_account_id))
        .flat_map(|entry| items(entry, "changes"))
        .map(|change| &change["value"])
        .filter(|value| value["metadata"]["phone_number_id"].as_str() == Some(sender_id));
    let mut events = Vec::new();
    for value in values {
        events.extend(items(value, "messages").filter_map(message));
        events.extend(items(value, "statuses").filter_map(|status| {
            Some(Event::Receipt {
                provider_message_id: secret(&status["id"])?,
                status: ReceiptStatus::parse(status["status"].as_str()?)?,
                opted_out: status["status"].as_str() == Some("failed")
                    && items(status, "errors")
                        .any(|error| error["code"].as_i64() == Some(OPTED_OUT_CODE)),
            })
        }));
    }
    events
}

/// Text the candidate wrote, without the NUL characters that `PostgreSQL` refuses. IDs are
/// kept byte for byte.
fn written(value: &Value) -> Option<Secret<String>> {
    let text = value.as_str()?.replace('\0', "");
    (!text.is_empty()).then(|| Secret::new(text))
}

fn message(message: &Value) -> Option<Event> {
    let from = message["from"].as_str()?;
    let seconds = message["timestamp"].as_str()?.parse().ok()?;
    let mut button_payload = None;
    let content = match message["type"].as_str()? {
        "text" => Content::Text(written(&message["text"]["body"])?),
        "button" => {
            button_payload = secret(&message["button"]["payload"]);
            Content::Text(written(&message["button"]["text"])?)
        }
        "audio" => Content::Audio(secret(&message["audio"]["id"])?),
        _ => Content::Other,
    };
    Some(Event::Message(InboundEvent {
        // WhatsApp leaves the plus sign out of the number.
        sender: Secret::new(format!("+{}", from.trim_start_matches('+'))),
        provider_message_id: secret(&message["id"])?,
        received_at: Timestamp::from_second(seconds).ok()?,
        precision: Duration::from_secs(1),
        content,
        context_id: secret(&message["context"]["id"]),
        button_payload,
    }))
}
