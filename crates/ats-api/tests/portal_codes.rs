//! ATS-002 I3, stage 1 (ADR 0010 section 5, consent spec §7.3): portal sign-in by one-time phone
//! code. A request answers the same whether or not anyone holds the number; the code opens one
//! session, or lists the units that hold the number.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use ats_core::identity::{CodeMessage, RecordingCodeChannel};
use ats_core::testing;
use axum::Router;
use common::portal::{create_candidate, portal_request};
use common::team::{Org, org};
use common::{AuthApp, CapturedLogs, TestResponse, send};
use serde_json::{Value, json};

fn next_peer() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    let n = NEXT.fetch_add(1, Ordering::SeqCst);
    format!("198.51.{}.{}", (n >> 8) & 255, n & 255)
}

struct Fixture {
    app: AuthApp,
    org: Org,
    channel: Arc<RecordingCodeChannel>,
    router: Router,
}

async fn fixture() -> Fixture {
    let app = AuthApp::new().await;
    let org = org(&app, "acme").await;
    let channel = Arc::new(RecordingCodeChannel::new());
    let router = app.router_with_code_channel(channel.clone());
    Fixture {
        app,
        org,
        channel,
        router,
    }
}

impl Fixture {
    async fn candidate(&self, unit: ats_core::ids::BusinessUnitId, name: &str, phone: &str) {
        let response = create_candidate(
            &self.app,
            &self.org.owner_token,
            unit,
            json!({ "full_name": name, "phone": phone }),
        )
        .await;
        assert_eq!(response.status, 201, "{}", response.text);
    }

    async fn post(&self, uri: &str, body: Value) -> TestResponse {
        send(
            &self.router,
            portal_request("POST", uri, None, Some(&body), &next_peer()),
        )
        .await
    }

    async fn request_code(&self, slug: &str, phone: &str) -> TestResponse {
        self.request_code_from(slug, phone, &next_peer()).await
    }

    async fn request_code_from(&self, slug: &str, phone: &str, peer: &str) -> TestResponse {
        let response = send(
            &self.router,
            portal_request(
                "POST",
                "/v1/portal/codes",
                None,
                Some(&json!({ "organization_slug": slug, "phone": phone })),
                peer,
            ),
        )
        .await;
        // The sending runs after the response.
        self.app.background.idle().await;
        response
    }

    fn last_code(&self) -> String {
        match &self.channel.sent().last().expect("a code was sent").message {
            CodeMessage::Code { code, .. } => code.clone(),
            other => panic!("unexpected message {other:?}"),
        }
    }
}

fn token_of(response: &TestResponse) -> String {
    response.json()["challenge_token"]
        .as_str()
        .expect("a challenge token")
        .to_owned()
}

#[tokio::test]
async fn capabilities_follow_the_channel_only() {
    let f = fixture().await;
    let ask = |slug: &'static str, router: &Router| {
        let request = portal_request(
            "GET",
            &format!("/v1/portal/capabilities?organization_slug={slug}"),
            None,
            None,
            "198.51.100.1",
        );
        let router = router.clone();
        async move { send(&router, request).await }
    };
    let configured = ask("acme", &f.router).await;
    assert_eq!(configured.status, 200);
    assert_eq!(
        configured.json(),
        json!({ "phone_sign_in": true, "phone_form": true })
    );
    let unknown = ask("nobody", &f.router).await;
    assert_eq!(
        unknown.json(),
        json!({ "phone_sign_in": false, "phone_form": false })
    );
    let community = ask("acme", &f.app.router).await;
    assert_eq!(
        community.json(),
        json!({ "phone_sign_in": false, "phone_form": false })
    );
}

/// The code message names the organization and never a unit (consent spec §7.3).
#[tokio::test]
async fn the_code_message_names_the_organization() {
    let f = fixture().await;
    f.candidate(f.org.unit, "Ana", "+14155550100").await;
    f.request_code("acme", "+14155550100").await;
    let sent = f.channel.sent();
    let last = sent.last().expect("a code was sent");
    let CodeMessage::Code {
        organization_name, ..
    } = &last.message
    else {
        panic!("unexpected message {:?}", last.message)
    };
    assert_eq!(organization_name, "acme Inc.");
}

#[tokio::test]
async fn a_request_answers_the_same_for_every_number_and_organization() {
    let f = fixture().await;
    f.candidate(f.org.unit, "Ana", "+14155550100").await;
    let held = f.request_code("acme", "+14155550100").await;
    assert_eq!(held.status, 202);
    assert_eq!(f.channel.sent().len(), 1);
    let unheld = f.request_code("acme", "+14155550199").await;
    let unknown_org = f.request_code("nobody", "+14155550100").await;
    // Only the held number sent a message.
    assert_eq!(f.channel.sent().len(), 1);
    for other in [&unheld, &unknown_org] {
        assert_eq!(other.status, held.status);
        assert_eq!(other.content_type(), held.content_type());
        assert_eq!(
            other.json().as_object().unwrap().keys().collect::<Vec<_>>(),
            held.json().as_object().unwrap().keys().collect::<Vec<_>>()
        );
        assert_eq!(token_of(other).len(), token_of(&held).len());
    }
}

