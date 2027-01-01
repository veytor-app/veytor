//! Spec §6 S6, AC 5: `ResendSender` contract tests. A mock Resend API on `127.0.0.1:0` serves
//! the recorded responses in `tests/fixtures/email/resend/`; the request body is compared with
//! the committed snapshot `request_send.json`. The fixtures were written by hand from the
//! provider's documented formats: no account and no real key were used.

mod email_support;

use std::collections::BTreeMap;

use ats_core::email::{
    EmailError, EmailSender, IDEMPOTENCY_HEADER, IdempotencyKey, Mailbox, OutboundEmail,
    ResendSender, is_valid_message_id,
};
use axum::http::Method;
use email_support::*;
use serde_json::Value;

/// Compares the request body with the committed snapshot, after replacing the
/// `Message-ID` with a placeholder. With `VEYTOR_UPDATE_SNAPSHOTS=1`, writes it instead
/// (review the diff before committing it).
fn assert_request_snapshot(body: &[u8], message_id: &str, fixture: &str) {
    let mut actual: Value = serde_json::from_slice(body).expect("the request body is JSON");
    let header = actual["headers"]["Message-ID"].take();
    assert_eq!(header, Value::String(format!("<{message_id}>")));
    actual["headers"]["Message-ID"] = Value::String(MESSAGE_ID_PLACEHOLDER.to_owned());
    let path = fixtures_dir().join(fixture);
    let pretty = format!("{}\n", serde_json::to_string_pretty(&actual).unwrap());
    if std::env::var("VEYTOR_UPDATE_SNAPSHOTS")
        .or_else(|_| std::env::var("TALVORO_UPDATE_SNAPSHOTS"))
        .as_deref()
        == Ok("1")
    {
        std::fs::write(&path, &pretty).unwrap();
        return;
    }
    let committed: Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("snapshot")).unwrap();
    assert_eq!(
        committed,
        actual,
        "the request differs from {}; actual:\n{pretty}",
        path.display()
    );
}

/// AC 5 (success): the snapshotted request with the key only in `Authorization` and the
/// idempotency key in `Idempotency-Key`, mapped to `SentEmail`.
#[tokio::test]
async fn success_sends_the_snapshotted_request_and_returns_the_message_id() {
    let mock = MockResend::start(Fixture::load("success")).await;

    let sent = sender(&mock).send(email()).await.expect("sent");

    assert!(sent.message_id.ends_with("@veytor.test"), "{sent:?}");
    let requests = mock.requests();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.method, Method::POST);
    assert_eq!(request.target, "/emails");
    assert_eq!(request.header("content-type"), Some("application/json"));
    assert_eq!(
        request.header("authorization"),
        Some(format!("Bearer {TEST_KEY}").as_str())
    );
    assert_eq!(request.header("idempotency-key"), Some("invite-0f3e9a"));
    let elsewhere: Vec<_> = request
        .headers
        .iter()
        .filter(|(n, v)| n != "authorization" && v.contains(TEST_KEY))
        .collect();
    assert!(elsewhere.is_empty(), "{elsewhere:?}");
    assert!(!String::from_utf8_lossy(&request.body).contains(TEST_KEY));
    assert_request_snapshot(&request.body, &sent.message_id, "request_send.json");
    let body: Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(body["headers"][IDEMPOTENCY_HEADER], "invite-0f3e9a");
}

/// Resend refuses a reused key with another payload, so a second attempt posts the same bytes.
#[tokio::test]
async fn two_attempts_of_one_message_post_identical_bytes() {
    let mock = MockResend::start(Fixture::load("success")).await;

    let first = sender(&mock).send(email()).await.expect("sent");
    let second = sender(&mock).send(email()).await.expect("sent");

    assert_eq!(first, second);
    let requests = mock.requests();
    assert_eq!(requests[0].body, requests[1].body);
}

/// Each key has its own valid `Message-ID`, and one the caller set is kept.
#[tokio::test]
async fn the_message_id_follows_the_key_unless_the_caller_set_one() {
    let mock = MockResend::start(Fixture::load("success")).await;
    let message = |key: &str| {
        OutboundEmail::new(
            vec![Mailbox::new("ana@example.com").unwrap()],
            "Subject",
            "Body",
            IdempotencyKey::new(key).unwrap(),
        )
        .unwrap()
    };
    // The longest key has characters a `Message-ID` may not hold.
    let long = "/+@<>".repeat(51);

    let mut ids = Vec::new();
    for key in ["invite.1", "invite.2", long.as_str()] {
        let sent = sender(&mock).send(message(key)).await.expect("sent");
        assert!(is_valid_message_id(&sent.message_id), "{sent:?}");
        assert!(sent.message_id.ends_with("@veytor.test"), "{sent:?}");
        ids.push(sent.message_id);
    }
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 3);

    let preset = message("invite.1")
        .with_message_id("abc.123@ats.example.com")
        .unwrap();
    let sent = sender(&mock).send(preset).await.expect("sent");
    assert_eq!(sent.message_id, "abc.123@ats.example.com");
}

