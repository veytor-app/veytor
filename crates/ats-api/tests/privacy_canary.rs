//! ATS-002 S3 AC 8 and S5 AC 12 (decision B2): no personal data in the append-only tables.
//!
//! The test runs portal sign-in, a consent grant and withdrawal, and candidate create and update
//! with a unique canary in the candidate's name, email, and phone, in `User-Agent`, and as the
//! client IP (`X-Forwarded-For` from a peer in `TRUSTED_PROXY_CIDRS`). It then reads every row of
//! `privacy_consents` and `audit_logs` in system scope, every column as text, and finds neither
//! canary, nor the client IP, nor the proxy's address. (The schema test that pins the tables'
//! columns to the reviewed list of spec §5.3, §5.4, and §5.5 is in
//! `ats-core/tests/privacy_tables.rs`.)
//!
//! Since S5, while the consent is active the test AI feature scores the candidate through the fake
//! provider, whose outcome quotes the canary: the canary reaches the provider (it is in the
//! candidate's data) and is stored only in `ai_audit_payloads`, never in `ai_scoring_audit_logs`.

mod common;

use std::sync::Arc;

use ats_core::email::RecordingEmailSender;
use axum::body::Body;
use axum::http::Request;
use common::AuthApp;
use common::portal::{open_path, portal_request};
use common::team::{org, recorded_token};
use serde_json::{Value, json};

/// The trusted proxy the requests arrive from.
const PROXY: &str = "10.20.30.40";

/// Sends `request` through the trusted proxy for `client_ip`, with `user_agent`.
async fn through_proxy(
    app: &AuthApp,
    mut request: Request<Body>,
    client_ip: &str,
    user_agent: &str,
) -> common::TestResponse {
    let headers = request.headers_mut();
    headers.insert("user-agent", user_agent.parse().unwrap());
    headers.insert("x-forwarded-for", client_ip.parse().unwrap());
    let response = common::send(&app.router, common::from_peer(request, PROXY)).await;
    app.background.idle().await;
    response
}

