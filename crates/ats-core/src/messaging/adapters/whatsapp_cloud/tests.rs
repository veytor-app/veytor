use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;

use super::*;
use crate::messaging::delivery::SEND_DEADLINE;

fn message(body: OutboundBody) -> OutboundMessage {
    OutboundMessage {
        recipient: Secret::new("+15551230000".to_owned()),
        body,
    }
}

fn template(name: &str, language: &str, parameters: &[&str], buttons: &[&str]) -> OutboundBody {
    let secrets = |values: &[&str]| {
        values
            .iter()
            .map(|v| Secret::new((*v).to_owned()))
            .collect()
    };
    OutboundBody::Template {
        name: name.to_owned(),
        language: language.to_owned(),
        parameters: secrets(parameters),
        buttons: secrets(buttons),
    }
}

#[test]
fn a_text_request() {
    let text = OutboundBody::Text(Secret::new("Why this role?".to_owned()));
    assert_eq!(
        WhatsappCloud::payload(&message(text)),
        json!({
            "messaging_product": "whatsapp",
            "recipient_type": "individual",
            "to": "15551230000",
            "type": "text",
            "text": { "preview_url": false, "body": "Why this role?" },
        })
    );
}

#[test]
fn opening_requests_in_both_locales_carry_their_parameters_and_buttons() {
    for language in ["en_US", "pt_BR"] {
        let body = template("opening", language, &["Acme", "3"], &["one", "two"]);
        let button = |index: &str, payload: &str| {
            json!({
                "type": "button",
                "sub_type": "quick_reply",
                "index": index,
                "parameters": [{ "type": "payload", "payload": payload }],
            })
        };
        assert_eq!(
            WhatsappCloud::payload(&message(body))["template"],
            json!({
                "name": "opening",
                "language": { "code": language },
                "components": [
                    { "type": "body", "parameters": [
                        { "type": "text", "text": "Acme" },
                        { "type": "text", "text": "3" },
                    ]},
                    button("0", "one"),
                    button("1", "two"),
                ],
            })
        );
    }
}

#[test]
fn a_resume_request_has_no_buttons() {
    let body = template("resume", "pt_BR", &["Engineer"], &[]);
    assert_eq!(
        WhatsappCloud::payload(&message(body))["template"],
        json!({
            "name": "resume",
            "language": { "code": "pt_BR" },
            "components": [
                { "type": "body", "parameters": [{ "type": "text", "text": "Engineer" }] },
            ],
        })
    );
}

#[test]
fn graph_errors_map_to_the_send_outcomes() {
    let outcome = |status: u16, code: i64| {
        let body = json!({ "error": { "message": "canary", "code": code } });
        send_failure(failure(StatusCode::from_u16(status).unwrap(), &body))
    };
    for (status, code) in [
        (500, 0),
        (503, 131_016),
        (429, 0),
        (400, 4),
        (400, 130_429),
        (400, 131_048),
        (400, 131_056),
    ] {
        assert_eq!(
            outcome(status, code),
            SendFailure::Retryable,
            "{status} {code}"
        );
    }
    assert_eq!(outcome(400, 131_050), SendFailure::OptedOut);
    for (status, code, expected) in [
        (401, 190, "access_refused"),
        (400, 131_026, "provider_refused"),
        (400, 132_001, "provider_refused"),
        (404, 0, "provider_refused"),
    ] {
        assert_eq!(
            outcome(status, code),
            SendFailure::Permanent { code: expected }
        );
    }
}

