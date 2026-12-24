//! The provider adapters (spec §7.2, ADR 0018 A1). Sending, fetching media, and the account check
//! are on the adapter; webhook verification and parsing are separate entry points.

pub mod whatsapp_cloud;
pub mod whatsapp_signature;
pub mod whatsapp_webhook;
