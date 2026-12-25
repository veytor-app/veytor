//! ATS-002 I3 criterion 7 (consent spec §7.3, revision 12): a phone session reads a request's
//! status, never its text or the effective profile's policy signals, at every tier (unenrolled,
//! enrolled, recovery); its filing responses are the phone projection; its list has no deadline
//! order and no overdue flag. An email-link session keeps the full view.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use ats_core::ai::Clock;
use ats_core::candidates::identity::ProofKind;
use ats_core::country_packs::Purpose;
use ats_core::identity::{CodeMessage, RecordingCodeChannel};
use ats_core::privacy::consents::ConsentAction;
use ats_core::testing;
use ats_core::testing::ai_feature::append_consent;
use axum::Router;
use axum::http::HeaderValue;
use common::portal::{create_candidate, insert_portal_session, portal_call, portal_request};
use common::team::{Org, assert_problem, org};
use common::{AuthApp, TestResponse, send};
use serde_json::{Value, json};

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

    /// Every phone-tier read of `cookie`, normalized so that two runs compare: the two `/me`
    /// locales, the request detail, and every `/v1/portal/*` GET of the document.
    async fn phone_reads(
        &self,
        tier: &str,
        cookie: &str,
        request: &str,
        consent: &str,
    ) -> Vec<String> {
        let mut out = Vec::new();
        for locale in ["", "?locale=pt-BR"] {
            let me = self.get(&format!("/v1/portal/me{locale}"), cookie).await;
            assert_eq!(me.status, 200, "{tier}: {}", me.text);
            assert!(
                me.json()["consents"]["talent_pool"]["expires_at"].is_null(),
                "{tier}: {}",
                me.text
            );
            out.push(format!("me{locale}: {}", me.text));
        }
        let detail = self
            .get(&format!("/v1/portal/requests/{request}"), cookie)
            .await;
        out.push(format!("detail: {}", detail.text));
        for (uri, body) in self.reads(cookie, request, consent).await {
            // An error body carries a per-request trace ID; nothing else may differ.
            let value: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
            let normalized = match &value {
                Value::Object(map) if map.contains_key("trace_id") => {
                    let mut map = map.clone();
                    map.remove("trace_id");
                    Value::Object(map).to_string()
                }
                _ => body,
            };
            out.push(format!("{uri}: {normalized}"));
        }
        out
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
    // An active consent with a stored expiry: a phone session reads its expiry as `null`, before
    // and after a residence change that the effective profile would move.
    let me = f.get("/v1/portal/me", &link).await.json();
    let notice = &me["notices"]["talent_pool"];
    let granted = portal_call(
        &f.router,
        "PUT",
        "/v1/portal/consents/talent_pool",
        &link,
        Some(json!({
            "action": "grant",
            "notice_version": notice["version"],
            "notice_sha256": notice["sha256"],
        })),
    )
    .await;
    assert_eq!(granted.status, 200, "{}", granted.text);
    assert!(granted.json()["expires_at"].is_string(), "a stored expiry");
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
    let consent: String = testing::system_scalar(
        &f.app.pool,
        &format!(
            "SELECT id::text FROM privacy_consents WHERE candidate_id = '{}' ORDER BY occurred_at DESC LIMIT 1",
            f.candidate
        ),
    )
    .await
    .unwrap();

    let tiers = f.tiers().await;
    let mut before = Vec::new();
    for (tier, cookie) in &tiers {
        before.extend(f.phone_reads(tier, cookie, &id, &consent).await);
    }

    // The residence moves to a pack with other deadlines, retention, and hold.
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
        after.extend(f.phone_reads(tier, cookie, &id, &consent).await);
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
    // A portal request is listed only under the key that filed it.
    let digest = hex::encode(
        testing::digest_keys()
            .proof_key_digest(f.org.id, ProofKind::Phone, PHONE)
            .to_array(),
    );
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
                     message, requested_by, due_at, created_at, proof_kind, proof_key_digest)
                 VALUES ('{id}', '{}', '{}', '{}', 'human_review', 'open', 'm',
                         'candidate', '{}'::timestamptz, '{}'::timestamptz, 'phone',
                         decode('{digest}', 'hex'))",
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

