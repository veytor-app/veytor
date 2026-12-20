//! ATS-002 I3 criterion 7 (consent spec §7.3, revision 12): a phone session reads a request's
//! status, never its text or the effective profile's policy signals, at every tier (unenrolled,
//! enrolled, recovery); its filing responses are the phone projection; its list has no deadline
//! order and no overdue flag. An email-link session keeps the full view.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use ats_core::ai::Clock;
use ats_core::country_packs::Purpose;
use ats_core::identity::{CodeMessage, RecordingCodeChannel};
use ats_core::privacy::consents::ConsentAction;
use ats_core::testing;
use ats_core::testing::ai_feature::append_consent;
use axum::Router;
use axum::http::HeaderValue;
use common::portal::{create_candidate, insert_portal_session, portal_request};
use common::team::{Org, org};
use common::{AuthApp, TestResponse, send};
use serde_json::json;

fn next_peer() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    let n = NEXT.fetch_add(1, Ordering::SeqCst);
    format!("198.53.{}.{}", (n >> 8) & 255, n & 255)
}

const PHONE: &str = "+14155550100";

struct Fixture {
    app: AuthApp,
    org: Org,
    channel: Arc<RecordingCodeChannel>,
    router: Router,
    candidate: ats_core::ids::CandidateId,
    revision: i64,
}

async fn fixture() -> Fixture {
    let app = AuthApp::new().await;
    let org = org(&app, "acme").await;
    let channel = Arc::new(RecordingCodeChannel::new());
    let router = app.router_with_code_channel(channel.clone());
    let created = create_candidate(
        &app,
        &org.owner_token,
        org.unit,
        json!({ "full_name": "Ana Souza", "email": "ana@example.com", "phone": PHONE }),
    )
    .await;
    assert_eq!(created.status, 201, "{}", created.text);
    let candidate = ats_core::ids::CandidateId::from_uuid(
        uuid::Uuid::parse_str(created.json()["id"].as_str().unwrap()).unwrap(),
    );
    let revision = created.json()["phone_revision"].as_i64().unwrap();
    Fixture {
        app,
        org,
        channel,
        router,
        candidate,
        revision,
    }
}

impl Fixture {
    /// A staff identity check that names the phone enrolls it.
    async fn enroll(&self) {
        let response = common::call(
            &self.router,
            "POST",
            &format!(
                "/v1/business-units/{}/candidates/{}/phone-enrollment",
                self.org.unit, self.candidate
            ),
            &self.org.owner_token,
            Some(json!({
                "received_via": "in_person",
                "received_on": self.app.clock.now().to_string()[..10],
                "identity_checked": true, "phone_checked": true,
                "phone_revision": self.revision,
            })),
        )
        .await;
        assert_eq!(response.status, 200, "{}", response.text);
    }

    /// Signs in by code and returns the session cookie.
    async fn sign_in(&self) -> String {
        let accepted = send(
            &self.router,
            portal_request(
                "POST",
                "/v1/portal/codes",
                None,
                Some(&json!({ "organization_slug": "acme", "phone": PHONE })),
                &next_peer(),
            ),
        )
        .await;
        assert_eq!(accepted.status, 202, "{}", accepted.text);
        self.app.background.idle().await;
        let code = match &self.channel.sent().last().expect("a code").message {
            CodeMessage::Code { code, .. } => code.clone(),
            other => panic!("unexpected message {other:?}"),
        };
        let verified = send(
            &self.router,
            portal_request(
                "POST",
                "/v1/portal/codes/verify",
                None,
                Some(&json!({
                    "challenge_token": accepted.json()["challenge_token"],
                    "code": code,
                })),
                &next_peer(),
            ),
        )
        .await;
        assert_eq!(verified.status, 200, "{}", verified.text);
        verified.portal_cookie()
    }

