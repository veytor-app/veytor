//! ATS-002 S5 through the API: the AI audit log and its chain verification (spec §7.7).
//!
//! - AC 7: changing a stored byte of a chained row, removing a row in the middle, removing the
//!   last row, changing a payload, and removing a payload of a candidate who is not anonymized
//!   each make `POST /v1/ai-audit-logs/verify` report the matching `broken_reason`; an erased
//!   payload of an anonymized candidate counts in `erased_entries` and still verifies.
//! - AC 9: `GET /v1/ai-audit-logs` lists the organization's entries with filters and a cursor,
//!   and the portal's `ai_evaluations` lists the candidate's entries.
//! - AC 10 (decision B4): verification needs `privacy.manage`: a member is `403`, an
//!   `Authorization` header is never accepted as a principal that holds it; the 6th run in one
//!   organization within an hour gets `429 rate-limited` with `Retry-After` and writes no
//!   `ai_audit.chain_verified`; another organization's runs are not counted; the next window on
//!   the injectable clock allows a run again.
//! - AC 11 (decision B3): the document describes `input_digest` as comparison only.

mod common;

use ats_core::privacy::ai_audit::EvaluationCursor;

use std::sync::Arc;
use std::time::Duration;

use ats_core::ai::{Clock, FakeProvider};
use ats_core::auth::OrgRole;
use ats_core::country_packs::Purpose;
use ats_core::ids::CandidateId;
use ats_core::privacy::audit::Actor;
use ats_core::privacy::consents::ConsentAction;
use ats_core::privacy::guard::require_active_consent;
use ats_core::testing::ai_feature::{
    self, ScoreOutcome, ScoringFeature, append_consent, fake_gateway, tamper_with_ai_audit_log,
};
use axum::body::Body;
use axum::http::Request;
use common::AuthApp;
use common::team::{Org, org};
use serde_json::{Value, json};

struct Scorer {
    feature: ScoringFeature,
}

fn scorer(app: &AuthApp) -> Scorer {
    let fake = Arc::new(FakeProvider::new());
    fake.respond_for(
        ai_feature::LLM_PURPOSE,
        json!({ "score": 75, "citations": ["Name: Ana"] }),
    );
    Scorer {
        feature: ScoringFeature::new(
            app.pool.clone(),
            fake_gateway(fake, app.clock.clone()),
            app.clock.clone(),
        ),
    }
}

/// A candidate of `org` with an active `ai_scoring` consent.
async fn consenting_candidate(app: &AuthApp, org: &Org, email: &str) -> CandidateId {
    let now = app.clock.now();
    let candidate = ats_core::testing::insert_candidate(
        &app.pool, org.id, org.unit, org.owner, "Ana", email, now,
    )
    .await;
    append_consent(
        &app.pool,
        org.id,
        org.unit,
        candidate,
        Purpose::AiScoring,
        ConsentAction::Granted,
        1,
        None,
        now,
    )
    .await;
    candidate
}

/// Scores `candidate` `times` times; returns the entry IDs, oldest first.
async fn score(
    app: &AuthApp,
    s: &Scorer,
    org: &Org,
    candidate: CandidateId,
    times: usize,
) -> Vec<String> {
    let mut ids = Vec::new();
    for _ in 0..times {
        app.clock.advance(Duration::from_secs(1));
        match s
            .feature
            .score(org.id, org.unit, candidate, Actor::System)
            .await
            .unwrap()
        {
            ScoreOutcome::Stored(id) => ids.push(id.to_string()),
            other => panic!("{other:?}"),
        }
    }
    ids
}

async fn verify(app: &AuthApp, token: &str) -> common::TestResponse {
    common::call(&app.router, "POST", "/v1/ai-audit-logs/verify", token, None).await
}

async fn chain_verified_rows(app: &AuthApp, org: &Org) -> usize {
    ats_core::testing::snapshot(&app.pool, "audit_logs")
        .await
        .iter()
        .filter(|row| row.contains("ai_audit.chain_verified") && row.contains(&org.id.to_string()))
        .count()
}

