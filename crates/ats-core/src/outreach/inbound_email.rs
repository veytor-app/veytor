//! The signed email relay (ADR 0017 B2 and B7). Parse only authenticated deliveries.
use crate::{
    config::ConfigError,
    outreach::keys::{LinkKey, LinkKeys},
    secret::Secret,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::{Hmac, Mac};
use serde::Deserialize;
use sha2::Sha256;
use uuid::Uuid;

pub const MAX_BYTES: usize = 1024 * 1024;
pub const SIGNATURE: &str = "x-veytor-signature";

#[derive(Clone, Deserialize, utoipa::ToSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum InboundEmailEvent {
    Message {
        recipients: Vec<String>,
        from: String,
        subject: String,
        text: String,
        message_id: String,
        in_reply_to: Option<String>,
        auto_submitted: Option<String>,
        precedence: Option<String>,
    },
    Bounce {
        original_message_id: String,
        recipient: String,
        permanent: bool,
    },
}

pub trait InboundEmailSource {
    fn verify(&self, signature: Option<&[u8]>, body: &[u8]) -> bool;
    fn parse(&self, body: &[u8]) -> Result<Vec<InboundEmailEvent>, serde_json::Error>;
}

#[derive(Debug, Clone, Default)]
pub struct GenericJson(Option<Secret<String>>);

impl GenericJson {
    pub fn from_lookup(lookup: &impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        const NAME: &str = "OUTREACH_INBOUND_SECRET";
        let value = lookup(NAME).filter(|s| !s.is_empty());
        if value.as_ref().is_some_and(|s| s.len() < 32) {
            return Err(ConfigError::Invalid { name: NAME });
        }
        Ok(Self(value.map(Secret::new)))
    }

    pub fn configured(&self) -> bool {
        self.0.is_some()
    }
}

impl InboundEmailSource for GenericJson {
    fn verify(&self, signature: Option<&[u8]>, body: &[u8]) -> bool {
        self.0.as_ref().is_some_and(|secret| {
            body.len() <= MAX_BYTES
                && crate::messaging::adapters::whatsapp_signature::verify_signature(
                    secret, body, signature,
                )
        })
    }
    fn parse(&self, body: &[u8]) -> Result<Vec<InboundEmailEvent>, serde_json::Error> {
        serde_json::from_slice(body).map(|event| vec![event])
    }
}

fn notice_mac(key: &LinkKey, id: Uuid) -> Hmac<Sha256> {
    let mut mac =
        Hmac::<Sha256>::new_from_slice(key.bytes.expose()).expect("HMAC accepts any key length");
    mac.update(b"outreach-notice-id");
    mac.update(id.as_bytes());
    mac
}

pub fn notice_id(key: &LinkKey, id: Uuid, domain: &str) -> String {
    let mac = URL_SAFE_NO_PAD.encode(notice_mac(key, id).finalize().into_bytes());
    format!("n.{id}.{mac}@{domain}")
}

pub fn verify_notice_id<'a>(keys: &'a LinkKeys, raw: &str) -> Option<(Uuid, &'a str)> {
    let raw = raw
        .strip_prefix('<')
        .and_then(|s| s.strip_suffix('>'))
        .unwrap_or(raw);
    let (local, domain) = raw.split_once('@')?;
    if domain.is_empty() || domain.contains('@') {
        return None;
    }
    let (send, tag) = local.strip_prefix("n.")?.split_once('.')?;
    let id = Uuid::parse_str(send).ok()?;
    if id.to_string() != send {
        return None;
    }
    let tag = URL_SAFE_NO_PAD.decode(tag).ok()?;
    let mut matched = None;
    for key in std::iter::once(&keys.current).chain(&keys.previous) {
        if notice_mac(key, id).verify_slice(&tag).is_ok() {
            matched = Some((id, key.id.as_str()))
        }
    }
    matched
}
