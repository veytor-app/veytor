//! ATS-002 S10 in the Enterprise build (spec §7.9, ADR 0004 §8): the `dpo` and `eu_ai_act`
//! packs against a seeded organization, each matching its committed expected document, with the
//! permissions, the verification limit, and the isolation the route promises.
//!
//! - AC 2, 3: the documents. IDs and hashes are random, so the test replaces each by a numbered
//!   placeholder in order of appearance before it compares (`tests/fixtures`);
//!   `UPDATE_COMPLIANCE_FIXTURES=1` rewrites them and never runs under CI.
//! - AC 4: `fcra` and any unknown pack are `422`.
//! - AC 5: `dpo` needs `privacy.read`, `eu_ai_act` needs `privacy.manage` (never an API key) and
//!   counts toward the verification limit with `POST /v1/ai-audit-logs/verify`.
//! - AC 6: no pack holds candidate PII, a request's message, or a response.
//! - Isolation: a unit of another organization is `404`; another organization's IDs never appear.
#![cfg(feature = "enterprise")]

mod common;

use std::collections::BTreeMap;
use std::path::PathBuf;

use ats_core::auth::OrgRole;
use ats_core::testing::compliance::{ComplianceSeed, PII, at, seed, seed_in};
use ats_core::testing::{self, ai_feature};
use axum::body::Body;
use axum::http::Request;
use common::{EnterpriseApp, Response, assert_problem};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

const EXPORTS: &str = "/v1/compliance-exports";

/// The test world: the Enterprise app with the seeded organization at 2026-12-31 and signed-in
/// users of it.
struct World {
    app: EnterpriseApp,
    seeded: ComplianceSeed,
    owner: String,
    admin: String,
    member: String,
}

async fn world() -> World {
    let app = EnterpriseApp::new().await;
    app.clock.set(at(31, 0));
    let seeded = seed_in(&app.pool, app.organization, app.unit, app.owner, "acme").await;
    let session = |user| {
        let pool = app.pool.clone();
        let organization = app.organization;
        async move {
            testing::insert_session(&pool, organization, user, at(31, 0))
                .await
                .cookie_value()
                .to_owned()
        }
    };
    let owner = session(app.owner).await;
    let admin_id = testing::insert_user(
        &app.pool,
        app.organization,
        "admin@acme.test",
        OrgRole::Admin,
        None,
    )
    .await;
    let member_id = testing::insert_user(
        &app.pool,
        app.organization,
        "member@acme.test",
        OrgRole::Member,
        None,
    )
    .await;
    World {
        admin: session(admin_id).await,
        member: session(member_id).await,
        owner,
        seeded,
        app,
    }
}

fn body(pack: &str) -> Value {
    json!({
        "pack": pack,
        "from": "2026-12-01T00:00:00Z",
        "to": "2027-01-01T00:00:00Z",
    })
}

async fn export(world: &World, session: &str, body: Value) -> Response {
    world.app.send("POST", EXPORTS, Some(session), body).await
}

/// A request with a Bearer key and no cookie.
async fn as_key(world: &World, key: &str, method: &str, uri: &str, body: Value) -> Response {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {key}"))
        .header("origin", common::ORIGIN)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = world.app.router.clone().oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    Response {
        status,
        text: String::from_utf8_lossy(&bytes).into_owned(),
        json: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    }
}

async fn verify(world: &World, session: &str) -> Response {
    world
        .app
        .send(
            "POST",
            "/v1/ai-audit-logs/verify",
            Some(session),
            Value::Null,
        )
        .await
}

