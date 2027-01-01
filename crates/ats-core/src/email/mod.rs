//! Transactional email (spec §5.7).
//!
//! Every value that becomes a header is validated when it is constructed: a [`Mailbox`], an
//! [`IdempotencyKey`], an [`EmailTag`], and the subject of an [`OutboundEmail`]. A CR or LF in
//! any of them is [`EmailError::InvalidHeader`], so header injection is impossible by
//! construction and no sender ever opens a connection for an invalid message. The bodies are
//! free text; they never become headers.
//!
//! The sender address comes only from configuration (`EMAIL_FROM`), never from the caller.
//! Every message carries a `Message-ID` and the [`IDEMPOTENCY_HEADER`]. Unless the caller sets
//! one, the `Message-ID` is derived from the idempotency key, so every attempt of one message
//! sends the same bytes: a provider refuses a reused key that comes with another payload.
//!
//! Senders log one line per send with the message ID, the idempotency key, the recipient
//! count, and the outcome. No log line, error, or `Debug` output contains an address, a display
//! name, the subject, an unsubscribe URI, or a body (REL-08). One-click messages also
//! suppress delivery identifiers.

mod mime;
mod recording;
mod resend;
mod settings;
mod smtp;

use std::fmt;
use std::future::Future;
use std::pin::Pin;

use sha2::{Digest as _, Sha256};

pub use recording::{RecordedEmail, RecordingEmailSender};
pub use resend::{ResendSender, ResendSettings};
pub use settings::{EmailBackend, EmailSettings};
pub use smtp::{SmtpCredentials, SmtpSender, SmtpSettings, SmtpTls};

/// A boxed, sendable future, so [`EmailSender`] can be used as `dyn EmailSender`.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The header that carries [`OutboundEmail::idempotency_key`] on every message.
pub const IDEMPOTENCY_HEADER: &str = "X-Veytor-Idempotency-Key";
/// The name of [`IDEMPOTENCY_HEADER`] in 1.0.0. Every message carries it too, with the same
/// value, until 2.0.
pub const OLD_IDEMPOTENCY_HEADER: &str = "X-Talvoro-Idempotency-Key";
/// The most recipients one message may have.
pub const MAX_RECIPIENTS: usize = 50;
/// The longest subject, in characters (the RFC 5322 line limit).
pub const MAX_SUBJECT_CHARS: usize = 998;
/// The longest display name, in characters.
pub const MAX_DISPLAY_NAME_CHARS: usize = 256;
/// The longest idempotency key, tag name, or tag value, in characters.
pub const MAX_KEY_CHARS: usize = 256;
/// The longest address (RFC 5321 path limit minus the angle brackets).
const MAX_ADDRESS_CHARS: usize = 254;
const MAX_LOCAL_PART_CHARS: usize = 64;

/// Every way building or sending a message can fail. `Display` is fixed text: an error never
/// contains an address, a subject, a body, or a provider's message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum EmailError {
    /// An address is not valid, or a message has no recipient or more than
    /// [`MAX_RECIPIENTS`].
    #[error("an email address is invalid or the recipient count is out of range")]
    InvalidAddress,
    /// A header value contains CR, LF, or another control character, or is too long.
    #[error("an email header value is invalid")]
    InvalidHeader,
    /// The message was definitively not accepted, for example after a provider rejection or a
    /// failed connection. `permanent` is false when a later attempt may succeed.
    #[error("the email was rejected")]
    Rejected {
        permanent: bool,
        cause: RejectionCause,
    },
    /// No reliable acceptance or rejection was received. The message may have been accepted.
    #[error("the email service is unavailable")]
    Unavailable,
    /// The sender is not configured, or the provider rejected its credentials.
    #[error("email sending is not configured")]
    NotConfigured,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RejectionCause {
    Recipient,
    Other,
}