#[tokio::test]
async fn a_staff_locale_change_changes_no_phone_notice_or_grant_answer() {
    let f = fixture().await;
    f.enroll().await;
    let cookie = f.sign_in().await;
    let en = f.get("/v1/portal/me", &cookie).await.json();
    let pt = f.get("/v1/portal/me?locale=pt-BR", &cookie).await.json();
    assert_ne!(
        en["notices"]["privacy"]["text"],
        pt["notices"]["privacy"]["text"]
    );
    assert_ne!(
        en["notices"]["ai_scoring"]["sha256"], pt["notices"]["ai_scoring"]["sha256"],
        "{en} / {pt}"
    );

    // A grant in the chosen locale succeeds, and its receipt names that locale.
    let notice = &pt["notices"]["ai_scoring"];
    let granted = portal_call(
        &f.router,
        "PUT",
        "/v1/portal/consents/ai_scoring",
        &cookie,
        Some(json!({
            "action": "grant",
            "notice_version": notice["version"],
            "notice_sha256": notice["sha256"],
        })),
    )
    .await;
    assert_eq!(granted.status, 200, "{}", granted.text);
    assert_eq!(granted.json()["receipt"]["notice"]["locale"], "pt-BR");

    // A grant naming the other locale's hash is stale whatever the candidate's locale.
    let stale = |me: &Value| {
        json!({
            "action": "grant",
            "notice_version": me["notices"]["ai_scoring"]["version"],
            "notice_sha256": "0".repeat(64),
        })
    };
    let refused = portal_call(
        &f.router,
        "PUT",
        "/v1/portal/consents/ai_scoring",
        &cookie,
        Some(stale(&en)),
    )
    .await;
    assert_problem(&refused, 409, "notice-changed");

    // A staff-only locale change leaves every phone notice text and hash as they were.
    let changed = common::call(
        &f.router,
        "PATCH",
        &format!(
            "/v1/business-units/{}/candidates/{}",
            f.org.unit, f.candidate
        ),
        &f.org.owner_token,
        Some(json!({ "locale": "pt-BR" })),
    )
    .await;
    assert_eq!(changed.status, 200, "{}", changed.text);
    for locale in ["", "?locale=pt-BR"] {
        let after = f
            .get(&format!("/v1/portal/me{locale}"), &cookie)
            .await
            .json();
        let before = if locale.is_empty() { &en } else { &pt };
        assert_eq!(after["notices"], before["notices"], "{locale}");
    }
    let refused_after = portal_call(
        &f.router,
        "PUT",
        "/v1/portal/consents/ai_scoring",
        &cookie,
        Some(stale(&en)),
    )
    .await;
    assert_problem(&refused_after, 409, "notice-changed");

    // An email-link session renders the notices in the candidate's (now pt-BR) locale.
    let link = f.link().await;
    let link_me = f.get("/v1/portal/me", &link).await.json();
    assert_eq!(link_me["candidate"]["locale"], "pt-BR");
    assert_eq!(
        link_me["notices"]["privacy"]["sha256"],
        pt["notices"]["privacy"]["sha256"]
    );
}

async fn set_residence(f: &Fixture, country: Option<&str>) {
    let response = common::call(
        &f.router,
        "PATCH",
        &format!(
            "/v1/business-units/{}/candidates/{}",
            f.org.unit, f.candidate
        ),
        &f.org.owner_token,
        Some(json!({"country_code": country})),
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.text);
}

async fn scheduled_reads(
    f: &Fixture,
    tier: &str,
    cookie: &str,
    id: &str,
    days: &Value,
    dates: [jiff::Timestamp; 2],
) -> Vec<String> {
    let mut bodies = Vec::new();
    let me = f.get("/v1/portal/me", cookie).await;
    let detail = f.get(&format!("/v1/portal/requests/{id}"), cookie).await;
    for response in [&me, &detail] {
        assert_eq!(response.status, 200, "{tier}: {}", response.text);
        for field in [
            "execute_after",
            "\"audit",
            "deferred",
            "erasure.scheduled",
            "previous_execute_after",
        ] {
            assert!(!response.text.contains(field), "{tier}: {field}");
        }
        for date in dates {
            for representation in [
                date.to_string(),
                date.to_string()[..10].to_owned(),
                date.as_second().to_string(),
                date.as_millisecond().to_string(),
            ] {
                assert!(
                    !response.text.contains(&representation),
                    "{tier}: {representation}"
                );
            }
        }
        bodies.push(response.text.clone());
    }
    let overview = me.json();
    assert_eq!(
        overview["signed_in_with"],
        if tier == "recovery" {
            "recovery_code"
        } else {
            "phone_code"
        }
    );
    assert_eq!(overview["candidate"].is_null(), tier == "unenrolled");
    if tier == "unenrolled" {
        assert_eq!(overview["grant_blocked_reason"], "not_enrolled");
    } else {
        assert_eq!(overview["can_grant_consent"], true);
    }
    assert_eq!(
        overview["profile"],
        json!({
            "response_days": days, "retention_until": null, "legal_hold_until": null
        }),
        "{tier}"
    );
    assert_eq!(overview.get("ai_evaluations"), Some(&Value::Null));
    let entry = detail.json();
    assert!(entry["created_at"].is_string());
    let expected = json!({
        "id": id, "kind": "erasure", "status": "scheduled", "received_via": "portal",
        "created_at": entry["created_at"], "due_at": null, "completed_at": null
    });
    assert_eq!(entry, expected, "{tier}");
    assert_eq!(overview["requests"], json!([expected]), "{tier}");
    bodies
}

