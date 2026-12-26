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
use std::sync::atomic::{AtomicBool, Ordering};

use ats_core::ai::BoxFuture;
use ats_core::auth::OrgRole;
use ats_core::country_packs::Purpose;
use ats_core::extensions::compliance::{
    ComplianceDocument, ComplianceError, ComplianceExportRequest, ComplianceExporter,
    PreparedComplianceExport,
};
use ats_core::privacy::guard::require_active_consent;
use ats_core::tenancy::TenantTx;
use ats_core::testing::compliance::{ComplianceSeed, PII, at, seed, seed_in};
use ats_core::testing::{self, ai_feature};
use ats_ee::compliance::EnterpriseExporter;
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
    let headers = response.headers().clone();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    Response {
        status,
        headers,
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

/// The criteria of the entry `id` in a new EU AI Act export.
async fn exported_criteria(w: &World, id: &str) -> Value {
    let response = export(w, &w.owner, body("eu_ai_act")).await;
    assert_eq!(response.status, 200, "{}", response.text);
    let entries = response.json["ai_audit_log"]["entries"]
        .as_array()
        .expect("entries");
    let entry = entries
        .iter()
        .find(|entry| entry["id"] == id)
        .expect("entry");
    entry["weights"].clone()
}

#[tokio::test]
async fn an_export_never_shows_an_empty_criterion() {
    let w = world().await;
    let (pool, org, unit) = (&w.app.pool, w.app.organization, w.app.unit);
    let candidate = w.seeded.ana;
    let now = at(7, 9);
    let mut tx = testing::tenant_tx(pool, org).await;
    let consent = require_active_consent(&mut tx, unit, candidate, Purpose::AiScoring, now)
        .await
        .expect("consent")
        .consent_id();
    tx.commit().await.expect("commit");
    let v1 = ai_feature::append_version_1_row(pool, org, unit, candidate, consent, now)
        .await
        .to_string();
    let criterion = uuid::Uuid::from_u128(1);
    let score =
        ai_feature::append_score_of_criterion(pool, org, unit, candidate, (criterion, "Rust"), now)
            .await;

    assert_eq!(
        exported_criteria(&w, &score.to_string()).await,
        json!([{ "criterion_id": criterion, "name": "Rust", "weight": 100 }])
    );
    assert_eq!(
        exported_criteria(&w, &v1).await,
        json!([{ "criterion_id": null, "name": "rust", "weight": 3 }])
    );

    ai_feature::erase_payload(pool, org, score).await;
    assert_eq!(
        exported_criteria(&w, &score.to_string()).await,
        json!([{ "criterion_id": criterion, "name": criterion.to_string(), "weight": 100 }])
    );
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

async fn audit_entries(w: &World, action: &str) -> Vec<Value> {
    let response = w
        .app
        .send(
            "GET",
            &format!("/v1/audit-logs?action={action}"),
            Some(&w.owner),
            Value::Null,
        )
        .await;
    assert_eq!(response.status, 200, "{}", response.text);
    response.json["items"].as_array().unwrap().clone()
}

#[tokio::test]
async fn compliance_exports_record_pack_window_scope_actor_and_trace() {
    let w = world().await;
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
    let key = created.json["key"].as_str().unwrap();

    let dpo = as_key(&w, key, "POST", EXPORTS, body("dpo")).await;
    assert_eq!(dpo.status, 200, "{}", dpo.text);
    let mut request = body("eu_ai_act");
    request["business_unit_id"] = json!(w.app.unit);
    let ai = export(&w, &w.owner, request).await;
    assert_eq!(ai.status, 200, "{}", ai.text);

    let entries = audit_entries(&w, "compliance_export.generated").await;
    assert_eq!(entries.len(), 2);
    for (response, pack, unit, actor, subject) in [
        (
            dpo,
            "dpo",
            Value::Null,
            json!({ "kind": "api_key", "id": created.json["api_key"]["id"] }),
            json!({ "kind": "organization", "id": w.app.organization }),
        ),
        (
            ai,
            "eu_ai_act",
            json!(w.app.unit),
            json!({ "kind": "user", "id": w.app.owner }),
            json!({ "kind": "business_unit", "id": w.app.unit }),
        ),
    ] {
        let trace = response.headers["x-request-id"].to_str().unwrap();
        let entry = entries
            .iter()
            .find(|entry| entry["trace_id"] == trace)
            .unwrap();
        assert_eq!(entry["business_unit_id"], unit);
        assert_eq!(entry["actor"], actor);
        assert_eq!(entry["subject"], subject);
        assert_eq!(
            entry["details"],
            json!({
                "pack": pack,
                "from": "2026-12-01T00:00:00Z",
                "to": "2027-01-01T00:00:00Z",
            })
        );
        if pack == "eu_ai_act" {
            let verifications = audit_entries(&w, "ai_audit.chain_verified").await;
            assert_eq!(verifications.len(), 1);
            assert_eq!(verifications[0]["trace_id"], trace);
        }
    }
}

#[tokio::test]
async fn an_export_audit_write_failure_prevents_delivery_and_rolls_back_verification() {
    let w = world().await;
    sqlx::query("ALTER TABLE audit_logs ADD CHECK (action <> 'compliance_export.generated')")
        .execute(&w.app.pool)
        .await
        .unwrap();

    for pack in ["dpo", "eu_ai_act"] {
        let response = export(&w, &w.owner, body(pack)).await;
        assert_problem(&response, 500, "internal-error");
    }
    assert!(
        audit_entries(&w, "compliance_export.generated")
            .await
            .is_empty()
    );
    assert!(
        audit_entries(&w, "ai_audit.chain_verified")
            .await
            .is_empty()
    );
}

// Every row has the same timestamp, so a timestamp-only cursor would skip rows at a page boundary.
async fn insert_erasure_events(
    pool: &sqlx::PgPool,
    organization: ats_core::ids::OrganizationId,
    count: i32,
) {
    insert_erasure_events_at(pool, organization, count, "2026-12-02T10:00:00Z").await;
}

async fn insert_erasure_events_at(
    pool: &sqlx::PgPool,
    organization: ats_core::ids::OrganizationId,
    count: i32,
    occurred_at: &str,
) {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(organization.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        r#"INSERT INTO audit_logs (id, organization_id, actor, action, subject, details, occurred_at)
         SELECT gen_random_uuid(), $1, '{"kind":"system"}'::jsonb, 'erasure.completed',
                jsonb_build_object('kind', 'candidate', 'id', gen_random_uuid()), '{}'::jsonb,
                $3::text::timestamptz
         FROM generate_series(1, $2)"#,
    )
    .bind(organization.as_uuid())
    .bind(count)
    .bind(occurred_at)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn a_dpo_export_returns_every_event_beyond_ten_thousand_with_a_shared_timestamp() {
    let app = EnterpriseApp::new().await;
    insert_erasure_events(&app.pool, app.organization, 10_001).await;
    let mut request = body("dpo");
    request["from"] = json!("2024-01-01T00:00:00Z");
    let response = app
        .send("POST", EXPORTS, Some(&app.owner_session), request)
        .await;
    assert_eq!(response.status, 200, "{}", response.text);
    let events = response.json["erasures"]["events"].as_array().unwrap();
    let ids: std::collections::BTreeSet<_> = events
        .iter()
        .map(|row| row["audit_entry_id"].as_str().unwrap())
        .collect();
    assert_eq!(events.len(), 10_001);
    assert_eq!(ids.len(), events.len());
    assert_eq!(response.json["erasures"]["counts"][0]["total"], 10_001);
}

#[derive(Debug)]
struct ExportWithConcurrentWrite(sqlx::PgPool, EnterpriseExporter);

impl ComplianceExporter for ExportWithConcurrentWrite {
    fn available(
        &self,
        _organization: ats_core::ids::OrganizationId,
        _now: jiff::Timestamp,
    ) -> bool {
        true
    }

    fn prepare(
        &self,
        request: ComplianceExportRequest,
    ) -> BoxFuture<'_, Result<Box<dyn PreparedComplianceExport + '_>, ComplianceError>> {
        Box::pin(async move {
            let prepared = self.1.prepare(request).await?;
            Ok(Box::new(ConcurrentWrite {
                pool: &self.0,
                prepared,
            }) as Box<dyn PreparedComplianceExport>)
        })
    }
}

struct ConcurrentWrite<'a> {
    pool: &'a sqlx::PgPool,
    prepared: Box<dyn PreparedComplianceExport + 'a>,
}

impl PreparedComplianceExport for ConcurrentWrite<'_> {
    fn export<'a>(
        self: Box<Self>,
        tx: &'a mut TenantTx,
    ) -> BoxFuture<'a, Result<ComplianceDocument, ComplianceError>>
    where
        Self: 'a,
    {
        Box::pin(async move {
            // The route has started the export transaction. Commit from another connection
            // before the exporter reads its sections.
            insert_erasure_events(self.pool, tx.organization_id(), 1).await;
            self.prepared.export(tx).await
        })
    }
}