/// The criteria of the listed entry `id`.
async fn listed_criteria(app: &AuthApp, token: &str, id: &str) -> Value {
    let listed = common::call(&app.router, "GET", "/v1/ai-audit-logs", token, None).await;
    assert_eq!(listed.status, 200, "{}", listed.text);
    let listed = listed.json();
    let items = listed["items"].as_array().expect("items");
    let entry = items.iter().find(|entry| entry["id"] == id).expect("entry");
    entry["weights"]["criteria"].clone()
}

#[tokio::test]
async fn a_criterion_is_never_shown_empty() {
    let app = AuthApp::new().await;
    let org = org(&app, "criteria").await;
    let candidate = consenting_candidate(&app, &org, "ana@criteria.test").await;
    let now = app.clock.now();
    let mut tx = ats_core::testing::tenant_tx(&app.pool, org.id).await;
    let consent = require_active_consent(&mut tx, org.unit, candidate, Purpose::AiScoring, now)
        .await
        .expect("consent")
        .consent_id();
    tx.commit().await.expect("commit");
    let v1 = ai_feature::append_version_1_row(&app.pool, org.id, org.unit, candidate, consent, now)
        .await
        .to_string();
    let criterion = uuid::Uuid::from_u128(1);
    let score = ai_feature::append_score_of_criterion(
        &app.pool,
        org.id,
        org.unit,
        candidate,
        (criterion, "Rust"),
        now,
    )
    .await;

    let token = &org.owner_token;
    assert_eq!(
        listed_criteria(&app, token, &score.to_string()).await,
        json!([{ "criterion_id": criterion, "name": "Rust", "weight": 100 }])
    );
    assert_eq!(
        listed_criteria(&app, token, &v1).await,
        json!([{ "criterion_id": null, "name": "rust", "weight": 3 }])
    );

    ai_feature::erase_payload(&app.pool, org.id, score).await;
    assert_eq!(
        listed_criteria(&app, token, &score.to_string()).await,
        json!([{ "criterion_id": criterion, "name": criterion.to_string(), "weight": 100 }])
    );
}

#[tokio::test]
async fn the_log_lists_entries_and_an_intact_chain_verifies() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let s = scorer(&app);
    let ana = consenting_candidate(&app, &acme, "ana@example.com").await;
    let bo = consenting_candidate(&app, &acme, "bo@example.com").await;
    let ana_entries = score(&app, &s, &acme, ana, 2).await;
    let bo_entries = score(&app, &s, &acme, bo, 1).await;

    let page = common::call(
        &app.router,
        "GET",
        "/v1/ai-audit-logs?limit=2",
        &acme.owner_token,
        None,
    )
    .await;
    assert_eq!(page.status, 200, "{}", page.text);
    let body = page.json();
    let items = body["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["id"], bo_entries[0].as_str(), "newest first");
    assert_eq!(items[0]["chain_seq"], 3);
    assert_eq!(items[0]["prev_hash"], items[1]["row_hash"]);
    assert_eq!(items[0]["feature"], ai_feature::FEATURE);
    assert_eq!(items[0]["model"], ai_feature::FAKE_MODEL);
    assert_eq!(
        items[0]["weights"],
        json!({ "criteria": [
            { "criterion_id": null, "name": "experience", "weight": 2 },
            { "criterion_id": null, "name": "location", "weight": 1 }
        ] })
    );
    assert_eq!(items[0]["payload_erased"], false);
    assert_eq!(items[0]["input_digest"].as_str().unwrap().len(), 64);
    let cursor = body["next_cursor"].as_str().unwrap();
    let rest = common::call(
        &app.router,
        "GET",
        &format!("/v1/ai-audit-logs?limit=2&cursor={cursor}"),
        &acme.owner_token,
        None,
    )
    .await;
    assert_eq!(rest.json()["items"][0]["id"], ana_entries[0].as_str());
    assert_eq!(rest.json()["next_cursor"], Value::Null);

    let only_ana = common::call(
        &app.router,
        "GET",
        &format!(
            "/v1/ai-audit-logs?candidate_id={ana}&business_unit_id={}",
            acme.unit
        ),
        &acme.owner_token,
        None,
    )
    .await;
    assert_eq!(only_ana.json()["items"].as_array().unwrap().len(), 2);
    let bad_cursor = common::call(
        &app.router,
        "GET",
        "/v1/ai-audit-logs?cursor=nope",
        &acme.owner_token,
        None,
    )
    .await;
    assert_eq!(bad_cursor.status, 400, "{}", bad_cursor.text);

    let verified = verify(&app, &acme.owner_token).await;
    assert_eq!(verified.status, 200, "{}", verified.text);
    assert_eq!(
        verified.json(),
        json!({
            "verified": true,
            "entries": 3,
            "erased_entries": 0,
            "head": { "chain_seq": 3, "row_hash": items[0]["row_hash"] },
        })
    );
    assert_eq!(chain_verified_rows(&app, &acme).await, 1);

    // The portal shows the candidate their own evaluations.
    let (_, token) = common::portal::insert_portal_session(
        &app.pool,
        acme.id,
        acme.unit,
        ana,
        "evidence@ats.veytor.test",
        app.clock.now(),
    )
    .await;
    let me = common::portal::portal_call(
        &app.router,
        "GET",
        "/v1/portal/me",
        token.cookie_value(),
        None,
    )
    .await;
    assert_eq!(me.status, 200, "{}", me.text);
    let evaluations = me.json()["ai_evaluations"].clone();
    assert_eq!(evaluations.as_array().unwrap().len(), 2);
    assert_eq!(evaluations[0]["id"], ana_entries[1].as_str());
    assert_eq!(evaluations[0]["purpose"], "ai_scoring");
    assert_eq!(evaluations[0]["feature"], ai_feature::FEATURE);
    assert_eq!(evaluations[0]["provider"], "fake");
    assert_eq!(evaluations[0]["model"], ai_feature::FAKE_MODEL);
}

