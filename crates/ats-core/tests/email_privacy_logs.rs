//! Spec §6 S6, AC 7: no log line produced by a send contains a recipient address, the subject,
//! or a body. Logs carry only the message ID, the idempotency key, the recipient count, and the
//! outcome.
//!
//! This test is alone in its binary on purpose. `tracing` caches each log callsite's interest
//! process-wide; a test on another thread that reached a sender's callsite while this test
//! installed its capturing subscriber could cache "never" and hide the lines this test reads.

mod email_support;

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ats_core::email::{
    EmailError, EmailSender, IdempotencyKey, Mailbox, OutboundEmail, RecordingEmailSender,
    SmtpSender, SmtpSettings, SmtpTls,
};
use ats_core::portal::emails::{PortalEmail, PortalEmailKind, build};
use ats_core::testing::mailpit::Mailpit;
use email_support::{Fixture, MockResend, sender as resend_sender};
use uuid::Uuid;

#[derive(Clone, Default)]
struct CapturedLogs(Arc<Mutex<Vec<u8>>>);

impl Write for CapturedLogs {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CapturedLogs {
    type Writer = Self;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

const TO_LOCAL: &str = "ana.leak-check";
const NAME_MARK: &str = "NAME-MARK-5e21";
const REPLY_LOCAL: &str = "reply.leak-check";
const SUBJECT_MARK: &str = "SUBJECT-MARK-0b7c";
const TEXT_MARK: &str = "TEXT-MARK-93aa";
const HTML_MARK: &str = "HTML-MARK-1f4d";
const TOKEN: &str = "TOKEN-MARK-1f4d";
const FROM_LOCAL: &str = "sender.leak-check";

fn email(key: &str) -> OutboundEmail {
    OutboundEmail::new(
        vec![
            Mailbox::with_name(&format!("{TO_LOCAL}@example.com"), NAME_MARK).unwrap(),
            Mailbox::new("second.leak-check@example.org").unwrap(),
        ],
        format!("Your interview {SUBJECT_MARK}"),
        format!("Hello {TEXT_MARK}"),
        IdempotencyKey::new(key).unwrap(),
    )
    .unwrap()
    .with_html_body(format!("<p>{HTML_MARK}</p>"))
    .with_reply_to(Mailbox::new(&format!("{REPLY_LOCAL}@example.com")).unwrap())
}

#[tokio::test]
async fn no_log_line_of_a_send_contains_an_address_the_subject_or_a_body() {
    let logs = CapturedLogs::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(logs.clone())
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let from = Mailbox::new(&format!("{FROM_LOCAL}@veytor.test")).unwrap();

    // A real send through Mailpit.
    let mailpit = Mailpit::from_env();
    let smtp = SmtpSender::new(&mailpit.smtp_settings(), from.clone()).unwrap();
    let smtp_key = format!("privacy-smtp-{}", Uuid::new_v4().simple());
    let sent = smtp.send(email(&smtp_key)).await.unwrap();
    mailpit
        .find_by_message_id(&sent.message_id, Duration::from_secs(10))
        .await;

    // A failed SMTP send.
    let reserved = tokio::net::TcpSocket::new_v4().unwrap();
    reserved.bind(([127, 0, 0, 1], 0).into()).unwrap();
    let unreachable = SmtpSender::new(
        &SmtpSettings {
            host: "127.0.0.1".to_owned(),
            port: reserved.local_addr().unwrap().port(),
            tls: SmtpTls::None,
            credentials: None,
            timeout: Duration::from_secs(5),
        },
        from.clone(),
    )
    .unwrap();
    let failed = unreachable.send(email("privacy-down")).await.unwrap_err();
    assert_eq!(
        failed,
        EmailError::Rejected {
            permanent: false,
            cause: ats_core::email::RejectionCause::Other
        }
    );

    // A Resend send and a Resend rejection.
    let ok = MockResend::start(Fixture::load("success")).await;
    let resend_sent = resend_sender(&ok)
        .send(email("privacy-resend"))
        .await
        .unwrap();
    let rejecting = MockResend::start(Fixture::load("validation_error")).await;
    let rejected = resend_sender(&rejecting)
        .send(email("privacy-rejected"))
        .await
        .unwrap_err();

    // The in-memory fake.
    let recording = RecordingEmailSender::new();
    recording.send(email("privacy-recording")).await.unwrap();

    // Notice delivery keeps stable IDs at the transport boundary, with private send logs.
    let notice_id = Uuid::new_v4();
    let notice_message_id = format!("{}@veytor.test", notice_id.simple());
    let notice = build(&PortalEmail {
        kind: PortalEmailKind::PrivacyNotice,
        link_id: ats_core::ids::PortalLinkId::from_uuid(notice_id),
        to: "notice.leak-check@example.com",
        locale: ats_core::country_packs::NoticeLocale::EnUs,
        organization_name: "Example",
        business_unit_name: "Example",
        link: "https://example.com/privacy/example/open#token=private",
        expires_at: jiff::Timestamp::UNIX_EPOCH,
        notice: Some("Privacy notice"),
        message_id: &notice_message_id,
    })
    .unwrap();
    let sent_notice = smtp.send(notice.clone()).await.unwrap();
    assert_eq!(sent_notice.message_id, notice_message_id);
    let retry = MockResend::start(Fixture::load("validation_error")).await;
    assert!(resend_sender(&retry).send(notice).await.is_err());
    assert_eq!(
        retry.requests()[0].header("idempotency-key"),
        Some(format!("privacy_notice.{notice_id}").as_str())
    );

    let message = Uuid::new_v4();
    let signature = Uuid::new_v4().simple().to_string();
    let outreach_id = format!("o.{}.{signature}@reply.veytor.test", message.simple());
    let outreach = email(&message.to_string())
        .with_message_id(&outreach_id)
        .unwrap()
        .with_from_name("FROM-NAME-MARK")
        .unwrap()
        .with_list_unsubscribe(format!("https://veytor.test/opt-out?token={TOKEN}"))
        .unwrap();
    let delivered = smtp.send(outreach.clone()).await.unwrap();
    assert_eq!(delivered.message_id, outreach_id);
    let refusal = resend_sender(&rejecting)
        .send(outreach.clone())
        .await
        .unwrap_err();

    let recorded = recording.send(outreach.clone()).await.unwrap();
    assert_eq!(recorded.message_id, outreach_id);
    assert_eq!(recording.sent().last().unwrap().message_id, outreach_id);
    let logged = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    let send_lines: Vec<_> = logged
        .lines()
        .filter(|line| line.contains("email send finished"))
        .collect();
    assert_eq!(send_lines.len(), 10, "{logged}");
    assert!(send_lines[5].contains("backend=\"smtp\"") && send_lines[5].contains("sent"));
    assert!(
        send_lines[6].contains("backend=\"resend\"")
            && send_lines[6].contains("rejected_permanent")
    );
    assert!(!logged.contains(&notice_id.to_string()), "{logged}");
    assert!(
        !logged.contains(&notice_id.simple().to_string()),
        "{logged}"
    );
    // The HTTP client logs its own lines (host and port); the send lines carry IDs and counts.
    for line in &send_lines[..5] {
        assert!(line.contains("recipients=2"), "{line}");
        assert!(line.contains("idempotency_key=privacy-"), "{line}");
        assert!(line.contains("outcome="), "{line}");
    }
    assert!(logged.contains(&sent.message_id), "{logged}");
    assert!(logged.contains(&resend_sent.message_id), "{logged}");
    assert!(logged.contains(&smtp_key), "{logged}");
    assert!(!logged.contains(&outreach_id));
    let diagnostics = format!(
        "{delivered:?} {recorded:?} {recording:?} {:?}",
        recording.sent()
    );
    assert!(!diagnostics.contains(&signature));
    let everything =
        format!("{outreach:?}\n{refusal:?}\n{logged}\n{failed} {failed:?} {rejected} {rejected:?}");
    for mark in [
        TO_LOCAL,
        "second.leak-check",
        "notice.leak-check",
        NAME_MARK,
        REPLY_LOCAL,
        FROM_LOCAL,
        "FROM-NAME-MARK",
        "https://veytor.test/opt-out",
        TOKEN,
        &outreach_id,
        &signature,
        SUBJECT_MARK,
        TEXT_MARK,
        HTML_MARK,
        "PROVIDER-MESSAGE",
        email_support::TEST_KEY,
    ] {
        assert!(!everything.contains(mark), "{mark} leaked:\n{everything}");
    }
    drop(reserved);
}