/// AC 5 (failures): each recorded response maps by its status alone, and no error carries
/// the provider's message.
#[tokio::test]
async fn recorded_failures_map_by_status() {
    for (fixture, expected) in [
        ("invalid_key", EmailError::NotConfigured),
        (
            "rate_limited",
            EmailError::Rejected {
                permanent: false,
                cause: ats_core::email::RejectionCause::Other,
            },
        ),
        (
            "validation_error",
            EmailError::Rejected {
                permanent: true,
                cause: ats_core::email::RejectionCause::Other,
            },
        ),
    ] {
        let mock = MockResend::start(Fixture::load(fixture)).await;
        let err = sender(&mock).send(email()).await.unwrap_err();
        assert_eq!(err, expected, "{fixture}");
        assert_eq!(mock.requests().len(), 1, "{fixture}: never retried");
        let text = format!("{err} {err:?}");
        assert!(!text.contains("PROVIDER-MESSAGE"), "{fixture}: {text}");
    }
}

/// Statuses without a fixture: other client errors are permanent, conflicts and server
/// failures are not.
#[tokio::test]
async fn other_statuses_map_by_class() {
    for (status, expected) in [
        (
            400,
            EmailError::Rejected {
                permanent: true,
                cause: ats_core::email::RejectionCause::Other,
            },
        ),
        (401, EmailError::NotConfigured),
        (
            409,
            EmailError::Rejected {
                permanent: false,
                cause: ats_core::email::RejectionCause::Other,
            },
        ),
        (
            451,
            EmailError::Rejected {
                permanent: true,
                cause: ats_core::email::RejectionCause::Other,
            },
        ),
        (500, EmailError::Unavailable),
        (503, EmailError::Unavailable),
    ] {
        let mock = MockResend::start(Fixture {
            status,
            headers: BTreeMap::new(),
            body: serde_json::json!({"message": "PROVIDER-MESSAGE"}),
        })
        .await;
        assert_eq!(
            sender(&mock).send(email()).await.unwrap_err(),
            expected,
            "{status}"
        );
    }
}

/// A connection failure confirms that no request was submitted.
#[tokio::test]
async fn an_unreachable_api_definitively_rejects_the_send() {
    let reserved = tokio::net::TcpSocket::new_v4().unwrap();
    reserved.bind(([127, 0, 0, 1], 0).into()).unwrap();
    let port = reserved.local_addr().unwrap().port();
    let from = Mailbox::new("no-reply@veytor.test").unwrap();
    let sender = ResendSender::direct(&settings(format!("http://127.0.0.1:{port}")), from).unwrap();
    assert_eq!(
        sender.send(email()).await.unwrap_err(),
        EmailError::Rejected {
            permanent: false,
            cause: ats_core::email::RejectionCause::Other
        }
    );
    drop(reserved);
}

#[tokio::test]
async fn outreach_resend_validation_does_not_establish_a_bounce() {
    use ats_core::email::RejectionCause;
    for (name, cause) in [
        ("invalid_parameter", RejectionCause::Other),
        ("validation_error", RejectionCause::Other),
        ("invalid_sender", RejectionCause::Other),
    ] {
        let mock = MockResend::start(Fixture {
            status: 422,
            headers: BTreeMap::new(),
            body: serde_json::json!({"name": name, "message": "PROVIDER-MESSAGE"}),
        })
        .await;
        let error = sender(&mock).send(email()).await.unwrap_err();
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
async fn outreach_request_preserves_the_caller_id_and_one_click_headers() {
    let mock = MockResend::start(Fixture::load("success")).await;
    let key = "225f66b0-4862-4a90-aaf2-91fe6a22d6cf";
    let id = "o.225f66b048624a90aaf291fe6a22d6cf.signature@reply.veytor.test";
    let message = OutboundEmail::new(
        vec![Mailbox::new("ada@example.org").unwrap()],
        "Introduction",
        "Hello",
        IdempotencyKey::new(key).unwrap(),
    )
    .unwrap()
    .with_message_id(id)
    .unwrap()
    .with_from_name("Ren\u{e9} via Engineering")
    .unwrap()
    .with_list_unsubscribe("https://veytor.test/v1/outreach/opt-out?token=example-token")
    .unwrap();
    let sent = sender(&mock).send(message).await.unwrap();
    assert_eq!(sent.message_id, id);
    let requests = mock.requests();
    assert_eq!(requests[0].header("idempotency-key"), Some(key));
    assert_request_snapshot(&requests[0].body, id, "request_outreach.json");
}
