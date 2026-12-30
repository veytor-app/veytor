//! Spec §6 S6, AC 1 and AC 4: `SmtpSender` against the Mailpit harness on the loopback
//! interface (`MAILPIT_SMTP_PORT`, `MAILPIT_HTTP_PORT`). Messages are found by their unique
//! `Message-ID`, never as "the latest message", so parallel runs never read each other's mail.

use std::sync::Arc;
use std::time::Duration;

use ats_core::ai::ManualClock;
use ats_core::email::{
    EmailError, EmailSender, EmailTag, IDEMPOTENCY_HEADER, IdempotencyKey, Mailbox, OutboundEmail,
    SmtpSender, SmtpSettings, SmtpTls,
};
use ats_core::testing::mailpit::{Mailpit, MailpitAddress};
use uuid::Uuid;

const WAIT: Duration = Duration::from_secs(10);

fn from() -> Mailbox {
    Mailbox::with_name("no-reply@veytor.test", "Veytor Notifications").unwrap()
}

/// AC 1: a text and HTML message arrives with its recipients, subject, both parts, the
/// configured sender, and the idempotency header.
#[tokio::test]
async fn a_message_with_text_and_html_arrives_in_mailpit() {
    let mailpit = Mailpit::from_env();
    let sender = SmtpSender::new(&mailpit.smtp_settings(), from()).unwrap();
    let key = format!("invite-{}", Uuid::new_v4().simple());
    let subject = "Interview with Ana Souza — Monday 10:00";
    let email = OutboundEmail::new(
        vec![
            Mailbox::with_name("ana.souza@example.com", "Ana Souza").unwrap(),
            Mailbox::new("joao@example.com.br").unwrap(),
        ],
        subject,
        "Hello Ana,\nyour interview is on Monday at 10:00.",
        IdempotencyKey::new(&key).unwrap(),
    )
    .unwrap()
    .with_html_body("<p>Hello Ana,</p><p>your interview is on <b>Monday</b> at 10:00.</p>")
    .with_reply_to(Mailbox::with_name("recruiter@example.com", "Rita, Recruiter").unwrap())
    .with_tags(vec![EmailTag::new("kind", "interview_invite").unwrap()]);

    let sent = sender.send(email).await.expect("sent through Mailpit");
    assert!(sent.message_id.ends_with("@veytor.test"), "{sent:?}");

    let message = mailpit.find_by_message_id(&sent.message_id, WAIT).await;
    assert_eq!(message.message_id, sent.message_id);
    assert_eq!(
        message.from,
        MailpitAddress::new("Veytor Notifications", "no-reply@veytor.test")
    );
    assert_eq!(
        message.to,
        vec![
            MailpitAddress::new("Ana Souza", "ana.souza@example.com"),
            MailpitAddress::new("", "joao@example.com.br"),
        ]
    );
    assert_eq!(
        message.reply_to,
        vec![MailpitAddress::new(
            "Rita, Recruiter",
            "recruiter@example.com"
        )]
    );
    assert_eq!(message.subject, subject);
    // SMTP sends CRLF line endings.
    assert_eq!(
        message.text.replace("\r\n", "\n").trim_end(),
        "Hello Ana,\nyour interview is on Monday at 10:00."
    );
    assert_eq!(
        message.html.trim_end(),
        "<p>Hello Ana,</p><p>your interview is on <b>Monday</b> at 10:00.</p>"
    );
    assert_eq!(message.header(IDEMPOTENCY_HEADER), vec![key.as_str()]);
    assert_eq!(
        message.header("Message-Id"),
        vec![format!("<{}>", sent.message_id).as_str()]
    );
    assert!(
        message
            .header("Content-Type")
            .first()
            .is_some_and(|v| v.starts_with("multipart/alternative")),
        "{:?}",
        message.header("Content-Type")
    );
}