#[test]
fn only_v21_or_later_over_https_or_loopback_starts() {
    let settings = |url: &str| {
        GraphSettings::from_lookup(&|name| (name == BASE_URL_VARIABLE).then(|| url.to_owned()))
    };
    for url in [
        "https://graph.facebook.com/v21.0",
        "https://graph.facebook.com/v23.0/",
        "http://127.0.0.1:4000/v21.0",
    ] {
        assert!(settings(url).is_ok(), "{url}");
    }
    for url in [
        "https://graph.facebook.com/v20.0",
        "https://graph.facebook.com",
        "http://graph.facebook.com/v21.0",
        "https://token@graph.facebook.com/v21.0",
        "not a url",
    ] {
        assert!(settings(url).is_err(), "{url}");
    }
    let default = GraphSettings::from_lookup(&|_| None).unwrap();
    assert_eq!(default.media_hosts, [DEFAULT_MEDIA_HOST]);
}

#[test]
fn a_template_body_numbers_the_placeholders_in_order() {
    assert_eq!(
        template_body("{organization_name}: {job_title}, {organization_name} {link}").as_deref(),
        Some("{{1}}: {{2}}, {{3}} {{4}}")
    );
}

/// ADR 0018 A1: no request leaves for a free-form message outside the window, or without an
/// account. The base URL answers nothing, so a request would be `Retryable`.
#[tokio::test]
async fn refusals_happen_before_any_request() {
    let settings = GraphSettings::from_lookup(&|name| {
        (name == BASE_URL_VARIABLE).then(|| "http://127.0.0.1:9/v21.0".to_owned())
    })
    .unwrap();
    let adapter = WhatsappCloud::direct(settings, None).unwrap();
    let account = ChannelAccount {
        id: crate::ids::ChannelAccountId::new(),
        kind: ChannelKind::Whatsapp,
        sender_id: "1".to_owned(),
        provider_account_id: "2".to_owned(),
        access_secret: Secret::new("canary-token".to_owned()),
        webhook_secret: None,
    };
    let text = message(OutboundBody::Text(Secret::new("hi".to_owned())));
    assert_eq!(
        adapter
            .send(Some(&account), &text, WindowDecision::TemplateRequired)
            .await,
        Err(SendFailure::Permanent {
            code: "template_required"
        })
    );
    assert_eq!(
        adapter
            .send(None, &text, WindowDecision::NotApplicable)
            .await,
        Err(SendFailure::Permanent {
            code: "account_missing"
        })
    );
    assert!(!format!("{adapter:?}").contains("canary"));
}

/// A provider that answers every request `200` with a body it never finishes: it closes the
/// connection, or with `stall` it keeps it open. Returns the adapter and the request count.
async fn unfinished_answers(stall: bool) -> (WhatsappCloud, ChannelAccount, Arc<AtomicUsize>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let base = format!("http://{}/v21.0", listener.local_addr().unwrap());
    let requests = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&requests);
    tokio::spawn(async move {
        let mut open = Vec::new();
        loop {
            let (mut connection, _) = listener.accept().await.unwrap();
            let mut request = [0; 4096];
            assert!(connection.read(&mut request).await.unwrap() > 0);
            counted.fetch_add(1, Ordering::SeqCst);
            connection
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\n{\"messages\"")
                .await
                .unwrap();
            if stall {
                open.push(connection);
            }
        }
    });
    let settings =
        GraphSettings::from_lookup(&|name| (name == BASE_URL_VARIABLE).then(|| base.clone()))
            .unwrap();
    let account = ChannelAccount {
        id: crate::ids::ChannelAccountId::new(),
        kind: ChannelKind::Whatsapp,
        sender_id: "1".to_owned(),
        provider_account_id: "2".to_owned(),
        access_secret: Secret::new("token".to_owned()),
        webhook_secret: None,
    };
    let adapter = WhatsappCloud::direct(settings, None).unwrap();
    (adapter, account, requests)
}

