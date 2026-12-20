//! The code channel (ADR 0010 section 5, **Sending is a seam, not a provider**).

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard};

use uuid::Uuid;

use crate::country_packs::NoticeLocale;
use crate::email::BoxFuture;
use crate::ids::OrganizationId;

/// What a message carries, as a type, so no adapter can send a code that the person cannot use.
/// It prints its variant only: neither a log line nor a job payload can carry a code or a handle.
#[derive(Clone, PartialEq, Eq)]
pub enum CodeMessage {
    /// A sign-in or confirmation code, with the name of the organization it is for (never a unit).
    Code {
        code: String,
        organization_name: String,
    },
    /// A recovery code and the link of the recovery page, with the handle in its fragment.
    Recovery { code: String, link: String },
    /// A privacy notice: the link to the unit's public privacy page.
    Notice { link: String },
}

/// Why a message template cannot produce the message it is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TemplateError {
    /// The template has no code placeholder.
    #[error("the template has no code")]
    MissingCode,
    /// The recovery template has no link placeholder.
    #[error("the recovery template has no link")]
    MissingLink,
}

impl CodeMessage {
    /// Checks that `template`, the adapter's text for `kind`, carries what that message needs:
    /// the code for a `code`, and the code and the link for a `recovery`. The production
    /// adapter (I5) checks its templates with it when it loads them, so a template that lacks
    /// one fails before any send.
    pub fn check_template(kind: &str, template: &str) -> Result<(), TemplateError> {
        match kind {
            "recovery" => {
                if !template.contains("{code}") {
                    return Err(TemplateError::MissingCode);
                }
                if !template.contains("{link}") {
                    return Err(TemplateError::MissingLink);
                }
                Ok(())
            }
            "code" if !template.contains("{code}") => Err(TemplateError::MissingCode),
            _ => Ok(()),
        }
    }

    /// The kind of message, for a template check and a log line.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Code { .. } => "code",
            Self::Recovery { .. } => "recovery",
            Self::Notice { .. } => "notice",
        }
    }
}

impl fmt::Debug for CodeMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CodeMessage::{}", self.kind())
    }
}

/// A send the provider accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sent;

/// Why a send did not complete. The sender records each outcome differently (ADR 0010 section 5,
/// **Delivery claim**).
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CodeSendError {
    /// No channel is configured for the organization.
    #[error("no code channel is configured")]
    Unavailable,
    /// The provider did not accept the request: a definitive answer.
    #[error("the provider did not accept the message")]
    NotSent,
    /// The request may have reached the provider (a timeout, a lost answer).
    #[error("the provider may have accepted the message")]
    Ambiguous,
}

/// Sends a code or a notice to a phone number. Held by [`crate::extensions::Extensions`].
///
/// `destination` is the E.164 number and is personal data: no implementation logs it.
/// `challenge_id` is the provider's idempotency key where it has one.
pub trait CodeChannel: Send + Sync + fmt::Debug {
    /// Whether the organization has a messaging account for the channel (the `phone_sign_in` and
    /// `phone_form` capabilities). It reads no counter.
    fn is_configured(&self, organization: OrganizationId) -> bool;

    fn send_code(
        &self,
        organization: OrganizationId,
        destination: &str,
        locale: NoticeLocale,
        message: &CodeMessage,
        challenge_id: Uuid,
    ) -> BoxFuture<'_, Result<Sent, CodeSendError>>;
}

/// The Community default: sends nothing and reports [`CodeSendError::Unavailable`].
#[derive(Debug, Clone, Copy, Default)]
pub struct UnavailableCodeChannel;

impl CodeChannel for UnavailableCodeChannel {
    fn is_configured(&self, _organization: OrganizationId) -> bool {
        false
    }

    fn send_code(
        &self,
        _organization: OrganizationId,
        _destination: &str,
        _locale: NoticeLocale,
        _message: &CodeMessage,
        _challenge_id: Uuid,
    ) -> BoxFuture<'_, Result<Sent, CodeSendError>> {
        Box::pin(async { Err(CodeSendError::Unavailable) })
    }
}

/// One message the recording channel accepted. `Debug` shows no destination and no code.
#[derive(Clone, PartialEq, Eq)]
pub struct RecordedCode {
    pub organization: OrganizationId,
    pub destination: String,
    pub locale: NoticeLocale,
    pub message: CodeMessage,
    pub challenge_id: Uuid,
}

impl fmt::Debug for RecordedCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RecordedCode")
            .field("organization", &self.organization)
            .field("locale", &self.locale)
            .field("message", &self.message)
            .field("challenge_id", &self.challenge_id)
            .finish_non_exhaustive()
    }
}

/// The deterministic channel of every test and of the local inspector: it keeps the accepted
/// messages in memory, and its answers can be scripted per call.
#[derive(Debug, Default)]
pub struct RecordingCodeChannel {
    sent: Mutex<Vec<RecordedCode>>,
    script: Mutex<std::collections::VecDeque<CodeSendError>>,
    gate: Mutex<Option<Arc<tokio::sync::Semaphore>>>,
}