/// A message with accents and an emoji in the subject, the display names and both
/// parts: Mailpit decodes every one of them back to the input, and `Date` comes from the
/// injected clock.
#[tokio::test]
async fn a_message_with_accents_and_an_emoji_round_trips() {
    let mailpit = Mailpit::from_env();
    let clock = Arc::new(ManualClock::new(
        jiff::Timestamp::from_second(1_800_000_000).unwrap(),
    ));
    let from = Mailbox::with_name("no-reply@veytor.test", "Veytor Notifications 📬").unwrap();
    let sender = SmtpSender::new(&mailpit.smtp_settings(), from)
        .unwrap()
        .with_clock(clock);
    let subject = "Invitation: interview with João Araújo — Monday at 10:00 🎉";
    let text = "Hello, João!\nYour interview at the café is on Monday at 10:00.\nSee you then 👋";
    let html =
        "<p>Hello, <b>João</b>!</p><p>Your interview at the café is on Monday at 10:00. 🎉</p>";
    let email = OutboundEmail::new(
        vec![Mailbox::with_name("joao.araujo@example.com.br", "João Araújo 🎓").unwrap()],
        subject,
        text,
        IdempotencyKey::new(&format!("invitation-{}", Uuid::new_v4().simple())).unwrap(),
    )
    .unwrap()
    .with_html_body(html);

    let sent = sender.send(email).await.expect("sent through Mailpit");
    let message = mailpit.find_by_message_id(&sent.message_id, WAIT).await;
    assert_eq!(message.subject, subject);
    assert_eq!(
        message.from,
        MailpitAddress::new("Veytor Notifications 📬", "no-reply@veytor.test")
    );
    assert_eq!(
        message.to,
        vec![MailpitAddress::new(
            "João Araújo 🎓",
            "joao.araujo@example.com.br"
        )]
    );
    assert_eq!(message.text, text);
    assert_eq!(message.html, html);
    assert_eq!(
        message.header("Date"),
        vec!["Fri, 15 Jan 2027 08:00:00 +0000"]
    );
    assert_eq!(message.header("Mime-Version"), vec!["1.0"]);
}

/// A text-only message is a single `text/plain` part, and two messages get distinct IDs.
#[tokio::test]
async fn a_text_only_message_arrives_and_every_message_id_is_unique() {
    let mailpit = Mailpit::from_env();
    let sender = SmtpSender::new(&mailpit.smtp_settings(), from()).unwrap();
    let email = || {
        OutboundEmail::new(
            vec![Mailbox::new("ana@example.com").unwrap()],
            "Reset your password",
            "Use this link to reset your password.",
            IdempotencyKey::new(&format!("reset-{}", Uuid::new_v4().simple())).unwrap(),
        )
        .unwrap()
    };

    let first = sender.send(email()).await.unwrap();
    let second = sender.send(email()).await.unwrap();
    assert_ne!(first.message_id, second.message_id);

    let message = mailpit.find_by_message_id(&first.message_id, WAIT).await;
    assert_eq!(
        message.text.trim_end(),
        "Use this link to reset your password."
    );
    assert_eq!(message.html, "");
    assert!(
        message
            .header("Content-Type")
            .first()
            .is_some_and(|v| v.starts_with("text/plain")),
        "{:?}",
        message.header("Content-Type")
    );
    mailpit.find_by_message_id(&second.message_id, WAIT).await;
}

/// AC 4: with nothing listening on the SMTP port, `send` returns `Unavailable`. The port is
/// bound but not listening for the whole test, so no other process can take it.
#[tokio::test]
async fn an_unreachable_smtp_server_definitively_rejects_the_send() {
    let reserved = tokio::net::TcpSocket::new_v4().unwrap();
    reserved.bind(([127, 0, 0, 1], 0).into()).unwrap();
    let port = reserved.local_addr().unwrap().port();
    let settings = SmtpSettings {
        host: "127.0.0.1".to_owned(),
        port,
        tls: SmtpTls::None,
        credentials: None,
        timeout: Duration::from_secs(5),
    };
    let sender = SmtpSender::new(&settings, from()).unwrap();
    let email = OutboundEmail::new(
        vec![Mailbox::new("ana@example.com").unwrap()],
        "Hi",
        "body",
        IdempotencyKey::new("unreachable-1").unwrap(),
    )
    .unwrap();

    assert_eq!(
        sender.send(email).await.unwrap_err(),
        EmailError::Rejected {
            permanent: false,
            cause: ats_core::email::RejectionCause::Other
        }
    );
    drop(reserved);
}