    /// Sends a recovery code by staff and redeems it; returns the session cookie.
    async fn recovery(&self) -> String {
        let sent = common::call(
            &self.router,
            "POST",
            &format!(
                "/v1/business-units/{}/candidates/{}/recovery-code",
                self.org.unit, self.candidate
            ),
            &self.org.owner_token,
            Some(json!({
                "received_via": "phone_call",
                "received_on": self.app.clock.now().to_string()[..10],
                "identity_checked": true, "phone_checked": true,
                "phone_revision": self.revision,
            })),
        )
        .await;
        assert_eq!(sent.status, 202, "{}", sent.text);
        self.app.background.idle().await;
        let (code, handle) = match &self.channel.sent().last().expect("a message").message {
            CodeMessage::Recovery { code, link } => (
                code.clone(),
                link.split_once("/recover#")
                    .expect("a fragment")
                    .1
                    .to_owned(),
            ),
            other => panic!("unexpected message {other:?}"),
        };
        let recovered = send(
            &self.router,
            portal_request(
                "POST",
                "/v1/portal/codes/recover",
                None,
                Some(&json!({ "handle": handle, "code": code })),
                &next_peer(),
            ),
        )
        .await;
        assert_eq!(recovered.status, 200, "{}", recovered.text);
        recovered.portal_cookie()
    }

    /// A link session of the candidate.
    async fn link(&self) -> String {
        let (_, token) = insert_portal_session(
            &self.app.pool,
            self.org.id,
            self.org.unit,
            self.candidate,
            "link@ats.veytor.test",
            self.app.clock.now(),
        )
        .await;
        token.cookie_value().to_owned()
    }