#[tokio::test]
async fn scheduled_erasure_deferral_changes_only_the_link_view() {
    for tier in ["unenrolled", "enrolled", "recovery"] {
        check_deferral(tier).await;
    }
}

async fn check_deferral(tier: &str) {
    let mut f = fixture().await;
    let initial = f.link().await;
    let unit = f.get("/v1/portal/me", &initial).await.json();
    let days = &unit["profile"]["response_days"];
    set_residence(&f, Some("US")).await;
    let receipt = portal_call(
        &f.router,
        "POST",
        "/v1/portal/erasure",
        &initial,
        Some(json!({"confirm": true})),
    )
    .await;
    assert_eq!(receipt.status, 200, "{}", receipt.text);
    let first = receipt.json();
    let id = first["request_id"].as_str().unwrap();
    let path = format!("/v1/portal/requests/{id}");
    let due = f.app.clock.now() + jiff::SignedDuration::from_hours(365 * 24);
    assert_eq!(first["execute_after"], due.to_string());

    // Start fresh sessions two days later, before staff activity extends the hold.
    f.app
        .clock
        .advance(std::time::Duration::from_secs(2 * 86400));
    let later = due + jiff::SignedDuration::from_hours(48);
    f.org.owner_token =
        testing::insert_session(&f.app.pool, f.org.id, f.org.owner, f.app.clock.now())
            .await
            .cookie_value()
            .to_owned();
    let link = f.link().await;
    // Enrollment is live, so each tier needs its own candidate for the entire sweep.
    let cookie = match tier {
        "unenrolled" => f.sign_in().await,
        "enrolled" => {
            f.enroll().await;
            f.sign_in().await
        }
        "recovery" => f.recovery().await,
        _ => unreachable!(),
    };
    let snapshot = || scheduled_reads(&f, tier, &cookie, id, days, [due, later]);
    let before = snapshot().await;
    let original = f.get(&path, &link).await.json();
    assert!(original["due_at"].is_string());
    assert_eq!(original["execute_after"], due.to_string());

    set_residence(&f, None).await;
    let local = f.get("/v1/portal/me", &link).await.json();
    assert_eq!(local["profile"]["legal_hold_until"], Value::Null);
    assert_eq!(snapshot().await, before);
    set_residence(&f, Some("US")).await;
    let changed = f.get("/v1/portal/me", &link).await.json();
    assert_ne!(
        changed["profile"]["retention_until"],
        local["profile"]["retention_until"]
    );
    assert_eq!(changed["profile"]["legal_hold_until"], later.to_string());
    assert_eq!(
        f.get(&path, &link).await.json()["execute_after"],
        due.to_string()
    );
    assert_eq!(snapshot().await, before);

    // Give the worker the original cutoff without expiring the sessions under comparison.
    let erasure =
        ats_core::privacy::erasure::Erasure::new(f.app.pool.clone(), testing::digest_keys());
    let report = ats_core::privacy::sweep::sweep_organization(&erasure, f.org.id, due)
        .await
        .unwrap();
    assert_eq!(report.scheduled_erasures, 0);
    let committed = f.get(&path, &link).await.json();
    assert_eq!(committed["id"], id);
    assert_eq!(committed["status"], "scheduled");
    assert_eq!(committed["due_at"], original["due_at"]);
    assert_eq!(committed["execute_after"], later.to_string());
    let retry = portal_call(
        &f.router,
        "POST",
        "/v1/portal/erasure",
        &link,
        Some(json!({"confirm": true})),
    )
    .await;
    assert_eq!(retry.status, 200, "{}", retry.text);
    assert_eq!(retry.json()["request_id"], id);
    assert_eq!(retry.json()["status"], "scheduled");
    assert_eq!(retry.json()["execute_after"], later.to_string());
    assert_eq!(snapshot().await, before);
}