#[tokio::test]
async fn no_canary_and_no_client_ip_reaches_the_ledger_or_the_trail() {
    let sender = Arc::new(RecordingEmailSender::new());
    let app =
        AuthApp::with_proxies_and_email(vec!["10.0.0.0/8".parse().unwrap()], sender.clone()).await;
    let acme = org(&app, "acme").await;

    let random = || uuid::Uuid::new_v4().as_u128();
    let canary = format!("cnry{:032x}", random());
    let phone_digits = format!("9{:08}", random() % 100_000_000);
    let new_phone_digits = format!("9{:08}", random() % 100_000_000);
    let bytes = random().to_be_bytes();
    let client_ip = format!("198.18.{}.{}", 1 + bytes[0] % 254, 1 + bytes[1] % 254);
    let user_agent = format!("Mozilla/5.0 ({canary}) Canary/1.0");
    let email = format!("{canary}@example.com");

    // Candidate create and update, by staff.
    let created = through_proxy(
        &app,
        common::session_request(
            "POST",
            &format!("/v1/business-units/{}/candidates", acme.unit),
            Some(&acme.owner_token),
            Some(&json!({
                "full_name": format!("Ana {canary}"),
                "email": email,
                "phone": format!("+5511{phone_digits}"),
            })),
        ),
        &client_ip,
        &user_agent,
    )
    .await;
    assert_eq!(created.status, 201, "{}", created.text);
    let id = created.json()["id"].as_str().unwrap().to_owned();
    let updated = through_proxy(
        &app,
        common::session_request(
            "PATCH",
            &format!("/v1/business-units/{}/candidates/{id}", acme.unit),
            Some(&acme.owner_token),
            Some(&json!({
                "full_name": format!("Ana {canary} Lima"),
                "phone": format!("+5511{new_phone_digits}"),
            })),
        ),
        &client_ip,
        &user_agent,
    )
    .await;
    assert_eq!(updated.status, 200, "{}", updated.text);

    // Portal sign-in, by the candidate.
    let body = json!({ "organization_slug": acme.slug, "email": email });
    let link = through_proxy(
        &app,
        portal_request("POST", "/v1/portal/links", None, Some(&body), PROXY),
        &client_ip,
        &user_agent,
    )
    .await;
    assert_eq!(link.status, 202, "{}", link.text);
    let token = recorded_token(&sender, &open_path(&acme.slug));
    let opened = through_proxy(
        &app,
        portal_request(
            "POST",
            "/v1/portal/sessions",
            None,
            Some(&json!({ "token": token })),
            PROXY,
        ),
        &client_ip,
        &user_agent,
    )
    .await;
    assert_eq!(opened.status, 200, "{}", opened.text);
    let cookie = opened.portal_cookie();
    let notice: Value = opened.json()["notices"]["ai_scoring"].clone();

    // A consent grant, a scoring under it, and a withdrawal.
    let fake = Arc::new(ats_core::ai::FakeProvider::new());
    fake.respond_for(
        ats_core::testing::ai_feature::LLM_PURPOSE,
        json!({ "score": 90, "citations": [format!("Ana {canary}")] }),
    );
    let scoring = ats_core::testing::ai_feature::ScoringFeature::new(
        app.pool.clone(),
        ats_core::testing::ai_feature::fake_gateway(fake.clone(), app.clock.clone()),
        app.clock.clone(),
    );
    for action in ["grant", "withdraw"] {
        if action == "withdraw" {
            let outcome = scoring
                .score(
                    acme.id,
                    acme.unit,
                    ats_core::ids::CandidateId::from_uuid(id.parse().unwrap()),
                    ats_core::privacy::audit::Actor::System,
                )
                .await
                .expect("score");
            assert!(
                matches!(
                    outcome,
                    ats_core::testing::ai_feature::ScoreOutcome::Stored(_)
                ),
                "{outcome:?}"
            );
            assert!(
                fake.requests().iter().any(|r| r.content.contains(&canary)),
                "the candidate's data reached the provider"
            );
        }
        let decided = through_proxy(
            &app,
            portal_request(
                "PUT",
                "/v1/portal/consents/ai_scoring",
                Some(&cookie),
                Some(&json!({
                    "action": action,
                    "notice_version": notice["version"],
                    "notice_sha256": notice["sha256"],
                })),
                PROXY,
            ),
            &client_ip,
            &user_agent,
        )
        .await;
        assert_eq!(decided.status, 200, "{}", decided.text);
    }

    let ledger = ats_core::testing::snapshot(&app.pool, "privacy_consents").await;
    let trail = ats_core::testing::snapshot(&app.pool, "audit_logs").await;
    let ai_log = ats_core::testing::snapshot(&app.pool, "ai_scoring_audit_logs").await;
    assert_eq!(ledger.len(), 2, "{ledger:?}");
    // created and its two `candidate.contact_key_changed` (email and phone added), updated and
    // its `candidate.contact_key_changed` (phone changed), two `portal.link_sent`, signed in,
    // granted, withdrawn, the privacy notice sent, and the key change notice sent.
    assert_eq!(trail.len(), 12, "{trail:?}");
    assert_eq!(ai_log.len(), 1, "{ai_log:?}");
    for row in ledger.iter().chain(&trail).chain(&ai_log) {
        for needle in [
            canary.as_str(),
            phone_digits.as_str(),
            new_phone_digits.as_str(),
            client_ip.as_str(),
            PROXY,
            "Mozilla",
        ] {
            assert!(!row.contains(needle), "{needle} in {row}");
        }
    }
    // The rows name the candidate by ID, so the search above read the right rows.
    assert!(
        ledger
            .iter()
            .chain(&trail)
            .chain(&ai_log)
            .all(|row| row.contains(&id))
    );
    // The evaluation, which quotes the candidate, is only in the erasable payload.
    let payloads = ats_core::testing::snapshot(&app.pool, "ai_audit_payloads").await;
    assert_eq!(payloads.len(), 1);
    assert!(payloads[0].contains(&canary), "{payloads:?}");
    let holding_canary: Vec<String> = ats_core::testing::tenant_tables(&app.pool)
        .await
        .into_iter()
        .filter(|table| {
            table != "candidates" && table != "portal_links" && table != "portal_sessions"
        })
        .collect();
    let mut found = Vec::new();
    for table in holding_canary {
        if ats_core::testing::snapshot(&app.pool, &table)
            .await
            .iter()
            .any(|row| row.contains(&canary))
        {
            found.push(table);
        }
    }
    assert_eq!(
        found,
        ["ai_audit_payloads"],
        "the canary outside the candidate record"
    );
}
