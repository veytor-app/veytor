//! Asynchronous screening over messaging channels (docs/specs/async-messaging-screening.md,
//! ADR 0018).
//!
//! This module holds the channel contract: [`MessagingChannel`], the only path from a session to a
//! provider (spec §7.2, ADR 0018 A1). Provider adapters will live under `adapters`; S1a ships the
//! contract, its closed sets, and the deterministic [`FakeChannel`](crate::testing::fake_channel)
//! of the testing module. The account operations are in [`accounts`] and the screening question
//! sets in [`screening`].
//!
//! Recipients, message bodies, tokens, provider IDs, and provider responses are candidate or
//! provider data: no type here prints them through `Debug`, and no error carries them.

pub mod accounts;
pub mod adapters;
pub mod audio;
pub(crate) mod candidate_data;
pub mod delivery;
pub mod guard;
pub mod hash_key;
pub mod inbound;
pub mod ingress;
pub mod operations;
pub mod page;
pub mod routing;
pub mod screening;
pub mod session;
pub mod start;
pub mod templates;
pub mod tokens;
pub mod turns;
pub mod view;
pub mod window;

use std::fmt;
use std::time::Duration;

use crate::ai::BoxFuture;
use crate::ids::ChannelAccountId;
use crate::secret::Secret;

/// A way to reach a candidate (spec §5.3). `email` needs no account: it uses the shared
/// `EmailSender`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ChannelKind {
    Whatsapp,
    Sms,
    Email,
}

impl ChannelKind {
    pub const ALL: [Self; 3] = [Self::Whatsapp, Self::Sms, Self::Email];

    /// The kinds that need a provider account.
    pub const WITH_ACCOUNT: [Self; 2] = [Self::Whatsapp, Self::Sms];

    /// The stable name: `whatsapp`, `sms`, or `email`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Whatsapp => "whatsapp",
            Self::Sms => "sms",
            Self::Email => "email",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == value)
    }

    /// The adapter that serves an account of this kind (spec §5.1): `whatsapp_cloud` or
    /// `twilio`. `None` for `email`, which has no account.
    pub fn adapter(self) -> Option<&'static str> {
        match self {
            Self::Whatsapp => Some("whatsapp_cloud"),
            Self::Sms => Some("twilio"),
            Self::Email => None,
        }
    }
}

impl fmt::Display for ChannelKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What a channel can do (spec §7.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capabilities {
    /// The channel delivers audio answers.
    pub audio_inbound: bool,
    /// The provider's customer service window: free-form messages are allowed this long after
    /// the recipient's last message (WhatsApp: 24 hours).
    pub service_window: Option<Duration>,
    /// The channel sends approved templates.
    pub templates: bool,
    /// The provider authenticates the number a message comes from. Only a chat reply on such a
    /// channel can be the evidence of a consent grant (spec §5.7).
    pub sender_authenticated: bool,
}

impl Capabilities {
    /// WhatsApp (spec §7.2): audio, a 24-hour window, templates, and an authenticated sender.
    pub const WHATSAPP: Self = Self {
        audio_inbound: true,
        service_window: Some(Duration::from_secs(24 * 60 * 60)),
        templates: true,
        sender_authenticated: true,
    };

    /// SMS and email: none of these (some SMS routes let a sender claim any number).
    pub const NONE: Self = Self {
        audio_inbound: false,
        service_window: None,
        templates: false,
        sender_authenticated: false,
    };

    /// The capabilities of a channel of `kind`.
    pub fn of(kind: ChannelKind) -> Self {
        match kind {
            ChannelKind::Whatsapp => Self::WHATSAPP,
            ChannelKind::Sms | ChannelKind::Email => Self::NONE,
        }
    }
}

/// A provider account as a channel needs it to send: the stored account with its secrets
/// decrypted. `Debug` shows the ID and kind only.
#[derive(Clone)]
pub struct ChannelAccount {
    pub id: ChannelAccountId,
    pub kind: ChannelKind,
    /// The Cloud API phone number ID (`whatsapp`), or the sending number in E.164 (`sms`).
    pub sender_id: String,
    pub provider_account_id: String,
    pub access_secret: Secret<String>,
    pub webhook_secret: Option<Secret<String>>,
}

impl fmt::Debug for ChannelAccount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ChannelAccount")
            .field("id", &self.id)
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

/// What an outbound message carries: free-form text, or an approved template.
#[derive(Clone, PartialEq, Eq)]
pub enum OutboundBody {
    Text(Secret<String>),
    Template {
        /// The template's name at the provider.
        name: String,
        /// The provider's language code, such as `en_US`.
        language: String,
        parameters: Vec<Secret<String>>,
        /// The payloads of the template's quick-reply buttons, in order.
        buttons: Vec<Secret<String>>,
    },
}

/// One message to one address. `Debug` shows the shape, never the recipient or the content.
#[derive(Clone, PartialEq, Eq)]
pub struct OutboundMessage {
    /// An E.164 phone or an email address.
    pub recipient: Secret<String>,
    pub body: OutboundBody,
}

impl fmt::Debug for OutboundMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let shape = match self.body {
            OutboundBody::Text(_) => "text",
            OutboundBody::Template { .. } => "template",
        };
        f.debug_struct("OutboundMessage")
            .field("body", &shape)
            .finish_non_exhaustive()
    }
}