    /// One cookie per phone tier, in a fixed order.
    async fn tiers(&self) -> [(&'static str, String); 3] {
        let unenrolled = self.sign_in().await;
        self.enroll().await;
        let enrolled = self.sign_in().await;
        let recovery = self.recovery().await;
        [
            ("unenrolled", unenrolled),
            ("enrolled", enrolled),
            ("recovery", recovery),
        ]
    }

    async fn get(&self, uri: &str, cookie: &str) -> TestResponse {
        send(
            &self.router,
            portal_request("GET", uri, Some(cookie), None, &next_peer()),
        )
        .await
    }

    /// Files a request and returns its ID.
    async fn file(&self, cookie: &str, kind: &str, message: Option<&str>) -> String {
        let key = uuid::Uuid::new_v4().to_string();
        let body = match message {
            Some(message) => json!({ "kind": kind, "message": message }),
            None => json!({ "kind": kind }),
        };
        let mut request = portal_request(
            "POST",
            "/v1/portal/requests",
            Some(cookie),
            Some(&body),
            &next_peer(),
        );
        request
            .headers_mut()
            .insert("idempotency-key", HeaderValue::from_str(&key).unwrap());
        let response = send(&self.router, request).await;
        assert_eq!(response.status, 201, "{}", response.text);
        response.json()["id"].as_str().unwrap().to_owned()
    }

    /// Every `GET /v1/portal/*` operation of the document, with its path parameters filled from
    /// `request` and `consent`.
    async fn reads(&self, cookie: &str, request: &str, consent: &str) -> Vec<(String, String)> {
        let doc = serde_json::to_value(ats_api::openapi::served_document()).unwrap();
        let mut out = Vec::new();
        for (path, item) in doc["paths"].as_object().unwrap() {
            if !path.starts_with("/v1/portal/") || item.get("get").is_none() {
                continue;
            }
            let mut uri = path.clone();
            for (param, value) in [("{id}", request), ("{consent_id}", consent)] {
                uri = uri.replace(param, value);
            }
            assert!(!uri.contains('{'), "an unfilled path parameter: {uri}");
            let response = self.get(&uri, cookie).await;
            out.push((uri, response.text));
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }
}

#[tokio::test]
async fn no_read_reveals_a_request_text_at_any_phone_tier() {
    const CANARY: &str = "CANARY-MESSAGE-3c9d";
    const REPLY: &str = "CANARY-RESPONSE-71ab";
    let f = fixture().await;
    let link = f.link().await;
    let id = f.file(&link, "human_review", Some(CANARY)).await;
    let mut tx = testing::tenant_tx(&f.app.pool, f.org.id).await;
    testing::execute_plain(
        &mut tx,
        &format!(
            "UPDATE privacy_requests SET response = '{REPLY}', status = 'completed',
                    resolution = 'changed', completed_at = '{}'::timestamptz
             WHERE id = '{id}'",
            f.app.clock.now()
        ),
    )
    .await;
    tx.commit().await.expect("commit");
    let consent = append_consent(
        &f.app.pool,
        f.org.id,
        f.org.unit,
        f.candidate,
        Purpose::AiScoring,
        ConsentAction::Granted,
        999,
        None,
        f.app.clock.now(),
    )
    .await;
    let consent_id = consent.id.to_string();

    for (tier, cookie) in f.tiers().await {
        for (uri, body) in f.reads(&cookie, &id, &consent_id).await {
            assert!(!body.contains(CANARY), "{tier} {uri}: {body}");
            assert!(!body.contains(REPLY), "{tier} {uri}: {body}");
        }
    }
    // The same reads in a link session do show it.
    let reads = f.reads(&link, &id, &consent_id).await;
    let detail = reads
        .iter()
        .find(|(uri, _)| uri == &format!("/v1/portal/requests/{id}"))
        .expect("the detail");
    assert!(detail.1.contains(CANARY), "{}", detail.1);
    assert!(detail.1.contains(REPLY), "{}", detail.1);
}

#[tokio::test]
async fn a_residence_change_changes_no_phone_response() {
    let f = fixture().await;
    let link = f.link().await;
    let id = f.file(&link, "human_review", Some("Please review.")).await;
    let before_link = f.get("/v1/portal/me", &link).await.json();
    let before_due = f
        .get(&format!("/v1/portal/requests/{id}"), &link)
        .await
        .json()["due_at"]
        .clone();
    assert!(before_due.is_string());
    let stored_due: String = testing::system_scalar(
        &f.app.pool,
        &format!("SELECT due_at::text FROM privacy_requests WHERE id = '{id}'"),
    )
    .await
    .unwrap();

    let tiers = f.tiers().await;
    let mut before = Vec::new();
    for (tier, cookie) in &tiers {
        for locale in ["", "?locale=pt-BR"] {
            let me = f.get(&format!("/v1/portal/me{locale}"), cookie).await;
            assert_eq!(me.status, 200, "{tier}: {}", me.text);
            before.push(me.text);
        }
        before.push(
            f.get(&format!("/v1/portal/requests/{id}"), cookie)
                .await
                .text,
        );
    }

    // The residence moves to a pack with other deadlines and another hold.
    let changed = common::call(
        &f.router,
        "PATCH",
        &format!(
            "/v1/business-units/{}/candidates/{}",
            f.org.unit, f.candidate
        ),
        &f.org.owner_token,
        Some(json!({ "country_code": "US" })),
    )
    .await;
    assert_eq!(changed.status, 200, "{}", changed.text);

    let mut after = Vec::new();
    for (tier, cookie) in &tiers {
        for locale in ["", "?locale=pt-BR"] {
            let me = f.get(&format!("/v1/portal/me{locale}"), cookie).await;
            assert_eq!(me.status, 200, "{tier}: {}", me.text);
            after.push(me.text);
        }
        after.push(
            f.get(&format!("/v1/portal/requests/{id}"), cookie)
                .await
                .text,
        );
    }
    assert_eq!(before, after, "a phone response changed with the residence");

    // The change is real for a link session (its retention date follows the effective profile),
    // and the stored deadline did not move.
    let after_link = f.get("/v1/portal/me", &link).await.json();
    assert_ne!(
        before_link["profile"]["retention_until"],
        after_link["profile"]["retention_until"]
    );
    assert_eq!(
        f.get(&format!("/v1/portal/requests/{id}"), &link)
            .await
            .json()["due_at"],
        before_due
    );
    assert_eq!(
        testing::system_scalar(
            &f.app.pool,
            &format!("SELECT due_at::text FROM privacy_requests WHERE id = '{id}'")
        )
        .await
        .unwrap(),
        stored_due
    );
}

#[tokio::test]
async fn filing_responses_are_the_phone_projection() {
    let f = fixture().await;
    f.enroll().await;
    let cookie = f.sign_in().await;
    for (kind, message) in [
        ("human_review", Some("Review my application.")),
        ("dispute", Some("The score is wrong.")),
        ("export", None),
        ("erasure", None),
    ] {
        let key = uuid::Uuid::new_v4().to_string();
        let body = match message {
            Some(message) => json!({ "kind": kind, "message": message }),
            None => json!({ "kind": kind }),
        };
        let filed = {
            let mut request = portal_request(
                "POST",
                "/v1/portal/requests",
                Some(&cookie),
                Some(&body),
                &next_peer(),
            );
            request
                .headers_mut()
                .insert("idempotency-key", HeaderValue::from_str(&key).unwrap());
            send(&f.router, request).await
        };
        assert_eq!(filed.status, 201, "{kind}: {}", filed.text);
        let value = filed.json();
        let mut keys: Vec<&str> = value
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "completed_at",
                "created_at",
                "due_at",
                "id",
                "kind",
                "received_via",
                "status"
            ],
            "{kind}: {}",
            filed.text
        );
        assert!(value["due_at"].is_null(), "{kind}: {}", filed.text);
        assert!(value["completed_at"].is_null(), "{kind}: {}", filed.text);

        // The replay under the same key returns the same projection.
        let mut replay = portal_request(
            "POST",
            "/v1/portal/requests",
            Some(&cookie),
            Some(&body),
            &next_peer(),
        );
        replay
            .headers_mut()
            .insert("idempotency-key", HeaderValue::from_str(&key).unwrap());
        let replayed = send(&f.router, replay).await;
        assert_eq!(replayed.status, 200, "{kind}: {}", replayed.text);
        assert_eq!(replayed.json(), value, "{kind}");
    }
}