impl EmailError {
    /// A short, stable name for logs and metrics.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::InvalidAddress => "invalid_address",
            Self::InvalidHeader => "invalid_header",
            Self::Rejected {
                permanent: true, ..
            } => "rejected_permanent",
            Self::Rejected {
                permanent: false, ..
            } => "rejected_transient",
            Self::Unavailable => "unavailable",
            Self::NotConfigured => "not_configured",
        }
    }
}

/// A validated address with an optional display name. `Debug` is redacted; there is no
/// `Display`, so a mailbox cannot end up in a log line by accident.
///
/// Addresses are ASCII (`local@domain`, with no spaces or control characters); internationalized
/// addresses need SMTPUTF8, which is out of scope.
#[derive(Clone, PartialEq, Eq)]
pub struct Mailbox {
    address: String,
    display_name: Option<String>,
}

impl Mailbox {
    /// A bare address.
    pub fn new(address: &str) -> Result<Self, EmailError> {
        Ok(Self {
            address: validate_address(address)?,
            display_name: None,
        })
    }

    /// An address with a display name. A name with a control character (CR, LF, …), an empty
    /// name, or one over [`MAX_DISPLAY_NAME_CHARS`] is [`EmailError::InvalidHeader`].
    pub fn with_name(address: &str, display_name: &str) -> Result<Self, EmailError> {
        let address = validate_address(address)?;
        validate_display_name(display_name)?;
        Ok(Self {
            address,
            display_name: Some(display_name.to_owned()),
        })
    }

    pub fn address(&self) -> &str {
        &self.address
    }

    pub fn display_name(&self) -> Option<&str> {
        self.display_name.as_deref()
    }

    /// The part after the `@`.
    pub fn domain(&self) -> &str {
        self.address
            .rsplit_once('@')
            .map(|(_, domain)| domain)
            .unwrap_or_default()
    }

    /// Parses `EMAIL_FROM`: `local@domain` or `Display Name <local@domain>`, the name
    /// optionally in double quotes.
    pub(crate) fn parse_from(raw: &str) -> Result<Self, EmailError> {
        let raw = raw.trim();
        let Some(rest) = raw.strip_suffix('>') else {
            return Self::new(raw);
        };
        let (name, address) = rest.rsplit_once('<').ok_or(EmailError::InvalidAddress)?;
        let name = name.trim();
        let name = name
            .strip_prefix('"')
            .and_then(|n| n.strip_suffix('"'))
            .unwrap_or(name);
        if name.is_empty() {
            Self::new(address)
        } else {
            Self::with_name(address, name)
        }
    }
}

impl fmt::Debug for Mailbox {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Mailbox([REDACTED])")
    }
}

fn has_control(value: &str) -> bool {
    value.chars().any(char::is_control)
}

fn validate_display_name(name: &str) -> Result<(), EmailError> {
    if name.is_empty() || name.chars().count() > MAX_DISPLAY_NAME_CHARS || has_control(name) {
        return Err(EmailError::InvalidHeader);
    }
    Ok(())
}

fn validate_address(raw: &str) -> Result<String, EmailError> {
    let invalid = EmailError::InvalidAddress;
    if raw.is_empty() || raw.len() > MAX_ADDRESS_CHARS || !raw.bytes().all(|b| b.is_ascii_graphic())
    {
        return Err(invalid);
    }
    let (local, domain) = raw.rsplit_once('@').ok_or(invalid)?;
    if local.is_empty() || local.len() > MAX_LOCAL_PART_CHARS || domain.is_empty() {
        return Err(invalid);
    }
    // The same rules the SMTP library applies when it writes the envelope.
    raw.parse::<lettre::Address>().map_err(|_| invalid)?;
    Ok(raw.to_owned())
}

/// The key that makes a send idempotent: printable ASCII without spaces, 1 to
/// [`MAX_KEY_CHARS`] characters. It is sent in [`IDEMPOTENCY_HEADER`] and, for Resend, as
/// `Idempotency-Key`. It is logged, so it must never contain personal data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdempotencyKey(String);

