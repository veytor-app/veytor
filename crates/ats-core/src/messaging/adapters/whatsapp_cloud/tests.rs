use serde_json::json;

use super::*;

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