#[tokio::test]
async fn the_overview_holds_the_latest_fifty_and_the_older_ones_are_paged() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let s = scorer(&app);
    let ana = consenting_candidate(&app, &acme, "ana@example.com").await;
    let mut newest_first = score(&app, &s, &acme, ana, 53).await;
    newest_first.reverse();
    let (_, token) = common::portal::insert_portal_session(
        &app.pool,
        acme.id,
        acme.unit,
        ana,
        "evidence@ats.veytor.test",
        app.clock.now(),
    )
    .await;
    let get = async |path: &str| {
        common::portal::portal_call(&app.router, "GET", path, token.cookie_value(), None).await
    };
    let ids = |items: &Value| -> Vec<String> {
        items
            .as_array()
            .unwrap()
            .iter()
            .map(|item| item["id"].as_str().unwrap().to_owned())
            .collect()
    };

    let me = get("/v1/portal/me").await;
    assert_eq!(me.status, 200, "{}", me.text);
    assert_eq!(ids(&me.json()["ai_evaluations"]), newest_first[..50]);
    let mut cursor = me.json()["ai_evaluations_next_cursor"]
        .as_str()
        .unwrap()
        .to_owned();
    let page = get(&format!(
        "/v1/portal/ai-evaluations?limit=2&cursor={cursor}"
    ))
    .await;
    assert_eq!(page.status, 200, "{}", page.text);
    assert_eq!(ids(&page.json()["items"]), newest_first[50..52]);
    cursor = page.json()["next_cursor"].as_str().unwrap().to_owned();
    let last = get(&format!(
        "/v1/portal/ai-evaluations?limit=2&cursor={cursor}"
    ))
    .await;
    assert_eq!(ids(&last.json()["items"]), newest_first[52..]);
    assert_eq!(last.json()["next_cursor"], Value::Null);

    // A crafted position: PostgreSQL's earliest time is the last one the query can hold.
    let at = |micros: i64| {
        let cursor = EvaluationCursor {
            occurred_at_micros: micros,
            id: uuid::Uuid::nil(),
        };
        format!("cursor={}", cursor.encode())
    };
    let earliest = -210_866_803_200_000_000;
    let page = get(&format!("/v1/portal/ai-evaluations?{}", at(earliest))).await;
    assert_eq!(page.status, 200, "{}", page.text);
    assert_eq!(page.json()["items"], serde_json::json!([]));

    for bad in ["limit=0", "limit=101", "cursor=nope", &at(earliest - 1)] {
        let refused = get(&format!("/v1/portal/ai-evaluations?{bad}")).await;
        assert_eq!(refused.status, 400, "{bad}: {}", refused.text);
    }
}