#[tokio::test]
async fn a_dpo_export_excludes_a_write_committed_after_the_export_started() {
    let mut app = EnterpriseApp::new().await;
    insert_erasure_events(&app.pool, app.organization, 1).await;
    let mut extensions = ats_ee::extensions(&ats_ee::license::keys::production())
        .expect("the Enterprise extensions are configured");
    extensions.compliance_exporter =
        std::sync::Arc::new(ExportWithConcurrentWrite(app.pool.clone(), app.exporter()));
    app.set_extensions(extensions);

    let response = app
        .send("POST", EXPORTS, Some(&app.owner_session), body("dpo"))
        .await;
    assert_eq!(response.status, 200, "{}", response.text);
    assert_eq!(
        response.json["erasures"]["events"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(response.json["erasures"]["counts"][0]["total"], 1);

    app.set_export_limits(64 * 1024 * 1024, std::time::Duration::from_secs(60));
    let subsequent = app
        .send("POST", EXPORTS, Some(&app.owner_session), body("dpo"))
        .await;
    assert_eq!(subsequent.status, 200, "{}", subsequent.text);
    assert_eq!(subsequent.json["erasures"]["counts"][0]["total"], 2);
}

#[tokio::test]
async fn an_eu_ai_act_export_and_its_quota_check_share_a_one_connection_pool() {
    let app = EnterpriseApp::with_max_connections(1).await;
    let foreign = seed(&app.pool, "foreign").await;
    let mut request = body("eu_ai_act");
    request["business_unit_id"] = json!(foreign.unit_a.as_uuid());
    let response = app
        .send("POST", EXPORTS, Some(&app.owner_session), request)
        .await;
    assert_problem(&response, 404, "not-found");

    let mut request = body("eu_ai_act");
    request["business_unit_id"] = json!(app.unit.as_uuid());
    for _ in 0..5 {
        let response = app
            .send("POST", EXPORTS, Some(&app.owner_session), request.clone())
            .await;
        assert_eq!(response.status, 200, "{}", response.text);
        assert_eq!(response.json["chain_verification"]["verified"], true);
    }
    let response = app
        .send("POST", EXPORTS, Some(&app.owner_session), request)
        .await;
    assert_problem(&response, 429, "rate-limited");
}

#[tokio::test]
async fn unavailable_export_storage_preserves_all_five_standalone_verifications() {
    let mut w = world().await;
    let directory = tempfile::tempdir().unwrap();
    let deadline = std::time::Duration::from_secs(60);
    const NOT_CONFIGURED: &str = "Compliance export storage is not configured on this server.";
    for (exporter, not_configured) in [
        (EnterpriseExporter::default(), true),
        (
            EnterpriseExporter::new(directory.path().join("missing"), 1024, deadline),
            false,
        ),
        (
            EnterpriseExporter::new(directory.path().to_path_buf(), 1, deadline),
            false,
        ),
    ] {
        let mut extensions = ats_ee::extensions(&ats_ee::license::keys::production())
            .expect("the Enterprise extensions are configured");
        extensions.compliance_exporter = std::sync::Arc::new(exporter);
        w.app.set_extensions(extensions);

        let unavailable = export(&w, &w.owner, body("eu_ai_act")).await;
        assert_problem(&unavailable, 503, "service-unavailable");
        assert_eq!(
            unavailable.json["detail"] == NOT_CONFIGURED,
            not_configured,
            "{}",
            unavailable.text
        );
        assert!(
            !unavailable.text.contains("VEYTOR_"),
            "{}",
            unavailable.text
        );
    }

    for run in 1..=5 {
        let response = verify(&w, &w.owner).await;
        assert_eq!(
            response.status, 200,
            "verification {run}: {}",
            response.text
        );
    }
    assert_problem(&verify(&w, &w.owner).await, 429, "rate-limited");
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
    w.app.clock.advance(std::time::Duration::from_secs(601));
    for refused in [
        export(&w, &w.owner, body("eu_ai_act")).await,
        verify(&w, &w.owner).await,
    ] {
        assert_problem(&refused, 429, "rate-limited");
        assert_eq!(refused.headers[axum::http::header::RETRY_AFTER], "2999");
    }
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
    w.app.clock.advance(std::time::Duration::from_secs(2999));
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
    let schema = &served.json["paths"][EXPORTS]["post"]["responses"]["200"]["content"]["application/json"]
        ["schema"];
    assert_eq!(
        schema["$ref"],
        "#/components/schemas/ComplianceExportDocument"
    );
    let schema = &served.json["components"]["schemas"]["ComplianceExportDocument"];
    assert_eq!(schema["oneOf"].as_array().unwrap().len(), 2);
    let schemas = &served.json["components"]["schemas"];
    assert_eq!(
        schemas["AiAuditLog"]["properties"]["entries"]["items"]["$ref"],
        "#/components/schemas/ComplianceAiAuditEntry"
    );
    assert!(
        schemas["ComplianceAiAuditEntry"]["properties"]["input_digest_comparison_only"].is_object()
    );
    assert!(schemas["AiAuditLogEntry"]["properties"]["input_digest"].is_object());
}

#[derive(Debug, Default)]
struct PausingExport {
    exporter: EnterpriseExporter,
    started: tokio::sync::Notify,
    fail: tokio::sync::Notify,
    finish: AtomicBool,
}

impl ComplianceExporter for PausingExport {
    fn available(
        &self,
        _organization: ats_core::ids::OrganizationId,
        _now: jiff::Timestamp,
    ) -> bool {
        true
    }

    fn prepare(
        &self,
        request: ComplianceExportRequest,
    ) -> BoxFuture<'_, Result<Box<dyn PreparedComplianceExport + '_>, ComplianceError>> {
        Box::pin(async move {
            let prepared = self.exporter.prepare(request).await?;
            Ok(Box::new(PausedPack {
                controls: self,
                prepared,
            }) as Box<dyn PreparedComplianceExport>)
        })
    }
}

struct PausedPack<'a> {
    controls: &'a PausingExport,
    prepared: Box<dyn PreparedComplianceExport + 'a>,
}

impl PreparedComplianceExport for PausedPack<'_> {
    fn export<'a>(
        self: Box<Self>,
        tx: &'a mut TenantTx,
    ) -> BoxFuture<'a, Result<ComplianceDocument, ComplianceError>>
    where
        Self: 'a,
    {
        Box::pin(async move {
            let document = self.prepared.export(tx).await?;
            if self.controls.finish.load(Ordering::Relaxed) {
                return Ok(document);
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                let metadata = document.file.metadata().unwrap();
                assert_eq!(
                    metadata.nlink(),
                    0,
                    "the spool must have no directory entry"
                );
                assert_eq!(metadata.mode() & 0o077, 0, "the spool must be private");
            }
            self.controls.started.notify_one();
            self.controls.fail.notified().await;
            Err(std::io::Error::other("simulated spool write failure").into())
        })
    }
}