/// Meta accepted the message, so it is not sent again, whether the answer breaks off or stalls
/// until after the delivery's own deadline would have given up.
#[tokio::test]
async fn an_accepted_send_with_an_unfinished_answer_is_not_retried() {
    for stall in [false, true] {
        let (adapter, account, requests) = unfinished_answers(stall).await;
        let text = message(OutboundBody::Text(Secret::new("hi".to_owned())));
        let sent = tokio::time::timeout(
            SEND_DEADLINE,
            adapter.send(Some(&account), &text, WindowDecision::NotApplicable),
        )
        .await
        .expect("the adapter answers inside the send deadline");
        assert_eq!(
            sent,
            Err(SendFailure::Permanent {
                code: "answer_unreadable"
            }),
            "stall: {stall}"
        );
        assert_eq!(requests.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn a_media_lookup_with_an_unfinished_answer_is_retryable() {
    let (adapter, account, _) = unfinished_answers(false).await;
    let media = MediaRef(Secret::new("9".to_owned()));
    assert_eq!(
        adapter.fetch_media(&account, &media).await.err(),
        Some(MediaError::Retryable)
    );
}

#[test]
fn media_must_match_its_metadata_and_be_bounded_ogg() {
    let bytes = crate::ai::ogg::opus_fixture(601, &[]);
    let digest = hex::encode(digest::digest(&digest::SHA256, &bytes));
    let metadata = json!({"mime_type":"audio/ogg; codecs=opus", "sha256":digest});
    assert!(validate_media(&metadata, bytes.clone()).is_ok());
    for invalid in [
        json!({"mime_type":"audio/mp4"}),
        json!({"mime_type":"audio/ogg","sha256":"wrong"}),
        json!({"mime_type":"audio/ogg","sha256":123}),
    ] {
        assert!(validate_media(&invalid, bytes.clone()).is_err());
    }
    assert!(validate_media(&metadata, b"not ogg".to_vec()).is_err());
    let mut oversized = bytes;
    oversized.resize(MAX_MEDIA_BYTES + 1, 0);
    assert!(validate_media(&json!({"mime_type":"audio/ogg"}), oversized).is_err());
}

#[test]
fn both_openings_match_the_approved_bodies_and_require_the_new_wording() {
    let docs = include_str!("../../../../../../docs/deployment/messaging.md");
    for (locale, heading) in [
        (NoticeLocale::EnUs, "Opening, English"),
        (NoticeLocale::PtBr, "Opening, Portuguese"),
    ] {
        let body = docs
            .split(heading)
            .nth(1)
            .unwrap()
            .split("```text\n")
            .nth(1)
            .unwrap()
            .split("\n```")
            .next()
            .unwrap();
        let sentence = body.lines().next().unwrap();
        let mut template = json!({"status":"APPROVED","components":[
            {"type":"BODY","text":body},
            {"type":"BUTTONS","buttons":[{"type":"QUICK_REPLY","text":"1"},{"type":"QUICK_REPLY","text":"2"}]}
        ]});
        assert!(is_the_opening(&template, locale));
        template["components"][0]["text"] = json!(body.replace(sentence, "Text only."));
        assert!(!is_the_opening(&template, locale));
    }
}

#[test]
fn a_listed_template_gives_its_parameters_buttons_and_fixed_text() {
    let listed = serde_json::json!({
        "name": "intro", "language": "en_US", "status": "APPROVED",
        "components": [
            {"type": "HEADER", "format": "TEXT", "text": "A role"},
            {"type": "BODY", "text": "Hi {{1}}, {{2}} and {{1}}."},
            {"type": "FOOTER", "text": "Reply STOP"},
            {"type": "BUTTONS", "buttons": [
                {"type": "QUICK_REPLY", "text": "STOP"},
                {"type": "URL", "text": "Read", "url": "https://example.com"}
            ]}
        ]
    });
    let found = super::definition(&listed).expect("a template");
    assert_eq!(found.body_parameters, 2);
    assert_eq!(
        found.text.parts().collect::<Vec<_>>(),
        [
            "A role",
            "Hi {{1}}, {{2}} and {{1}}.",
            "Reply STOP",
            "STOP",
            "Read"
        ]
    );
    assert_eq!(
        found
            .text
            .buttons
            .iter()
            .map(|b| b.quick_reply)
            .collect::<Vec<_>>(),
        [true, false]
    );
}