/// Builds an organization with five entries, applies `tamper`, and returns the verification.
async fn verify_after(
    app: &AuthApp,
    slug: &str,
    tamper: impl FnOnce(&[String]) -> String,
) -> (Value, Vec<String>) {
    let o = org(app, slug).await;
    let s = scorer(app);
    let candidate = consenting_candidate(app, &o, &format!("ana@{slug}.example.com")).await;
    let ids = score(app, &s, &o, candidate, 5).await;
    assert_eq!(verify(app, &o.owner_token).await.json()["verified"], true);
    tamper_with_ai_audit_log(&app.pool, &tamper(&ids)).await;
    let response = verify(app, &o.owner_token).await;
    assert_eq!(response.status, 200, "{}", response.text);
    (response.json(), ids)
}

#[tokio::test]
async fn every_kind_of_change_is_reported_with_its_reason() {
    let app = AuthApp::new().await;

    // One stored byte of a chained row: the model name.
    let (report, ids) = verify_after(&app, "byte", |ids| {
        format!(
            "UPDATE ai_scoring_audit_logs SET model = 'fake-modem' WHERE id = '{}'",
            ids[1]
        )
    })
    .await;
    assert_eq!(
        (report["verified"].clone(), report["broken_reason"].clone()),
        (json!(false), json!("row_hash_mismatch"))
    );
    assert_eq!(report["first_broken_entry_id"], ids[1].as_str());

    // One byte of a digest, which verification only hashes.
    let (report, ids) = verify_after(&app, "digest", |ids| {
        format!("UPDATE ai_scoring_audit_logs SET input_digest = set_byte(input_digest, 0, get_byte(input_digest, 0) # 1) WHERE id = '{}'", ids[3])
    })
    .await;
    assert_eq!(report["broken_reason"], "row_hash_mismatch");
    assert_eq!(report["first_broken_entry_id"], ids[3].as_str());

    // A row in the middle removed.
    let (report, ids) = verify_after(&app, "middle", |ids| {
        format!("DELETE FROM ai_audit_payloads WHERE entry_id = '{0}'; DELETE FROM ai_scoring_audit_logs WHERE id = '{0}'", ids[2])
    })
    .await;
    assert_eq!(report["broken_reason"], "sequence_gap");
    assert_eq!(
        report["first_broken_entry_id"],
        ids[3].as_str(),
        "reported at the first row after the gap"
    );
    assert_eq!(report["entries"], 4);

    // The last row removed: the head no longer matches, and no entry is named.
    let (report, ids) = verify_after(&app, "last", |ids| {
        format!("DELETE FROM ai_audit_payloads WHERE entry_id = '{0}'; DELETE FROM ai_scoring_audit_logs WHERE id = '{0}'", ids[4])
    })
    .await;
    assert_eq!(report["broken_reason"], "head_mismatch");
    assert!(report.get("first_broken_entry_id").is_none(), "{report}");
    assert_eq!(report["head"]["chain_seq"], 5);
    let _ = ids;

    // A payload changed.
    let (report, ids) = verify_after(&app, "payload", |ids| {
        format!("UPDATE ai_audit_payloads SET outcome = '{{\"score\":100,\"citations\":[]}}' WHERE entry_id = '{}'", ids[0])
    })
    .await;
    assert_eq!(report["broken_reason"], "payload_mismatch");
    assert_eq!(report["first_broken_entry_id"], ids[0].as_str());

    // A payload removed while its candidate is not anonymized.
    let (report, ids) = verify_after(&app, "missing", |ids| {
        format!(
            "DELETE FROM ai_audit_payloads WHERE entry_id = '{}'",
            ids[2]
        )
    })
    .await;
    assert_eq!(report["broken_reason"], "payload_missing");
    assert_eq!(report["first_broken_entry_id"], ids[2].as_str());

    // Payloads erased with an anonymized candidate: still verified, counted as erased.
    let o = org(&app, "erased").await;
    let s = scorer(&app);
    let candidate = consenting_candidate(&app, &o, "ana@erased.example.com").await;
    score(&app, &s, &o, candidate, 2).await;
    ats_core::testing::anonymize_candidate(&app.pool, candidate, app.clock.now()).await;
    tamper_with_ai_audit_log(
        &app.pool,
        &format!("DELETE FROM ai_audit_payloads WHERE candidate_id = '{candidate}'"),
    )
    .await;
    let report = verify(&app, &o.owner_token).await.json();
    assert_eq!(
        (
            report["verified"].clone(),
            report["entries"].clone(),
            report["erased_entries"].clone()
        ),
        (json!(true), json!(2), json!(2))
    );
    let listed = common::call(
        &app.router,
        "GET",
        "/v1/ai-audit-logs",
        &o.owner_token,
        None,
    )
    .await;
    assert!(
        listed.json()["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["payload_erased"] == true)
    );
}

#[tokio::test]
async fn verification_needs_privacy_manage_and_runs_five_times_per_organization_per_hour() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let globex = org(&app, "globex").await;
    let member = ats_core::testing::insert_user(
        &app.pool,
        acme.id,
        "member@acme.test",
        OrgRole::Member,
        None,
    )
    .await;
    let member_token = common::session_for(&app.pool, acme.id, member).await;
    let admin =
        ats_core::testing::insert_user(&app.pool, acme.id, "admin@acme.test", OrgRole::Admin, None)
            .await;
    let admin_token = common::session_for(&app.pool, acme.id, admin).await;

    // Without `privacy.manage` (and `privacy.read`): forbidden, and nothing is counted.
    for (method, uri) in [
        ("POST", "/v1/ai-audit-logs/verify"),
        ("GET", "/v1/ai-audit-logs"),
    ] {
        let refused = common::call(&app.router, method, uri, &member_token, None).await;
        assert_eq!(refused.status, 403, "{method} {uri}: {}", refused.text);
        assert_eq!(refused.json()["type"], "urn:talvoro:problem:forbidden");
    }
    // A Bearer credential never reaches verification.
    let bearer = common::send(
        &app.router,
        common::from_peer(
            Request::builder()
                .method("POST")
                .uri("/v1/ai-audit-logs/verify")
                .header("authorization", "Bearer tlv_admin_key")
                .body(Body::empty())
                .unwrap(),
            common::PEER,
        ),
    )
    .await;
    assert!(
        bearer.status == 401 || bearer.status == 403,
        "{}",
        bearer.text
    );

    // Five runs in the hour, by the owner and an admin together.
    for n in 0..5 {
        let token = if n % 2 == 0 {
            &acme.owner_token
        } else {
            &admin_token
        };
        assert_eq!(verify(&app, token).await.status, 200);
    }
    let limited = verify(&app, &admin_token).await;
    assert_eq!(limited.status, 429, "{}", limited.text);
    assert_eq!(limited.json()["type"], "urn:talvoro:problem:rate-limited");
    let retry_after: u64 = limited.headers["retry-after"]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    // The clock starts at 10:00:00 UTC: the window ends at 11:00:00.
    assert_eq!(retry_after, 3600);
    assert_eq!(
        chain_verified_rows(&app, &acme).await,
        5,
        "the refused run records nothing"
    );

    // Another organization's runs are its own.
    assert_eq!(verify(&app, &globex.owner_token).await.status, 200);

    // The next window on the injectable clock allows a run again.
    app.clock.advance(Duration::from_secs(3599));
    assert_eq!(verify(&app, &acme.owner_token).await.status, 429);
    app.clock.advance(Duration::from_secs(1));
    assert_eq!(verify(&app, &acme.owner_token).await.status, 200);
    assert_eq!(chain_verified_rows(&app, &acme).await, 6);
}

#[test]
fn the_document_calls_the_input_digest_comparison_only() {
    let doc: Value = serde_json::from_str(&ats_api::openapi::to_json()).unwrap();
    let description = doc["components"]["schemas"]["AiAuditLogEntry"]["properties"]["input_digest"]
        ["description"]
        .as_str()
        .unwrap();
    assert!(
        description.contains(
            "comparison only: the inputs are not stored, so this cannot be recomputed from Veytor's data"
        ),
        "{description}"
    );
    assert!(
        description.starts_with("Input digest (comparison only)"),
        "{description}"
    );
    // Verification is described as never checking it.
    let verify = doc["paths"]["/v1/ai-audit-logs/verify"]["post"]["description"]
        .as_str()
        .unwrap();
    assert!(verify.contains("never checks `input_digest`"), "{verify}");
}