#[tokio::test]
async fn a_throttled_request_answers_like_the_others_and_stores_nothing() {
    let f = fixture().await;
    f.candidate(f.org.unit, "Ana", "+14155550100").await;
    for _ in 0..2 {
        assert_eq!(f.request_code("acme", "+14155550100").await.status, 202);
    }
    let rows = |sql: &'static str| {
        let pool = f.app.pool.clone();
        async move { testing::system_scalar(&pool, sql).await.unwrap() }
    };
    let before = rows("SELECT count(*)::text FROM identity_challenges").await;
    let third = f.request_code("acme", "+14155550100").await;
    assert_eq!(third.status, 202);
    assert_eq!(token_of(&third).len(), 43);
    assert_eq!(
        rows("SELECT count(*)::text FROM identity_challenges").await,
        before
    );
    // The decoy token names no row.
    let verify = f
        .post(
            "/v1/portal/codes/verify",
            json!({ "challenge_token": token_of(&third), "code": "123456" }),
        )
        .await;
    assert_eq!(verify.status, 422);
}

/// ADR 0010 section 5, **No enumeration**: an address over its per-IP limit gets the same `202`
/// with a token that names no row, for a held and an unheld number alike, and nothing is sent.
#[tokio::test]
async fn a_request_over_the_per_ip_limit_answers_like_the_others_and_sends_nothing() {
    let f = fixture().await;
    f.candidate(f.org.unit, "Ana", "+14155550100").await;
    let peer = "198.51.100.200";
    // Spend the address's window on a number nobody holds.
    for _ in 0..ats_core::portal::throttle::IP_LIMIT {
        assert_eq!(
            f.request_code_from("acme", "+14155550199", peer)
                .await
                .status,
            202
        );
    }
    let rows = testing::system_scalar(
        &f.app.pool,
        "SELECT count(*)::text FROM identity_challenges",
    )
    .await
    .unwrap();
    let sent = f.channel.sent().len();
    let held = f.request_code_from("acme", "+14155550100", peer).await;
    let unheld = f.request_code_from("acme", "+14155550199", peer).await;
    for response in [&held, &unheld] {
        assert_eq!(response.status, 202, "{}", response.text);
        assert_eq!(token_of(response).len(), 43);
    }
    assert_eq!(f.channel.sent().len(), sent, "nothing was sent");
    assert_eq!(
        testing::system_scalar(
            &f.app.pool,
            "SELECT count(*)::text FROM identity_challenges"
        )
        .await
        .unwrap(),
        rows,
        "no challenge was stored"
    );
    // Another address is not limited: the held number gets its message.
    let other = f
        .request_code_from("acme", "+14155550100", "198.51.100.201")
        .await;
    assert_eq!(other.status, 202);
    assert_eq!(f.channel.sent().len(), sent + 1);
}

#[tokio::test]
async fn a_code_signs_in_once_and_the_cookie_opens_the_overview() {
    let f = fixture().await;
    f.candidate(f.org.unit, "Ana", "+14155550100").await;
    let logs = CapturedLogs::default();
    let _guard = logs.install();
    let accepted = f.request_code("acme", "+14155550100").await;
    let token = token_of(&accepted);
    let code = f.last_code();
    let request = portal_request(
        "POST",
        "/v1/portal/codes/verify",
        None,
        Some(&json!({ "challenge_token": token, "code": code })),
        &next_peer(),
    );
    let verified = send(&f.router, common::with_old_cookie(request, "portal")).await;
    assert_eq!(verified.status, 200, "{}", verified.text);
    verified.assert_sets_and_clears_old("portal");
    assert!(verified.set_cookie().starts_with("__Host-veytor_portal="));
    // An unenrolled phone sees no name, email or phone (ADR 0010 section 5).
    assert!(verified.json()["candidate"].is_null());
    assert_eq!(verified.json()["signed_in_with"], "phone_code");
    assert_eq!(verified.json()["can_grant_consent"], false);
    assert_eq!(verified.json()["grant_blocked_reason"], "not_enrolled");
    assert!(verified.json()["ai_evaluations"].is_null());
    let cookie = verified
        .set_cookie()
        .split(';')
        .next()
        .unwrap()
        .trim_start_matches("__Host-veytor_portal=")
        .to_owned();
    let me = send(
        &f.router,
        portal_request("GET", "/v1/portal/me", Some(&cookie), None, &next_peer()),
    )
    .await;
    assert_eq!(me.status, 200);
    // The same code a second time is refused, with the answer of any wrong code.
    let again = f
        .post(
            "/v1/portal/codes/verify",
            json!({ "challenge_token": token, "code": code }),
        )
        .await;
    assert_eq!(again.status, 422);
    assert_eq!(again.json()["errors"][0]["code"], "code.invalid");
    assert!(!logs.contents().contains(&code), "the code reached a log");
    assert!(!logs.contents().contains("+14155550100"));
}

