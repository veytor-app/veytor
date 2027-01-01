//! The in-memory fake sender, the default in unit tests.

use std::collections::VecDeque;
use std::fmt;
use std::sync::{Mutex, MutexGuard};

use crate::email::{
    BoxFuture, EmailError, EmailSender, Mailbox, OutboundEmail, SentEmail, log_send, message_id_for,
};

/// One message the fake accepted.
#[derive(Clone, PartialEq, Eq)]
pub struct RecordedEmail {
    pub message_id: String,
    pub email: OutboundEmail,
}

impl fmt::Debug for RecordedEmail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RecordedEmail")
            .field("message_id", &"[REDACTED]")
            .field("email", &self.email)
            .finish()
    }
}

/// Stores every message it is asked to send, in order, and sends nothing. Failures can be
/// scripted with [`RecordingEmailSender::fail_next`]; a failed send is not recorded.
#[derive(Debug, Default)]
pub struct RecordingEmailSender {
    sent: Mutex<Vec<RecordedEmail>>,
    failures: Mutex<VecDeque<EmailError>>,
}

impl RecordingEmailSender {
    pub fn new() -> Self {
        Self::default()
    }

    /// The accepted messages, oldest first.
    pub fn sent(&self) -> Vec<RecordedEmail> {
        lock(&self.sent).clone()
    }

    /// Makes the next send fail with `error`. Several calls queue several failures.
    pub fn fail_next(&self, error: EmailError) {
        lock(&self.failures).push_back(error);
    }
}

/// A poisoned lock only means another test thread panicked; the data is still usable.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl EmailSender for RecordingEmailSender {
    fn send(&self, email: OutboundEmail) -> BoxFuture<'_, Result<SentEmail, EmailError>> {
        Box::pin(async move {
            let from = Mailbox {
                address: "fake@recording.invalid".to_owned(),
                display_name: None,
            };
            let message_id = message_id_for(&email, &from);
            let result = match lock(&self.failures).pop_front() {
                Some(error) => Err(error),
                None => {
                    lock(&self.sent).push(RecordedEmail {
                        message_id: message_id.clone(),
                        email: email.clone(),
                    });
                    Ok(SentEmail {
                        message_id: message_id.clone(),
                    })
                }
            };
            log_send("recording", &message_id, &email, &result);
            result
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::email::IdempotencyKey;

    fn email(subject: &str) -> OutboundEmail {
        OutboundEmail::new(
            vec![Mailbox::new("ana@example.com").unwrap()],
            subject,
            "body",
            IdempotencyKey::new(&format!("key-{subject}")).unwrap(),
        )
        .unwrap()
    }

    /// Spec §6 S6, AC 6: sent messages come back in order.
    #[tokio::test]
    async fn returns_sent_messages_in_order() {
        let sender = RecordingEmailSender::new();
        let mut ids = Vec::new();
        for subject in ["first", "second", "third"] {
            ids.push(sender.send(email(subject)).await.unwrap().message_id);
        }

        let sent = sender.sent();
        let subjects: Vec<&str> = sent.iter().map(|r| r.email.subject()).collect();
        assert_eq!(subjects, ["first", "second", "third"]);
        let recorded_ids: Vec<&str> = sent.iter().map(|r| r.message_id.as_str()).collect();
        assert_eq!(recorded_ids, ids);
        assert_eq!(sent[0].email, email("first"));
    }

    #[tokio::test]
    async fn scripted_failures_are_returned_once_and_not_recorded() {
        let sender = RecordingEmailSender::new();
        sender.fail_next(EmailError::Unavailable);

        assert_eq!(
            sender.send(email("a")).await.unwrap_err(),
            EmailError::Unavailable
        );
        sender.send(email("b")).await.unwrap();

        let sent = sender.sent();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].email.subject(), "b");
    }

    #[test]
    fn usable_as_a_trait_object() {
        let sender: std::sync::Arc<dyn EmailSender> =
            std::sync::Arc::new(RecordingEmailSender::new());
        drop(sender);
    }
}