impl IdempotencyKey {
    pub fn new(key: &str) -> Result<Self, EmailError> {
        if key.is_empty() || key.len() > MAX_KEY_CHARS || !key.bytes().all(|b| b.is_ascii_graphic())
        {
            return Err(EmailError::InvalidHeader);
        }
        Ok(Self(key.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A provider tag for analytics: name and value of 1 to [`MAX_KEY_CHARS`] ASCII letters,
/// digits, `_`, or `-`. Resend receives tags; SMTP does not send them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmailTag {
    name: String,
    value: String,
}

impl EmailTag {
    pub fn new(name: &str, value: &str) -> Result<Self, EmailError> {
        let valid = |s: &str| {
            !s.is_empty()
                && s.len() <= MAX_KEY_CHARS
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        };
        if valid(name) && valid(value) {
            Ok(Self {
                name: name.to_owned(),
                value: value.to_owned(),
            })
        } else {
            Err(EmailError::InvalidHeader)
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn value(&self) -> &str {
        &self.value
    }
}

/// A message to send. Construction validates everything a sender needs, so a value of this type
/// can always be sent; `text_body` is required and `html_body` turns the message into
/// `multipart/alternative`.
#[derive(Clone, PartialEq, Eq)]
pub struct OutboundEmail {
    to: Vec<Mailbox>,
    from_name: Option<String>,
    list_unsubscribe: Option<String>,
    reply_to: Option<Mailbox>,
    subject: String,
    text_body: String,
    html_body: Option<String>,
    idempotency_key: IdempotencyKey,
    tags: Vec<EmailTag>,
    message_id: Option<String>,
    log_delivery_ids: bool,
}

impl OutboundEmail {
    /// Zero or more than [`MAX_RECIPIENTS`] recipients is [`EmailError::InvalidAddress`]; a
    /// subject with a control character (CR, LF, …) or over [`MAX_SUBJECT_CHARS`] characters is
    /// [`EmailError::InvalidHeader`].
    pub fn new(
        to: Vec<Mailbox>,
        subject: impl Into<String>,
        text_body: impl Into<String>,
        idempotency_key: IdempotencyKey,
    ) -> Result<Self, EmailError> {
        if to.is_empty() || to.len() > MAX_RECIPIENTS {
            return Err(EmailError::InvalidAddress);
        }
        let subject = subject.into();
        if subject.chars().count() > MAX_SUBJECT_CHARS || has_control(&subject) {
            return Err(EmailError::InvalidHeader);
        }
        Ok(Self {
            to,
            from_name: None,
            list_unsubscribe: None,
            reply_to: None,
            subject,
            text_body: text_body.into(),
            html_body: None,
            idempotency_key,
            tags: Vec::new(),
            message_id: None,
            log_delivery_ids: true,
        })
    }

    /// Overrides only the display name of the configured sender.
    pub fn with_from_name(mut self, name: impl Into<String>) -> Result<Self, EmailError> {
        let name = name.into();
        validate_display_name(&name)?;
        self.from_name = Some(name);
        Ok(self)
    }

    /// Sets the single HTTPS target for RFC 8058 one-click unsubscribe.
    pub fn with_list_unsubscribe(mut self, uri: impl Into<String>) -> Result<Self, EmailError> {
        let uri = uri.into();
        if !valid_unsubscribe_uri(&uri) {
            return Err(EmailError::InvalidHeader);
        }
        self.list_unsubscribe = Some(uri);
        // The Message-ID can carry a signed outreach capability.
        Ok(self.without_delivery_id_logs())
    }

    pub fn from_name(&self) -> Option<&str> {
        self.from_name.as_deref()
    }

    pub fn list_unsubscribe(&self) -> Option<&str> {
        self.list_unsubscribe.as_deref()
    }

    fn sender_mailbox<'a>(&self, configured: &'a Mailbox) -> std::borrow::Cow<'a, Mailbox> {
        match &self.from_name {
            Some(name) => std::borrow::Cow::Owned(Mailbox {
                address: configured.address.clone(),
                display_name: Some(name.clone()),
            }),
            None => std::borrow::Cow::Borrowed(configured),
        }
    }

    fn unsubscribe_headers(&self) -> impl Iterator<Item = (&'static str, String)> {
        self.list_unsubscribe().into_iter().flat_map(|uri| {
            [
                ("List-Unsubscribe", format!("<{uri}>")),
                (
                    "List-Unsubscribe-Post",
                    "List-Unsubscribe=One-Click".to_owned(),
                ),
            ]
        })
    }

    /// Sends the message with this `Message-ID` (without angle brackets) instead of the derived one,
    /// so the caller can store it before sending, as evidence of what it sent. It must be
    /// `<local>@<domain>`: a local part of letters, digits, `.`, `_`, and `-` (1 to 128), and a
    /// domain of letters, digits, `.`, and `-` (1 to 253); otherwise
    /// [`EmailError::InvalidHeader`].
    pub fn with_message_id(mut self, message_id: impl Into<String>) -> Result<Self, EmailError> {
        let message_id = message_id.into();
        if !is_valid_message_id(&message_id) {
            return Err(EmailError::InvalidHeader);
        }
        self.message_id = Some(message_id);
        Ok(self)
    }

    /// Keeps the delivery identifiers out of send logs and debug output.
    pub(crate) fn without_delivery_id_logs(mut self) -> Self {
        self.log_delivery_ids = false;
        self
    }

    /// The `Message-ID` set by [`OutboundEmail::with_message_id`], if any.
    pub fn message_id(&self) -> Option<&str> {
        self.message_id.as_deref()
    }

    pub fn with_html_body(mut self, html_body: impl Into<String>) -> Self {
        self.html_body = Some(html_body.into());
        self
    }

    pub fn with_reply_to(mut self, reply_to: Mailbox) -> Self {
        self.reply_to = Some(reply_to);
        self
    }

    pub fn with_tags(mut self, tags: Vec<EmailTag>) -> Self {
        self.tags = tags;
        self
    }

    pub fn to(&self) -> &[Mailbox] {
        &self.to
    }

    pub fn reply_to(&self) -> Option<&Mailbox> {
        self.reply_to.as_ref()
    }

    pub fn subject(&self) -> &str {
        &self.subject
    }

    pub fn text_body(&self) -> &str {
        &self.text_body
    }

    pub fn html_body(&self) -> Option<&str> {
        self.html_body.as_deref()
    }

    pub fn idempotency_key(&self) -> &IdempotencyKey {
        &self.idempotency_key
    }

    pub fn tags(&self) -> &[EmailTag] {
        &self.tags
    }
}

/// Check the original spelling before URL parsing can trim controls or repair malformed input.
/// The angle brackets and the header name must fit the RFC 5322 hard limit on one line.
fn valid_unsubscribe_uri(uri: &str) -> bool {
    if uri.len() > 998 - "List-Unsubscribe: <>".len()
        || !uri
            .bytes()
            .all(|b| b.is_ascii_graphic() && !b"<>\"\\^\x60{|}".contains(&b))
    {
        return false;
    }
    let Some((scheme, rest)) = uri.split_once("://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    // URL parsing accepts raw brackets in paths and queries. Only an IPv6 host
    // may use them in the original URI we emit.
    if rest[authority.len()..].contains(['[', ']']) {
        return false;
    }
    if !scheme.eq_ignore_ascii_case("https") || authority.is_empty() || authority.contains('@') {
        return false;
    }
    if !reqwest::Url::parse(uri).is_ok_and(|url| url.has_host()) {
        return false;
    }
    uri.split('%').skip(1).all(|escape| {
        escape
            .get(..2)
            .and_then(|hex| u8::from_str_radix(hex, 16).ok())
            .is_some_and(|byte| !byte.is_ascii_control())
    })
}

/// Shows counts and any identifiers permitted in logs.
impl fmt::Debug for OutboundEmail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const REDACTED: &str = "[REDACTED]";
        f.debug_struct("OutboundEmail")
            .field("recipients", &self.to.len())
            .field("from_name", &self.from_name.as_ref().map(|_| REDACTED))
            .field(
                "list_unsubscribe",
                &self.list_unsubscribe.as_ref().map(|_| REDACTED),
            )
            .field("reply_to", &self.reply_to.as_ref().map(|_| REDACTED))
            .field("subject", &format_args!("{REDACTED}"))
            .field("text_body", &format_args!("{REDACTED}"))
            .field("html_body", &self.html_body.as_ref().map(|_| REDACTED))
            .field(
                "idempotency_key",
                &self.log_delivery_ids.then(|| self.idempotency_key.as_str()),
            )
            .field("tags", &self.tags.len())
            .field(
                "message_id",
                &self.log_delivery_ids.then(|| self.message_id()).flatten(),
            )
            .finish()
    }
}

/// A message the server or provider accepted.
#[derive(Clone, PartialEq, Eq)]
pub struct SentEmail {
    /// The `Message-ID` header of the message, without the angle brackets
    /// (`<hash of the idempotency key>@<sender domain>`, unless the caller set it).
    pub message_id: String,
}

impl fmt::Debug for SentEmail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SentEmail")
            .field("message_id", &"[REDACTED]")
            .finish()
    }
}