/// Whether the provider's service window allows a free-form message now (spec §7.7, ADR 0018
/// A4), decided by the caller from the database clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowDecision {
    /// The channel has no window.
    NotApplicable,
    /// A free-form message is allowed for this much longer.
    FreeForm { remaining: Duration },
    /// The window is closed: only a template may be sent.
    TemplateRequired,
}

/// The provider accepted the message.
#[derive(Clone, PartialEq, Eq)]
pub struct Sent {
    /// The provider's opaque message ID.
    pub provider_message_id: Secret<String>,
}

impl fmt::Debug for Sent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Sent").finish_non_exhaustive()
    }
}

/// Why a send did not happen (spec §7.2). The channel never retries: the delivery job does.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SendFailure {
    /// A transient failure: try again later.
    #[error("the provider could not take the message now")]
    Retryable,
    /// The message can never be sent as it is. `code` is a short stable name, never provider
    /// text.
    #[error("the message cannot be sent: {code}")]
    Permanent { code: &'static str },
    /// The recipient opted out at the provider.
    #[error("the recipient opted out")]
    OptedOut,
}

pub type SendResult = Result<Sent, SendFailure>;

/// A reference to an inbound audio at the provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaRef(pub Secret<String>);

/// An inbound audio.
#[derive(Clone, PartialEq, Eq)]
pub struct AudioMedia {
    pub bytes: Vec<u8>,
    /// The normalized media type, such as `audio/ogg`.
    pub media_type: String,
    pub size: u64,
}

impl fmt::Debug for AudioMedia {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AudioMedia")
            .field("media_type", &self.media_type)
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

/// Why an audio could not be fetched.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MediaError {
    /// The channel carries no audio.
    #[error("the channel does not support audio")]
    Unsupported,
    #[error("the media is gone at the provider")]
    NotFound,
    #[error("the media is larger than the limit")]
    TooLarge,
    #[error("the provider could not serve the media now")]
    Retryable,
    #[error("the media cannot be fetched: {code}")]
    Permanent { code: &'static str },
}

/// The only path from a session to a provider (spec §7.2, ADR 0018 A1). Object-safe: the
/// registry holds one `Arc<dyn MessagingChannel>` per kind.
///
/// An implementation must refuse, before any provider request, an absent or wrong-kind account
/// for `whatsapp` and `sms`, and a free-form message when the decision is
/// [`WindowDecision::TemplateRequired`].
pub trait MessagingChannel: Send + Sync {
    /// The kind of channel this is.
    fn kind(&self) -> ChannelKind;

    fn capabilities(&self) -> Capabilities;

    /// Sends one message. No retries inside.
    fn send<'a>(
        &'a self,
        account: Option<&'a ChannelAccount>,
        message: &'a OutboundMessage,
        window: WindowDecision,
    ) -> BoxFuture<'a, SendResult>;

    /// Fetches an inbound audio.
    fn fetch_media<'a>(
        &'a self,
        account: &'a ChannelAccount,
        media: &'a MediaRef,
    ) -> BoxFuture<'a, Result<AudioMedia, MediaError>>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_round_trip_and_know_their_adapter() {
        for kind in ChannelKind::ALL {
            assert_eq!(ChannelKind::parse(kind.as_str()), Some(kind));
        }
        assert_eq!(ChannelKind::Whatsapp.adapter(), Some("whatsapp_cloud"));
        assert_eq!(ChannelKind::Sms.adapter(), Some("twilio"));
        assert_eq!(ChannelKind::Email.adapter(), None);
        assert_eq!(ChannelKind::parse("telegram"), None);
    }

    #[test]
    fn only_whatsapp_has_the_window_audio_templates_and_an_authenticated_sender() {
        let whatsapp = Capabilities::of(ChannelKind::Whatsapp);
        assert!(whatsapp.audio_inbound && whatsapp.templates && whatsapp.sender_authenticated);
        assert_eq!(whatsapp.service_window, Some(Duration::from_secs(86_400)));
        assert_eq!(Capabilities::of(ChannelKind::Sms), Capabilities::NONE);
        assert_eq!(Capabilities::of(ChannelKind::Email), Capabilities::NONE);
    }

    #[test]
    fn debug_output_leaves_out_recipients_bodies_and_tokens() {
        let message = OutboundMessage {
            recipient: Secret::new("+15551230000".to_owned()),
            body: OutboundBody::Text(Secret::new("canary-body".to_owned())),
        };
        let account = ChannelAccount {
            id: ChannelAccountId::new(),
            kind: ChannelKind::Sms,
            sender_id: "+15550001111".to_owned(),
            provider_account_id: "ACcanary".to_owned(),
            access_secret: Secret::new("canary-token".to_owned()),
            webhook_secret: None,
        };
        let media = AudioMedia {
            bytes: b"canary-audio".to_vec(),
            media_type: "audio/ogg".to_owned(),
            size: 12,
        };
        let text = format!(
            "{message:?} {account:?} {media:?} {:?}",
            MediaRef(Secret::new("canary-ref".into()))
        );
        for canary in ["+1555", "canary", "ACcanary"] {
            assert!(!text.contains(canary), "{canary} in {text}");
        }
    }
}