#[tokio::test]
async fn outreach_smtp_treats_unstructured_replies_as_other() {
    use ats_core::email::RejectionCause;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    for (command, reply, cause) in [
        (
            "RCPT TO:",
            "550 5.1.1 Unknown mailbox\r\n",
            RejectionCause::Other,
        ),
        (
            "RCPT TO:",
            "550 5.1.2 Unknown domain\r\n",
            RejectionCause::Other,
        ),
        ("RCPT TO:", "550 No such mailbox\r\n", RejectionCause::Other),
        (
            "RCPT TO:",
            "550 5.7.1 Policy rejection\r\n",
            RejectionCause::Other,
        ),
        (
            "MAIL FROM:",
            "550 5.1.1 Unknown sender\r\n",
            RejectionCause::Other,
        ),
    ] {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            stream
                .get_mut()
                .write_all(b"220 test ESMTP\r\n")
                .await
                .unwrap();
            let mut line = String::new();
            for _ in 0..3 {
                line.clear();
                assert_ne!(stream.read_line(&mut line).await.unwrap(), 0);
                if line.starts_with(command) {
                    stream.get_mut().write_all(reply.as_bytes()).await.unwrap();
                    return;
                }
                stream.get_mut().write_all(b"250 OK\r\n").await.unwrap();
            }
            panic!("expected {command}");
        });
        let sender = SmtpSender::new(
            &SmtpSettings {
                host: "127.0.0.1".into(),
                port,
                tls: SmtpTls::None,
                credentials: None,
                timeout: WAIT,
            },
            from(),
        )
        .unwrap();
        let message = OutboundEmail::new(
            vec![Mailbox::new("ada@example.org").unwrap()],
            "Notice",
            "Privacy",
            IdempotencyKey::new("notice").unwrap(),
        )
        .unwrap();
        let error = sender.send(message).await.unwrap_err();
        server.await.unwrap();
        assert_eq!(
            error,
            EmailError::Rejected {
                permanent: true,
                cause
            }
        );
    }
}

#[tokio::test]
async fn outreach_mailpit_preserves_the_signed_notice_message_id() {
    use ats_core::outreach::{inbound_email, keys::LinkKeys};
    let keys = LinkKeys::from_lookup(&|name| match name {
        "OUTREACH_LINK_KEY_ID" => Some("k1".into()),
        "OUTREACH_LINK_KEY" => Some("AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=".into()),
        _ => None,
    })
    .unwrap()
    .unwrap();
    let send = Uuid::new_v4();
    let id = inbound_email::notice_id(&keys.current, send, "veytor.test");
    let mailpit = Mailpit::from_env();
    let sender = SmtpSender::new(&mailpit.smtp_settings(), from()).unwrap();
    let email = OutboundEmail::new(
        vec![Mailbox::new("ada@example.org").unwrap()],
        "Notice",
        "Privacy",
        IdempotencyKey::new(&send.to_string()).unwrap(),
    )
    .unwrap()
    .with_message_id(&id)
    .unwrap();
    sender.send(email).await.unwrap();
    let received = mailpit.find_by_message_id(&id, WAIT).await;
    assert!(received.header("List-Unsubscribe").is_empty());
    assert!(received.header("List-Unsubscribe-Post").is_empty());
    let header = received.header("Message-Id");
    assert_eq!(header.len(), 1);
    assert_eq!(
        inbound_email::verify_notice_id(&keys, header[0]),
        Some((send, "k1"))
    );
}

#[tokio::test]
async fn outreach_mailpit_delivers_one_click_headers_with_the_configured_address() {
    let mailpit = Mailpit::from_env();
    let sender = SmtpSender::new(&mailpit.smtp_settings(), from()).unwrap();
    let message_id = Uuid::new_v4();
    let id = format!("o.{}.example@reply.veytor.test", message_id.simple());
    let name = "Ren\u{e9} via Engineering";
    let uri = "https://veytor.test/v1/outreach/opt-out?token=example-token";
    let email = OutboundEmail::new(
        vec![Mailbox::new("ada@example.org").unwrap()],
        "Introduction",
        "Hello",
        IdempotencyKey::new(&message_id.to_string()).unwrap(),
    )
    .unwrap()
    .with_message_id(&id)
    .unwrap()
    .with_from_name(name)
    .unwrap()
    .with_list_unsubscribe(uri)
    .unwrap();
    let sent = sender.send(email).await.unwrap();
    assert_eq!(sent.message_id, id);
    let received = mailpit.find_by_message_id(&id, WAIT).await;
    assert_eq!(received.from, MailpitAddress::new(name, from().address()));
    assert_eq!(received.header("Message-ID"), [format!("<{id}>")]);
    assert_eq!(
        received.header(IDEMPOTENCY_HEADER),
        [message_id.to_string()]
    );
    assert_eq!(received.header("List-Unsubscribe"), [format!("<{uri}>")]);
    assert_eq!(
        received.header("List-Unsubscribe-Post"),
        ["List-Unsubscribe=One-Click"]
    );
}