#[tokio::test]
async fn every_failure_answers_the_same_422() {
    let f = fixture().await;
    f.candidate(f.org.unit, "Ana", "+14155550100").await;
    let accepted = f.request_code("acme", "+14155550100").await;
    let code = f.last_code();
    let wrong = if code == "000000" { "000001" } else { "000000" };
    let bodies = [
        json!({ "challenge_token": token_of(&accepted), "code": wrong }),
        json!({ "challenge_token": token_of(&accepted), "code": "12" }),
        json!({ "challenge_token": "not-a-token", "code": code }),
        json!({ "challenge_token": "A".repeat(43), "code": code }),
    ];
    let mut answers = Vec::new();
    for body in bodies {
        let response = f.post("/v1/portal/codes/verify", body).await;
        assert_eq!(response.status, 422);
        answers.push(response.json()["errors"].clone());
    }
    assert!(answers.windows(2).all(|pair| pair[0] == pair[1]));
}

#[tokio::test]
async fn a_number_held_in_two_units_lists_them_and_a_selection_signs_in() {
    let f = fixture().await;
    let berlin = testing::create_business_unit(&f.app.pool, f.org.id, "Berlin").await;
    f.candidate(f.org.unit, "Ana", "+14155550100").await;
    f.candidate(berlin, "Bruno", "+14155550100").await;
    let accepted = f.request_code("acme", "+14155550100").await;
    assert_eq!(f.channel.sent().len(), 1);
    let verified = f
        .post(
            "/v1/portal/codes/verify",
            json!({ "challenge_token": token_of(&accepted), "code": f.last_code() }),
        )
        .await;
    assert_eq!(verified.status, 200);
    assert!(verified.headers.get("set-cookie").is_none());
    let units = verified.json()["units"].as_array().unwrap().clone();
    assert_eq!(units.len(), 2);
    let bruno = units
        .iter()
        .find(|unit| unit["business_unit_name"] == "Berlin")
        .unwrap();
    let selected = f
        .post(
            "/v1/portal/codes/select",
            json!({ "selection_token": bruno["selection_token"] }),
        )
        .await;
    assert_eq!(selected.status, 200, "{}", selected.text);
    assert_eq!(selected.json()["signed_in_with"], "phone_code");
    assert_eq!(
        selected.json()["controller"]["business_unit_name"],
        "Berlin"
    );
    let reused = f
        .post(
            "/v1/portal/codes/select",
            json!({ "selection_token": bruno["selection_token"] }),
        )
        .await;
    assert_eq!(reused.status, 400);
}

#[tokio::test]
async fn the_phone_must_be_valid_and_the_origin_and_key_rules_hold() {
    let f = fixture().await;
    let invalid = f
        .post(
            "/v1/portal/codes",
            json!({ "organization_slug": "acme", "phone": "not a phone" }),
        )
        .await;
    assert_eq!(invalid.status, 422);
    for uri in [
        "/v1/portal/codes",
        "/v1/portal/codes/verify",
        "/v1/portal/codes/select",
    ] {
        let mut request = portal_request("POST", uri, None, Some(&json!({})), &next_peer());
        request.headers_mut().remove("origin");
        assert_eq!(send(&f.router, request).await.status, 403, "{uri}");
        let mut request = portal_request("POST", uri, None, Some(&json!({})), &next_peer());
        request
            .headers_mut()
            .insert("authorization", "Bearer abc".parse().unwrap());
        assert_eq!(send(&f.router, request).await.status, 401, "{uri}");
    }
}

/// The `202` arrives before the channel is released (consent spec I3 criterion 4): the send
/// runs after the response.
#[tokio::test]
async fn the_accepted_response_arrives_before_the_channel_is_released() {
    let f = fixture().await;
    f.candidate(f.org.unit, "Ana", "+14155550100").await;
    let held = f.channel.hold();
    let accepted = f
        .post(
            "/v1/portal/codes",
            json!({ "organization_slug": "acme", "phone": "+14155550100" }),
        )
        .await;
    assert_eq!(accepted.status, 202, "{}", accepted.text);
    assert!(
        f.channel.sent().is_empty(),
        "the send waited for the response"
    );
    held.release();
    f.app.background.idle().await;
    assert_eq!(f.channel.sent().len(), 1);
}