impl RecordingCodeChannel {
    pub fn new() -> Self {
        Self::default()
    }

    /// The accepted messages, oldest first.
    pub fn sent(&self) -> Vec<RecordedCode> {
        lock(&self.sent).clone()
    }

    /// Makes the next send fail with `error`. Several calls queue several failures, answered in
    /// order. A failed send is not recorded, also when it is [`CodeSendError::Ambiguous`].
    pub fn fail_next(&self, error: CodeSendError) {
        lock(&self.script).push_back(error);
    }

    /// Holds every send until the handle is released, so a test can prove what happens before
    /// the provider is called.
    pub fn hold(&self) -> HeldSends<'_> {
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        *lock(&self.gate) = Some(Arc::clone(&gate));
        HeldSends {
            channel: self,
            gate,
        }
    }
}

/// A hold on a [`RecordingCodeChannel`]'s sends, from [`RecordingCodeChannel::hold`].
pub struct HeldSends<'a> {
    channel: &'a RecordingCodeChannel,
    gate: Arc<tokio::sync::Semaphore>,
}

impl HeldSends<'_> {
    /// Lets the held send (and every later one) run.
    pub fn release(self) {
        *lock(&self.channel.gate) = None;
        self.gate.add_permits(1);
    }
}

/// A poisoned lock only means another test thread panicked; the data is still usable.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl CodeChannel for RecordingCodeChannel {
    fn is_configured(&self, _organization: OrganizationId) -> bool {
        true
    }

    fn send_code(
        &self,
        organization: OrganizationId,
        destination: &str,
        locale: NoticeLocale,
        message: &CodeMessage,
        challenge_id: Uuid,
    ) -> BoxFuture<'_, Result<Sent, CodeSendError>> {
        let recorded = RecordedCode {
            organization,
            destination: destination.to_owned(),
            locale,
            message: message.clone(),
            challenge_id,
        };
        let gate = lock(&self.gate).clone();
        Box::pin(async move {
            if let Some(gate) = gate {
                let _permit = gate.acquire().await;
            }
            if let Some(error) = lock(&self.script).pop_front() {
                return Err(error);
            }
            lock(&self.sent).push(recorded);
            Ok(Sent)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_template_without_what_its_message_needs_fails() {
        assert_eq!(
            CodeMessage::check_template("code", "Your code: {code}"),
            Ok(())
        );
        assert_eq!(
            CodeMessage::check_template("code", "Your code"),
            Err(TemplateError::MissingCode)
        );
        assert_eq!(
            CodeMessage::check_template("recovery", "Sign in at {link} with {code}"),
            Ok(())
        );
        assert_eq!(
            CodeMessage::check_template("recovery", "Sign in with {code}"),
            Err(TemplateError::MissingLink)
        );
        assert_eq!(
            CodeMessage::check_template("recovery", "Sign in at {link}"),
            Err(TemplateError::MissingCode)
        );
    }

    #[test]
    fn a_message_prints_its_kind_and_nothing_else() {
        let code = CodeMessage::Code {
            code: "123456".into(),
            organization_name: "Acme".into(),
        };
        let recovery = CodeMessage::Recovery {
            code: "654321".into(),
            link: "https://ats.example.com/acme/recover#handle".into(),
        };
        assert_eq!(format!("{code:?}"), "CodeMessage::code");
        assert_eq!(format!("{recovery:?}"), "CodeMessage::recovery");
        assert!(!format!("{recovery:?}").contains("654321"));
    }

    #[tokio::test]
    async fn the_community_default_sends_nothing() {
        let channel = UnavailableCodeChannel;
        let org = OrganizationId::new();
        assert!(!channel.is_configured(org));
        let result = channel
            .send_code(
                org,
                "+5511999990000",
                NoticeLocale::EnUs,
                &CodeMessage::Code {
                    code: "1".into(),
                    organization_name: "Acme".into(),
                },
                Uuid::new_v4(),
            )
            .await;
        assert_eq!(result, Err(CodeSendError::Unavailable));
    }

    #[tokio::test]
    async fn the_recording_channel_records_accepted_sends_and_scripted_failures_in_order() {
        let channel = RecordingCodeChannel::new();
        let org = OrganizationId::new();
        let message = CodeMessage::Code {
            code: "123456".into(),
            organization_name: "Acme".into(),
        };
        channel.fail_next(CodeSendError::NotSent);
        let first = channel
            .send_code(
                org,
                "+5511999990000",
                NoticeLocale::PtBr,
                &message,
                Uuid::nil(),
            )
            .await;
        assert_eq!(first, Err(CodeSendError::NotSent));
        assert!(channel.sent().is_empty());
        channel
            .send_code(
                org,
                "+5511999990000",
                NoticeLocale::PtBr,
                &message,
                Uuid::nil(),
            )
            .await
            .unwrap();
        let sent = channel.sent();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].message, message);
        assert!(!format!("{:?}", sent[0]).contains("123456"));
    }
}
