//! `FakeChannel`: the deterministic [`MessagingChannel`] of tests (async screening spec §7.2,
//! ADR 0018 A1). It makes no network request. It records every send, fails the next N sends or
//! reports an opt-out by rule, and serves media from fixtures.
//!
//! Like a production adapter, it refuses an absent or wrong-kind account for `whatsapp` and
//! `sms`, and a free-form message when the window decision is
//! [`WindowDecision::TemplateRequired`], before it records anything.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};

use crate::ai::BoxFuture;
use crate::messaging::accounts::AccountCheck;
use crate::messaging::templates::{TemplateDefinition, TemplateReadError, TemplateReader};
use crate::messaging::{
    AudioMedia, Capabilities, ChannelAccount, ChannelKind, MediaError, MediaRef, MessagingChannel,
    OutboundBody, OutboundMessage, SendFailure, SendResult, Sent, WindowDecision,
};
use crate::secret::Secret;

/// One send the channel accepted.
#[derive(Clone, PartialEq, Eq)]
pub struct RecordedSend {
    /// The account the send used, `None` for email.
    pub account: Option<crate::ids::ChannelAccountId>,
    pub recipient: String,
    pub body: RecordedBody,
    pub window: WindowDecision,
    /// The provider message ID the channel returned.
    pub provider_message_id: String,
}

/// What a recorded send carried.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordedBody {
    Text(String),
    Template {
        name: String,
        language: String,
        parameters: Vec<String>,
        buttons: Vec<String>,
    },
}

#[derive(Default)]
struct State {
    sends: Vec<RecordedSend>,
    /// Failures to return before the next success, oldest first.
    failures: VecDeque<SendFailure>,
    opted_out: BTreeSet<String>,
    media: BTreeMap<String, AudioMedia>,
    next_id: u64,
    templates: BTreeMap<String, Vec<TemplateDefinition>>,
    templates_unreachable: bool,
    template_reads: Vec<String>,
    on_template_read: Option<TemplateHook>,
}

/// Run while a template read is "at the provider", to change state under the caller.
pub type TemplateHook = Box<dyn FnOnce() -> BoxFuture<'static, ()> + Send>;

/// The deterministic channel. Cloning shares the recording.
#[derive(Clone)]
pub struct FakeChannel {
    kind: ChannelKind,
    state: Arc<Mutex<State>>,
}

impl FakeChannel {
    pub fn new(kind: ChannelKind) -> Self {
        Self {
            kind,
            state: Arc::default(),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("the fake channel's state")
    }

    /// Makes the next `count` sends fail with `failure`.
    pub fn fail_next(&self, count: usize, failure: SendFailure) {
        let mut state = self.state();
        for _ in 0..count {
            state.failures.push_back(failure.clone());
        }
    }

    /// Makes every send to `recipient` answer [`SendFailure::OptedOut`].
    pub fn opt_out(&self, recipient: &str) {
        self.state().opted_out.insert(recipient.to_owned());
    }

    /// Serves `media` for `reference`.
    pub fn serve_media(&self, reference: &str, media: AudioMedia) {
        self.state().media.insert(reference.to_owned(), media);
    }

    /// Lists `definitions` as the languages of the template `name`.
    pub fn set_template(&self, name: &str, definitions: Vec<TemplateDefinition>) {
        self.state().templates.insert(name.to_owned(), definitions);
    }

    /// Makes every template read fail as a provider that does not answer.
    pub fn set_templates_unreachable(&self, unreachable: bool) {
        self.state().templates_unreachable = unreachable;
    }

    /// Runs `hook` during the next template read.
    pub fn on_next_template_read(&self, hook: TemplateHook) {
        self.state().on_template_read = Some(hook);
    }

    /// The names read so far, in order.
    pub fn template_reads(&self) -> Vec<String> {
        self.state().template_reads.clone()
    }

    /// Every send the channel accepted, in order.
    pub fn sends(&self) -> Vec<RecordedSend> {
        self.state().sends.clone()
    }

    fn check_account(&self, account: Option<&ChannelAccount>) -> Result<(), SendFailure> {
        match (self.kind, account) {
            (ChannelKind::Email, _) => Ok(()),
            (kind, Some(account)) if account.kind == kind => Ok(()),
            _ => Err(SendFailure::Permanent {
                code: "account_mismatch",
            }),
        }
    }
}

impl TemplateReader for FakeChannel {
    fn templates<'a>(
        &'a self,
        _account: &'a AccountCheck,
        name: &'a str,
    ) -> BoxFuture<'a, Result<Vec<TemplateDefinition>, TemplateReadError>> {
        Box::pin(async move {
            let (found, hook) = {
                let mut state = self.state();
                state.template_reads.push(name.to_owned());
                let found = if state.templates_unreachable {
                    Err(TemplateReadError::Unreachable)
                } else {
                    Ok(state.templates.get(name).cloned().unwrap_or_default())
                };
                (found, state.on_template_read.take())
            };
            if let Some(hook) = hook {
                hook().await;
            }
            found
        })
    }
}