fn looks_like_uuid(text: &str) -> bool {
    text.len() == 36
        && text.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

/// Replaces every UUID and every SHA-256 hex digest by a placeholder numbered in order of
/// appearance, so two runs of the same seed give the same document.
fn normalize(value: &Value) -> Value {
    fn walk(value: &Value, seen: &mut BTreeMap<String, String>) -> Value {
        match value {
            Value::String(text) => {
                let kind = if looks_like_uuid(text) {
                    Some("uuid")
                } else if text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit()) {
                    Some(if text.bytes().all(|b| b == b'0') {
                        "genesis"
                    } else {
                        "hash"
                    })
                } else {
                    None
                };
                match kind {
                    Some("genesis") => Value::String("<genesis-hash>".to_owned()),
                    Some(kind) => {
                        let next = seen.len() + 1;
                        let key = text.clone();
                        Value::String(
                            seen.entry(key)
                                .or_insert_with(|| format!("<{kind}-{next}>"))
                                .clone(),
                        )
                    }
                    None => value.clone(),
                }
            }
            Value::Array(items) => Value::Array(items.iter().map(|v| walk(v, seen)).collect()),
            Value::Object(map) => Value::Object(
                map.iter()
                    .map(|(key, v)| (key.clone(), walk(v, seen)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }
    walk(value, &mut BTreeMap::new())
}

fn fixture_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

/// Compares `document` with the committed fixture `name`, or writes it when asked to.
fn assert_matches_fixture(name: &str, document: &Value) {
    let actual = serde_json::to_string_pretty(&normalize(document)).unwrap() + "\n";
    let path = fixture_path(name);
    if std::env::var("UPDATE_COMPLIANCE_FIXTURES").ok().as_deref() == Some("1") {
        assert!(
            std::env::var_os("CI").is_none(),
            "CI compares the committed documents and never rewrites them"
        );
        std::fs::write(&path, &actual).unwrap();
        return;
    }
    let expected = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    assert_eq!(
        actual, expected,
        "{name} differs from its committed document; UPDATE_COMPLIANCE_FIXTURES=1 rewrites it"
    );
}

fn assert_no_pii(text: &str) {
    for pii in PII
        .iter()
        .chain(["a private message", "a private response", "private quote"].iter())
    {
        assert!(!text.contains(pii), "{pii} is in the document");
    }
}

#[tokio::test]
async fn the_dpo_pack_matches_its_committed_document() {
    let w = world().await;
    let response = export(&w, &w.owner, body("dpo")).await;
    assert_eq!(response.status, 200, "{}", response.text);
    assert_eq!(response.json["pack"], "dpo");
    assert_no_pii(&response.text);
    assert_matches_fixture("compliance-dpo.json", &response.json);
}

#[tokio::test]
async fn the_eu_ai_act_pack_matches_its_committed_document() {
    let w = world().await;
    let response = export(&w, &w.owner, body("eu_ai_act")).await;
    assert_eq!(response.status, 200, "{}", response.text);
    assert_eq!(response.json["pack"], "eu_ai_act");
    assert_no_pii(&response.text);

    // The chain head in the document is the last entry's, and the digest is labelled.
    let entries = response.json["ai_audit_log"]["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 4);
    let head = &response.json["chain_verification"]["head"];
    assert_eq!(head["chain_seq"], 4);
    assert_eq!(head["row_hash"], entries[3]["row_hash"]);
    assert!(
        entries
            .iter()
            .all(|entry| entry.get("input_digest").is_none()
                && entry["input_digest_comparison_only"].is_string())
    );
    let notes = response.json["notes"].to_string();
    assert!(notes.contains("comparison only"), "{notes}");
    assert_matches_fixture("compliance-eu-ai-act.json", &response.json);
}

#[tokio::test]
async fn a_unit_filter_narrows_the_document_and_a_foreign_unit_is_not_found() {
    let w = world().await;
    let mut filtered = body("eu_ai_act");
    filtered["business_unit_id"] = json!(w.seeded.unit_b);
    let response = export(&w, &w.owner, filtered).await;
    assert_eq!(response.status, 200, "{}", response.text);
    assert_eq!(response.json["ai_audit_log"]["entries_total"], 1);
    assert_eq!(
        response.json["period"]["business_unit_id"],
        w.seeded.unit_b.to_string()
    );
    // The chain is the organization's, whatever the unit.
    assert_eq!(response.json["chain_verification"]["entries"], 4);

    let globex = seed(&w.app.pool, "globex").await;
    for pack in ["dpo", "eu_ai_act"] {
        let mut foreign = body(pack);
        foreign["business_unit_id"] = json!(globex.unit_a);
        let response = export(&w, &w.owner, foreign).await;
        assert_problem(&response, 404, "not-found");
    }
    // A refused request counted nothing against the limit: the export above and four more runs
    // make the five of the hour.
    for _ in 0..4 {
        assert_eq!(verify(&w, &w.owner).await.status, 200);
    }
}

#[tokio::test]
async fn another_organizations_ids_never_appear() {
    let w = world().await;
    let globex = seed(&w.app.pool, "globex").await;
    let mut foreign: Vec<String> = globex
        .candidates()
        .iter()
        .map(|id| id.to_string())
        .chain([globex.unit_a.to_string(), globex.unit_b.to_string()])
        .chain(globex.entries.iter().map(|id| id.to_string()))
        .collect();
    foreign.push(globex.organization.to_string());
    for pack in ["dpo", "eu_ai_act"] {
        let response = export(&w, &w.owner, body(pack)).await;
        assert_eq!(response.status, 200, "{}", response.text);
        for id in &foreign {
            assert!(
                !response.text.contains(id.as_str()),
                "{pack}: {id} in {}",
                response.text
            );
        }
        // Its own candidates appear, by ID: all of them in the register, those with an AI
        // evaluation in the log.
        let own = if pack == "dpo" {
            vec![w.seeded.ana, w.seeded.bo, w.seeded.cy, w.seeded.dee]
        } else {
            vec![w.seeded.ana, w.seeded.bo, w.seeded.dee]
        };
        for id in own {
            assert!(response.text.contains(&id.to_string()), "{pack}: {id}");
        }
    }
}

#[tokio::test]
async fn an_unknown_pack_and_a_bad_period_are_422() {
    let w = world().await;
    for pack in ["fcra", "FCRA", "", "dpo,eu_ai_act"] {
        let response = export(&w, &w.owner, body(pack)).await;
        assert_problem(&response, 422, "validation-failed");
        assert_eq!(response.json["errors"][0]["pointer"], "/pack", "{pack}");
    }
    let response = export(
        &w,
        &w.owner,
        json!({ "pack": "dpo", "from": "2027-01-01T00:00:00Z", "to": "2026-12-01T00:00:00Z" }),
    )
    .await;
    assert_problem(&response, 422, "validation-failed");
    // Nothing was verified or counted by any of them.
    let rows = testing::snapshot(&w.app.pool, "audit_logs").await;
    assert!(
        rows.iter()
            .all(|row| !row.contains("ai_audit.chain_verified"))
    );
}

#[tokio::test]
async fn dpo_needs_privacy_read_and_eu_ai_act_needs_privacy_manage() {
    let w = world().await;
    // A member holds neither.
    for pack in ["dpo", "eu_ai_act"] {
        let response = export(&w, &w.member, body(pack)).await;
        assert_problem(&response, 403, "forbidden");
    }
    // An admin holds both.
    for pack in ["dpo", "eu_ai_act"] {
        let response = export(&w, &w.admin, body(pack)).await;
        assert_eq!(response.status, 200, "{pack}: {}", response.text);
    }
    // An organization-wide key holds `privacy.read` but never `privacy.manage`.
    let created = w
        .app
        .send(
            "POST",
            "/v1/api-keys",
            Some(&w.owner),
            json!({ "name": "Compliance", "grant": { "role": "admin" } }),
        )
        .await;
    assert_eq!(created.status, 201, "{}", created.text);
    let key = created.json["key"].as_str().unwrap().to_owned();
    let dpo = as_key(&w, &key, "POST", EXPORTS, body("dpo")).await;
    assert_eq!(dpo.status, 200, "{}", dpo.text);
    let ai = as_key(&w, &key, "POST", EXPORTS, body("eu_ai_act")).await;
    assert_problem(&ai, 403, "forbidden");
    // A key of one unit holds neither.
    let created = w
        .app
        .send(
            "POST",
            "/v1/api-keys",
            Some(&w.owner),
            json!({
                "name": "Recruiter",
                "grant": { "role": "recruiter", "business_unit_id": w.app.unit },
            }),
        )
        .await;
    assert_eq!(created.status, 201, "{}", created.text);
    let unit_key = created.json["key"].as_str().unwrap().to_owned();
    for pack in ["dpo", "eu_ai_act"] {
        let response = as_key(&w, &unit_key, "POST", EXPORTS, body(pack)).await;
        assert_problem(&response, 403, "forbidden");
    }
    // `fcra` is no pack for anyone who may ask.
    let response = export(&w, &w.admin, body("fcra")).await;
    assert_problem(&response, 422, "validation-failed");
}

#[tokio::test]
async fn an_eu_ai_act_export_counts_toward_the_verification_limit() {
    let w = world().await;
    // Five runs in the hour, by either route and by different users.
    assert_eq!(export(&w, &w.owner, body("eu_ai_act")).await.status, 200);
    assert_eq!(verify(&w, &w.admin).await.status, 200);
    assert_eq!(export(&w, &w.admin, body("eu_ai_act")).await.status, 200);
    assert_eq!(verify(&w, &w.owner).await.status, 200);
    assert_eq!(export(&w, &w.owner, body("eu_ai_act")).await.status, 200);
    // A `dpo` export verifies nothing and counts nothing.
    assert_eq!(export(&w, &w.owner, body("dpo")).await.status, 200);

    // The 6th run is refused by either route, with `Retry-After`, and records nothing.
    let refused = export(&w, &w.owner, body("eu_ai_act")).await;
    assert_problem(&refused, 429, "rate-limited");
    let refused = verify(&w, &w.owner).await;
    assert_problem(&refused, 429, "rate-limited");
    let rows = testing::snapshot(&w.app.pool, "audit_logs").await;
    assert_eq!(
        rows.iter()
            .filter(|row| row.contains("ai_audit.chain_verified"))
            .count(),
        5
    );
    // `dpo` is not limited.
    assert_eq!(export(&w, &w.owner, body("dpo")).await.status, 200);

    // The next window allows a run again.
    w.app.clock.advance(std::time::Duration::from_secs(3600));
    assert_eq!(export(&w, &w.owner, body("eu_ai_act")).await.status, 200);
}

#[tokio::test]
async fn a_broken_chain_is_reported_in_the_document() {
    let w = world().await;
    // Change a stored byte of the second entry.
    ai_feature::tamper_with_ai_audit_log(
        &w.app.pool,
        &format!(
            "UPDATE ai_scoring_audit_logs SET model = 'changed' \
             WHERE organization_id = '{}' AND chain_seq = 2",
            w.app.organization
        ),
    )
    .await;
    let response = export(&w, &w.owner, body("eu_ai_act")).await;
    assert_eq!(response.status, 200, "{}", response.text);
    let chain = &response.json["chain_verification"];
    assert_eq!(chain["verified"], false);
    assert_eq!(chain["broken_reason"], "row_hash_mismatch");
    assert!(chain["first_broken_entry_id"].is_string());
    assert_eq!(response.json["ai_audit_log"]["entries_total"], 4);
}

#[tokio::test]
async fn the_document_is_the_same_openapi_contract_in_both_builds() {
    // One document, built from the same routes: the Enterprise app serves what `ats-api` serves.
    let w = world().await;
    let served = w.app.send("GET", "/openapi.json", None, Value::Null).await;
    assert_eq!(served.status, 200);
    let community: Value = serde_json::from_str(&ats_api::openapi::to_json()).unwrap();
    assert_eq!(served.json, community);
    assert!(served.json["paths"][EXPORTS]["post"].is_object());
}