#[tokio::test]
async fn export_admission_rejects_overload_and_recovers_after_failure_and_cancellation() {
    let mut app = EnterpriseApp::with_max_connections(3).await;
    let exporter = std::sync::Arc::new(PausingExport {
        exporter: app.exporter(),
        ..PausingExport::default()
    });
    let mut extensions = ats_ee::extensions(&ats_ee::license::keys::production())
        .expect("the Enterprise extensions are configured");
    extensions.compliance_exporter = exporter.clone();
    app.set_extensions(extensions);
    let request = |pack| {
        Request::post(EXPORTS)
            .header("origin", common::ORIGIN)
            .header(
                "cookie",
                format!("__Host-talvoro_session={}", app.owner_session),
            )
            .header("content-type", "application/json")
            .body(Body::from(body(pack).to_string()))
            .unwrap()
    };

    let failing = tokio::spawn(app.router.clone().oneshot(request("dpo")));
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        exporter.started.notified(),
    )
    .await
    .expect("the exporter should reach its pause");
    let busy = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        app.send("POST", EXPORTS, Some(&app.owner_session), body("eu_ai_act")),
    )
    .await
    .expect("overload must fail promptly");
    assert_problem(&busy, 503, "service-unavailable");
    exporter.fail.notify_one();
    assert_eq!(failing.await.unwrap().unwrap().status(), 500);

    let cancelling = tokio::spawn(app.router.clone().oneshot(request("dpo")));
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        exporter.started.notified(),
    )
    .await
    .expect("the exporter should reach its pause");
    cancelling.abort();
    assert!(cancelling.await.unwrap_err().is_cancelled());

    // All five verifications are still available after the rejected admission.
    exporter.finish.store(true, Ordering::Relaxed);
    for _ in 0..5 {
        let response = app
            .send("POST", EXPORTS, Some(&app.owner_session), body("eu_ai_act"))
            .await;
        assert_eq!(response.status, 200, "{}", response.text);
    }
}