impl MessagingChannel for FakeChannel {
    fn kind(&self) -> ChannelKind {
        self.kind
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::of(self.kind)
    }

    fn send<'a>(
        &'a self,
        account: Option<&'a ChannelAccount>,
        message: &'a OutboundMessage,
        window: WindowDecision,
    ) -> BoxFuture<'a, SendResult> {
        Box::pin(async move {
            self.check_account(account)?;
            let template = matches!(message.body, OutboundBody::Template { .. });
            if template && !self.capabilities().templates {
                return Err(SendFailure::Permanent {
                    code: "templates_unsupported",
                });
            }
            if !template && window == WindowDecision::TemplateRequired {
                return Err(SendFailure::Permanent {
                    code: "template_required",
                });
            }
            let mut state = self.state();
            if state.opted_out.contains(message.recipient.expose()) {
                return Err(SendFailure::OptedOut);
            }
            if let Some(failure) = state.failures.pop_front() {
                return Err(failure);
            }
            state.next_id += 1;
            let provider_message_id = format!("fake-{}-{}", self.kind, state.next_id);
            let body = match &message.body {
                OutboundBody::Text(text) => RecordedBody::Text(text.expose().clone()),
                OutboundBody::Template {
                    name,
                    language,
                    parameters,
                    buttons,
                } => RecordedBody::Template {
                    name: name.clone(),
                    language: language.clone(),
                    parameters: parameters.iter().map(|p| p.expose().clone()).collect(),
                    buttons: buttons.iter().map(|p| p.expose().clone()).collect(),
                },
            };
            state.sends.push(RecordedSend {
                account: account.map(|a| a.id),
                recipient: message.recipient.expose().clone(),
                body,
                window,
                provider_message_id: provider_message_id.clone(),
            });
            Ok(Sent {
                provider_message_id: Secret::new(provider_message_id),
            })
        })
    }

    fn fetch_media<'a>(
        &'a self,
        account: &'a ChannelAccount,
        media: &'a MediaRef,
    ) -> BoxFuture<'a, Result<AudioMedia, MediaError>> {
        Box::pin(async move {
            if !self.capabilities().audio_inbound {
                return Err(MediaError::Unsupported);
            }
            if account.kind != self.kind {
                return Err(MediaError::Permanent {
                    code: "account_mismatch",
                });
            }
            self.state()
                .media
                .get(media.0.expose())
                .cloned()
                .ok_or(MediaError::NotFound)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::ChannelAccountId;

    fn account(kind: ChannelKind) -> ChannelAccount {
        ChannelAccount {
            id: ChannelAccountId::new(),
            kind,
            sender_id: "1".to_owned(),
            provider_account_id: "2".to_owned(),
            access_secret: Secret::new("token".to_owned()),
            webhook_secret: None,
        }
    }

    fn text(recipient: &str, body: &str) -> OutboundMessage {
        OutboundMessage {
            recipient: Secret::new(recipient.to_owned()),
            body: OutboundBody::Text(Secret::new(body.to_owned())),
        }
    }

    fn template(recipient: &str) -> OutboundMessage {
        OutboundMessage {
            recipient: Secret::new(recipient.to_owned()),
            body: OutboundBody::Template {
                name: "screening_opening".to_owned(),
                language: "en_US".to_owned(),
                parameters: vec![Secret::new("Acme".to_owned())],
                buttons: Vec::new(),
            },
        }
    }

    #[tokio::test]
    async fn it_records_every_accepted_send_in_order() {
        let channel = FakeChannel::new(ChannelKind::Whatsapp);
        let account = account(ChannelKind::Whatsapp);
        let window = WindowDecision::FreeForm {
            remaining: std::time::Duration::from_secs(60),
        };
        channel
            .send(Some(&account), &text("+1", "a"), window)
            .await
            .unwrap();
        channel
            .send(
                Some(&account),
                &template("+1"),
                WindowDecision::TemplateRequired,
            )
            .await
            .unwrap();
        let sends = channel.sends();
        assert_eq!(sends.len(), 2);
        assert_eq!(sends[0].body, RecordedBody::Text("a".to_owned()));
        assert_eq!(sends[0].account, Some(account.id));
        assert_ne!(sends[0].provider_message_id, sends[1].provider_message_id);
    }

    #[tokio::test]
    async fn it_fails_the_next_sends_then_recovers() {
        let channel = FakeChannel::new(ChannelKind::Sms);
        let account = account(ChannelKind::Sms);
        channel.fail_next(2, SendFailure::Retryable);
        let message = text("+1", "a");
        let send = || channel.send(Some(&account), &message, WindowDecision::NotApplicable);
        assert_eq!(send().await.unwrap_err(), SendFailure::Retryable);
        assert_eq!(send().await.unwrap_err(), SendFailure::Retryable);
        assert!(send().await.is_ok());
        assert_eq!(channel.sends().len(), 1);
    }

    #[tokio::test]
    async fn it_reports_an_opt_out_for_the_recipient_only() {
        let channel = FakeChannel::new(ChannelKind::Sms);
        let account = account(ChannelKind::Sms);
        channel.opt_out("+1");
        let none = WindowDecision::NotApplicable;
        assert_eq!(
            channel
                .send(Some(&account), &text("+1", "a"), none)
                .await
                .unwrap_err(),
            SendFailure::OptedOut
        );
        assert!(
            channel
                .send(Some(&account), &text("+2", "a"), none)
                .await
                .is_ok()
        );
    }

    #[tokio::test]
    async fn it_refuses_a_missing_or_wrong_kind_account_before_recording() {
        let channel = FakeChannel::new(ChannelKind::Whatsapp);
        let none = WindowDecision::NotApplicable;
        for account in [None, Some(account(ChannelKind::Sms))] {
            assert_eq!(
                channel
                    .send(account.as_ref(), &text("+1", "a"), none)
                    .await
                    .unwrap_err(),
                SendFailure::Permanent {
                    code: "account_mismatch"
                }
            );
        }
        assert!(channel.sends().is_empty());
        let email = FakeChannel::new(ChannelKind::Email);
        assert!(
            email
                .send(None, &text("a@example.com", "a"), none)
                .await
                .is_ok()
        );
    }

    #[tokio::test]
    async fn it_refuses_free_form_text_when_a_template_is_required() {
        let channel = FakeChannel::new(ChannelKind::Whatsapp);
        let account = account(ChannelKind::Whatsapp);
        let closed = WindowDecision::TemplateRequired;
        assert_eq!(
            channel
                .send(Some(&account), &text("+1", "a"), closed)
                .await
                .unwrap_err(),
            SendFailure::Permanent {
                code: "template_required"
            }
        );
        assert!(channel.sends().is_empty());
        let sms = FakeChannel::new(ChannelKind::Sms);
        assert_eq!(
            sms.send(
                Some(&super::tests::account(ChannelKind::Sms)),
                &template("+1"),
                WindowDecision::NotApplicable
            )
            .await
            .unwrap_err(),
            SendFailure::Permanent {
                code: "templates_unsupported"
            }
        );
    }

    #[tokio::test]
    async fn it_serves_media_from_fixtures_on_whatsapp_only() {
        let channel = FakeChannel::new(ChannelKind::Whatsapp);
        let account = account(ChannelKind::Whatsapp);
        let audio = AudioMedia {
            bytes: b"OggS".to_vec(),
            media_type: "audio/ogg".to_owned(),
            size: 4,
        };
        channel.serve_media("m1", audio.clone());
        let found = channel
            .fetch_media(&account, &MediaRef(Secret::new("m1".to_owned())))
            .await
            .unwrap();
        assert_eq!(found, audio);
        assert_eq!(
            channel
                .fetch_media(&account, &MediaRef(Secret::new("m2".to_owned())))
                .await
                .unwrap_err(),
            MediaError::NotFound
        );
        let sms = FakeChannel::new(ChannelKind::Sms);
        assert_eq!(
            sms.fetch_media(
                &super::tests::account(ChannelKind::Sms),
                &MediaRef(Secret::new("m1".to_owned()))
            )
            .await
            .unwrap_err(),
            MediaError::Unsupported
        );
    }
}