#[tokio::test]
async fn the_request_list_is_ordered_by_creation_without_an_overdue_flag() {
    let f = fixture().await;
    let now = f.app.clock.now();
    let mut tx = testing::tenant_tx(&f.app.pool, f.org.id).await;
    // Deadlines in the reverse of the creation order: an overdue order would differ.
    let mut ids = Vec::new();
    for (minutes, due_days) in [(0, 9), (1, 5), (2, 1)] {
        let id = uuid::Uuid::new_v4();
        ids.push(id.to_string());
        testing::execute_plain(
            &mut tx,
            &format!(
                "INSERT INTO privacy_requests
                    (id, organization_id, business_unit_id, candidate_id, kind, status,
                     message, requested_by, due_at, created_at)
                 VALUES ('{id}', '{}', '{}', '{}', 'human_review', 'open', 'm',
                         'candidate', '{}'::timestamptz, '{}'::timestamptz)",
                f.org.id,
                f.org.unit,
                f.candidate,
                now.checked_add(jiff::SignedDuration::from_hours(24 * due_days))
                    .unwrap(),
                now.checked_add(jiff::SignedDuration::from_mins(minutes))
                    .unwrap(),
            ),
        )
        .await;
    }
    tx.commit().await.expect("commit");
    ids.reverse();

    for (tier, cookie) in f.tiers().await {
        let me = f.get("/v1/portal/me", &cookie).await.json();
        let requests = me["requests"].as_array().unwrap();
        let order: Vec<String> = requests
            .iter()
            .map(|request| request["id"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(order, ids, "{tier}");
        for request in requests {
            assert!(request["due_at"].is_null(), "{tier}: {request}");
            assert!(
                !request
                    .as_object()
                    .unwrap()
                    .keys()
                    .any(|key| key.contains("overdue")),
                "{tier}: {request}"
            );
        }
    }
}