#[tokio::test]
async fn a_finished_export_releases_the_connection_before_the_download_and_the_slot_on_drop() {
    let app = EnterpriseApp::with_max_connections(1).await;
    insert_erasure_events(&app.pool, app.organization, 1_001).await;
    let request = || {
        Request::post(EXPORTS)
            .header("origin", common::ORIGIN)
            .header(
                "cookie",
                format!("__Host-talvoro_session={}", app.owner_session),
            )
            .header("content-type", "application/json")
            .body(Body::from(body("dpo").to_string()))
            .unwrap()
    };
    let response = app.router.clone().oneshot(request()).await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["content-type"], "application/json");
    assert_eq!(response.headers()["cache-control"], "private, no-store");
    let mut download = response.into_body();
    let first = download
        .frame()
        .await
        .unwrap()
        .unwrap()
        .into_data()
        .unwrap();
    assert!(
        first.len() < 1_001 * 100,
        "the response delivered the entire export in one frame"
    );

    // Authentication and overload handling can use the only database connection even
    // while the first response still holds its download slot.
    let competing = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        app.router.clone().oneshot(request()),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(competing.status(), 503);
    drop(download);

    let retry = app
        .send("POST", EXPORTS, Some(&app.owner_session), body("dpo"))
        .await;
    assert_eq!(retry.status, 200, "{}", retry.text);
    assert_eq!(
        retry.json["erasures"]["events"].as_array().unwrap().len(),
        1_001
    );
}