/// Sends transactional email. Callers can retry `Rejected { permanent: false }` with the same
/// idempotency key. Retrying `Unavailable` requires a policy for uncertain delivery.
pub trait EmailSender: Send + Sync {
    fn send(&self, email: OutboundEmail) -> BoxFuture<'_, Result<SentEmail, EmailError>>;
}

/// The `Message-ID` of `email`: the one the caller set, or the SHA-256 of its idempotency key in
/// the sender's domain.
pub(crate) fn message_id_for(email: &OutboundEmail, from: &Mailbox) -> String {
    email.message_id().map_or_else(
        || {
            let key = Sha256::digest(email.idempotency_key().as_str());
            format!("{}@{}", hex::encode(key), from.domain())
        },
        str::to_owned,
    )
}

/// Whether `value` is a `Message-ID` [`OutboundEmail::with_message_id`] accepts.
pub fn is_valid_message_id(value: &str) -> bool {
    let Some((local, domain)) = value.split_once('@') else {
        return false;
    };
    (1..=128).contains(&local.len())
        && local
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        && (1..=253).contains(&domain.len())
        && domain
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
}

/// The one log line of a send: IDs, counts, and the outcome only.
pub(crate) fn log_send(
    backend: &'static str,
    message_id: &str,
    email: &OutboundEmail,
    result: &Result<SentEmail, EmailError>,
) {
    let recipients = email.to().len();
    let message_id = email
        .log_delivery_ids
        .then(|| tracing::field::display(message_id));
    let idempotency_key = email
        .log_delivery_ids
        .then(|| tracing::field::display(email.idempotency_key().as_str()));
    match result {
        Ok(_) => tracing::info!(
            backend,
            message_id,
            idempotency_key,
            recipients,
            outcome = "sent",
            "email send finished"
        ),
        Err(err) => tracing::warn!(
            backend,
            message_id,
            idempotency_key,
            recipients,
            outcome = err.kind(),
            "email send finished"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::strategy::Strategy;

    #[test]
    fn email_from_accepts_a_bare_address_or_a_named_one() {
        let bare = Mailbox::parse_from(" no-reply@veytor.test ").unwrap();
        assert_eq!(bare.address(), "no-reply@veytor.test");
        assert_eq!(bare.display_name(), None);
        let named = Mailbox::parse_from("Veytor <no-reply@veytor.test>").unwrap();
        assert_eq!(named.address(), "no-reply@veytor.test");
        assert_eq!(named.display_name(), Some("Veytor"));
        let quoted = Mailbox::parse_from("\"Veytor, Inc.\" <no-reply@veytor.test>").unwrap();
        assert_eq!(quoted.display_name(), Some("Veytor, Inc."));
        assert_eq!(quoted.domain(), "veytor.test");
        assert!(Mailbox::parse_from("Veytor no-reply@veytor.test>").is_err());
        assert!(Mailbox::parse_from("<>").is_err());
    }

    fn message() -> OutboundEmail {
        OutboundEmail::new(
            vec![Mailbox::new("ana@example.com").unwrap()],
            "Subject",
            "Body",
            IdempotencyKey::new("k").unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn outreach_headers_are_optional_and_reject_invalid_values() {
        assert_eq!(message().from_name(), None);
        assert_eq!(message().list_unsubscribe(), None);
        for name in ["", "Ada\rBcc: hidden", "Ada\n", "Ada\t", "Ada\u{85}"] {
            assert_eq!(
                message().with_from_name(name),
                Err(EmailError::InvalidHeader)
            );
        }
        for uri in [
            "http://example.org/stop",
            "mailto:stop@example.org",
            "https:///stop",
            "https://",
            "https://example.org:99999/stop",
            "https://user@example.org/stop",
            "https://example.org/stop>, <https://other.org/stop",
            "https://example.org/stop\r\nBcc: hidden",
            "https://example.org/stop\n",
            "https://example.org/stop\t",
            "https://example.org/stop\0",
            "https://example.org/stop%0D%0A",
            "https://example.org/stop%xx",
            "https://example.org/stop[bad]",
            "https://example.org?token=[bad]",
            "https://[::1]/stop#bad]",
            "https://example.org\\other",
        ] {
            assert_eq!(
                message().with_list_unsubscribe(uri),
                Err(EmailError::InvalidHeader)
            );
        }
    }

    #[test]
    fn outreach_preserves_escaped_path_on_an_ipv6_host() {
        let uri = "https://[2001:db8::1]:8443/stop%5Bok%5D?token=a%2Fb";
        let email = message().with_list_unsubscribe(uri).unwrap();
        assert_eq!(email.list_unsubscribe(), Some(uri));
    }

    proptest::proptest! {
        #[test]
        fn outreach_headers_reject_every_control(
            control in proptest::char::range('\0', '\u{9f}').prop_filter("control", |c| c.is_control())
        ) {
            proptest::prop_assert_eq!(message().with_from_name(format!("Ada{control}")), Err(EmailError::InvalidHeader));
            proptest::prop_assert_eq!(message().with_list_unsubscribe(format!("https://example.org/stop?token=a{control}b")), Err(EmailError::InvalidHeader));
        }
    }

    #[test]
    fn a_preset_message_id_is_used_and_validated() {
        let from = Mailbox::new("no-reply@veytor.test").unwrap();
        let email = message;
        let derived = message_id_for(&email(), &from);
        assert_eq!(message_id_for(&email(), &from), derived);
        assert!(derived.ends_with("@veytor.test"), "{derived}");
        assert!(is_valid_message_id(&derived), "{derived}");
        let preset = email().with_message_id("abc.123@ats.example.com").unwrap();
        assert_eq!(preset.message_id(), Some("abc.123@ats.example.com"));
        assert_eq!(message_id_for(&preset, &from), "abc.123@ats.example.com");
        for bad in [
            "",
            "no-at-sign",
            "a@b\r\nBcc: x@y",
            "<a@b>",
            "a b@c",
            "@domain",
            "local@",
        ] {
            assert!(
                matches!(email().with_message_id(bad), Err(EmailError::InvalidHeader)),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn error_text_is_fixed() {
        for err in [
            EmailError::InvalidAddress,
            EmailError::InvalidHeader,
            EmailError::Rejected {
                permanent: true,
                cause: crate::email::RejectionCause::Other,
            },
            EmailError::Rejected {
                permanent: false,
                cause: crate::email::RejectionCause::Other,
            },
            EmailError::Unavailable,
            EmailError::NotConfigured,
        ] {
            assert!(!err.to_string().is_empty());
            assert!(!err.kind().is_empty());
        }
    }
}