fn dpo_request(app: &EnterpriseApp) -> Request<Body> {
    Request::post(EXPORTS)
        .header("origin", common::ORIGIN)
        .header(
            "cookie",
            format!("__Host-talvoro_session={}", app.owner_session),
        )
        .header("content-type", "application/json")
        .body(Body::from(body("dpo").to_string()))
        .unwrap()
}

#[tokio::test]
async fn export_storage_capacity_covers_finished_downloads_and_releases_on_drop() {
    let mut app = EnterpriseApp::new().await;
    insert_erasure_events(&app.pool, app.organization, 250).await;
    let reference = app
        .send("POST", EXPORTS, Some(&app.owner_session), body("dpo"))
        .await;
    assert_eq!(reference.status, 200);
    app.set_export_limits(
        reference.text.len() as u64,
        std::time::Duration::from_secs(60),
    );

    let first = app.router.clone().oneshot(dpo_request(&app)).await.unwrap();
    assert_eq!(first.status(), 200);
    let busy = app
        .send("POST", EXPORTS, Some(&app.owner_session), body("dpo"))
        .await;
    assert_problem(&busy, 503, "service-unavailable");
    drop(first);

    let retry = app
        .send("POST", EXPORTS, Some(&app.owner_session), body("dpo"))
        .await;
    assert_eq!(retry.status, 200);
    assert_eq!(retry.json, reference.json);
}

#[tokio::test]
async fn a_stalled_download_releases_storage_and_admission_without_a_body_poll() {
    let mut app = EnterpriseApp::with_max_connections(1).await;
    insert_erasure_events(&app.pool, app.organization, 250).await;
    let reference = app
        .send("POST", EXPORTS, Some(&app.owner_session), body("dpo"))
        .await;
    assert_eq!(reference.status, 200);
    app.set_export_limits(
        reference.text.len() as u64,
        std::time::Duration::from_secs(30),
    );
    let response = app.router.clone().oneshot(dpo_request(&app)).await.unwrap();
    assert_eq!(response.status(), 200);
    let mut stalled = response.into_body();
    assert!(stalled.frame().await.unwrap().unwrap().is_data());

    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(31)).await;
    tokio::time::resume();

    let retry = app
        .send("POST", EXPORTS, Some(&app.owner_session), body("dpo"))
        .await;
    assert_eq!(retry.status, 200, "{}", retry.text);
    assert_eq!(
        retry.json["erasures"]["events"].as_array().unwrap().len(),
        250
    );
    assert!(stalled.frame().await.unwrap().is_err());
}

#[tokio::test]
async fn an_export_that_runs_out_of_storage_returns_a_problem_and_releases_written_bytes() {
    let mut app = EnterpriseApp::new().await;
    insert_erasure_events(&app.pool, app.organization, 1_001).await;
    app.set_export_limits(80 * 1024, std::time::Duration::from_secs(60));

    let exhausted = app
        .send("POST", EXPORTS, Some(&app.owner_session), body("dpo"))
        .await;
    assert_problem(&exhausted, 503, "service-unavailable");

    let mut smaller = body("dpo");
    smaller["from"] = json!("2026-12-03T00:00:00Z");
    insert_erasure_events_at(&app.pool, app.organization, 250, "2026-12-04T10:00:00Z").await;
    let retry = app
        .send("POST", EXPORTS, Some(&app.owner_session), smaller)
        .await;
    assert_eq!(retry.status, 200, "{}", retry.text);
    assert_eq!(
        retry.json["erasures"]["events"].as_array().unwrap().len(),
        250
    );
}
