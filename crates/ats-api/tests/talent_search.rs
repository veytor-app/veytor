//! `POST …/talent-pool/search` (talent pool search spec §§7.1 and 7.2): who may search, what a
//! request is refused for, and what a result shows.

mod common;
#[path = "../../ats-core/tests/talent_world/mod.rs"]
mod talent_world;

use std::sync::Arc;

use ats_api::app::{AppState, AuthConfig, LayerConfig};
use ats_core::ai::{
    Clock, EnvCredentialResolver, FakeProvider, GatewaySettings, InMemoryUsageStore, LlmGateway,
};
use ats_core::auth::OrgRole;
use ats_core::auth::permissions::BusinessUnitRole;
use ats_core::extensions::pii::{CommunityMasker, FieldView, PiiField, PiiMasker, Viewer};
use ats_core::ids::BusinessUnitId;
use ats_core::llm_credentials::{CredentialsFallback, DbCredentialResolver};
use ats_core::storage::{
    ConfiguredStore, ContentKind, DEFAULT_MAX_OBJECT_BYTES, LocalFsObjectStore, ObjectKey,
    ObjectStore,
};
use ats_core::talent::jobs::TalentAi;
use ats_core::talent::protected::without_protected_terms;
use ats_core::testing;
use axum::Router;
use common::team::{Org, assert_problem, error_codes, org};
use common::{AuthApp, TestResponse, call, session_for, start_time};
use serde_json::{Value, json};
use sqlx::{PgPool, Postgres, Transaction};
use talent_world::{Profile, World};
use uuid::Uuid;

/// A router on the same database that embeds the text of a search with `fake`.
fn router_with_embeddings(app: &AuthApp, fake: Arc<FakeProvider>) -> Router {
    let env = EnvCredentialResolver::from_lookup(|name| match name {
        "LLM_PROVIDER" => Some("fake".to_owned()),
        "LLM_MODEL" => Some("fake-model".to_owned()),
        "LLM_EMBEDDING_MODEL" => Some("fake-embed".to_owned()),
        _ => None,
    })
    .expect("a fake provider");
    let credentials = Arc::new(
        DbCredentialResolver::new(app.pool.clone(), None)
            .with_fallback(CredentialsFallback::Env, env),
    );
    let gateway = LlmGateway::new(
        GatewaySettings::default(),
        credentials.clone(),
        Arc::new(InMemoryUsageStore::default()),
        app.clock.clone() as Arc<dyn Clock>,
    )
    .with_provider(fake)
    .with_authorization_pool(app.pool.clone());
    let mut state = AppState::new(app.pool.clone(), testing::digest_keys())
        .with_clock(app.clock.clone())
        .with_auth(AuthConfig {
            public_origin: Some(common::ORIGIN.to_owned()),
            ..AuthConfig::default()
        });
    state.talent_ai = Some(TalentAi {
        gateway,
        credentials,
    });
    ats_api::app::router(state, LayerConfig::default())
}

async fn pool_of(count: usize) -> (AuthApp, Org) {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let world = World::attach(
        app.pool.clone(),
        acme.id,
        acme.unit,
        acme.owner,
        start_time(),
    );
    for months in 0..count {
        world
            .profile(Profile {
                words: "rust engineer",
                months: 24 + i32::try_from(months).expect("small"),
                ..Profile::default()
            })
            .await;
    }
    (app, acme)
}

async fn search(app: &AuthApp, acme: &Org, token: &str, body: Value) -> TestResponse {
    let uri = format!(
        "/v1/business-units/{}/talent-pool/search",
        acme.unit.as_uuid()
    );
    call(&app.router, "POST", &uri, token, Some(body)).await
}

/// A router on the same database whose object store holds every seeded resume.
async fn router_with_files(app: &AuthApp, directory: &std::path::Path) -> Router {
    let store = Arc::new(LocalFsObjectStore::new(
        directory.to_path_buf(),
        b"0123456789abcdef0123456789abcdef".to_vec().into(),
        DEFAULT_MAX_OBJECT_BYTES,
        app.clock.clone(),
    ));
    let mut tx = app.pool.begin().await.expect("begin");
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .expect("system access");
    let documents: Vec<(Uuid, Uuid)> =
        sqlx::query_as("SELECT organization_id, id FROM candidate_documents")
            .fetch_all(&mut *tx)
            .await
            .expect("the documents");
    for (organization, id) in documents {
        let key = ObjectKey::for_organization(organization, "resumes", &id.to_string())
            .expect("an object key");
        store
            .put(&key, b"%PDF-1.4\n%%EOF\n", ContentKind::Pdf)
            .await
            .expect("put");
        sqlx::query("UPDATE candidate_documents SET object_key = $2 WHERE id = $1")
            .bind(id)
            .bind(key.as_str())
            .execute(&mut *tx)
            .await
            .expect("the key");
    }
    tx.commit().await.expect("commit");
    let state = AppState::new(app.pool.clone(), testing::digest_keys())
        .with_clock(app.clock.clone())
        .with_auth(AuthConfig {
            public_origin: Some(common::ORIGIN.to_owned()),
            ..AuthConfig::default()
        })
        .with_storage(ConfiguredStore::Local(store));
    ats_api::app::router(state, LayerConfig::default())
}

#[tokio::test]
async fn a_search_returns_ranked_candidates_and_its_warnings() {
    let (app, acme) = pool_of(3).await;

    let response = search(
        &app,
        &acme,
        &acme.owner_token,
        json!({
            "semantic_text": "engineer",
            "filter": { "experience": { "max_years": 40 } },
            "limit": 2,
        }),
    )
    .await;

    assert_eq!(response.status, 200, "{}", response.text);
    let body = response.json();
    assert_eq!(body["total"], 3);
    assert_eq!(body["semantic"], "unavailable");
    assert_eq!(body["findings"][0]["code"], "talent_search.experience_cap");
    assert!(body["next_cursor"].is_string());
    let item = &body["items"][0];
    assert_eq!(item["rank"], 1);
    assert_eq!(item["candidate"]["full_name"], "Ana Souza");
    assert_eq!(item["candidate"]["masked_fields"], json!([]));
    assert_eq!(item["justification"]["text"]["rank"], 1);
    assert_eq!(item["justification"]["preferences"]["pay"], "not_stated");

    let next = search(
        &app,
        &acme,
        &acme.owner_token,
        json!({
            "semantic_text": "engineer",
            "filter": { "experience": { "max_years": 40 } },
            "cursor": body["next_cursor"],
        }),
    )
    .await;
    assert_eq!(next.json()["items"][0]["rank"], 3, "{}", next.text);

    let other = search(
        &app,
        &acme,
        &acme.owner_token,
        json!({ "semantic_text": "rust", "filter": {}, "cursor": body["next_cursor"] }),
    )
    .await;
    assert_problem(&other, 400, "malformed-request");
}

#[tokio::test]
async fn a_country_without_a_place_is_warned_about() {
    let (app, acme) = pool_of(0).await;

    let response = search(
        &app,
        &acme,
        &acme.owner_token,
        json!({ "semantic_text": "", "filter": { "location": { "country_code": "US" } } }),
    )
    .await;

    assert_eq!(response.status, 200, "{}", response.text);
    assert_eq!(
        response.json()["findings"][0]["code"],
        "talent_search.country_without_place"
    );

    // A router that knows the postal codes of the tests.
    let router = app.router_with_masker(Arc::new(CommunityMasker));
    let placed = search_on(&router, &acme, placed_body()).await;
    assert_eq!(placed.status, 200, "{}", placed.text);
    assert_eq!(placed.json()["findings"], json!([]));
}

#[tokio::test]
async fn a_postal_code_without_a_radius_searches_the_country_alone() {
    let (app, acme) = pool_of(0).await;
    World::attach(
        app.pool.clone(),
        acme.id,
        acme.unit,
        acme.owner,
        start_time(),
    )
    .profile(Profile {
        country: Some("US"),
        ..Profile::default()
    })
    .await;
    let router = app.router_with_masker(Arc::new(CommunityMasker));
    let located =
        |location: Value| json!({ "semantic_text": "", "filter": { "location": location } });
    let alone = search_on(&router, &acme, located(json!({ "country_code": "US" }))).await;
    assert_eq!(alone.status, 200, "{}", alone.text);
    assert_eq!(alone.json()["total"], 1, "{}", alone.text);
    let known = placed_body()["filter"]["location"]["postal_code"].clone();

    for postal_code in [known, json!("00000")] {
        let response = search_on(
            &router,
            &acme,
            located(json!({ "country_code": "US", "postal_code": postal_code })),
        )
        .await;

        assert_eq!(response.status, 200, "{}", response.text);
        let (body, expected) = (response.json(), alone.json());
        assert_eq!(body["total"], expected["total"], "{body}");
        assert_eq!(body["findings"], expected["findings"], "{body}");
        assert_eq!(
            body["findings"][0]["code"],
            "talent_search.country_without_place"
        );
    }
}

#[tokio::test]
async fn only_a_user_with_the_pii_permission_may_search() {
    let (app, acme) = pool_of(1).await;
    let body = json!({ "semantic_text": "engineer", "filter": {} });

    let interviewer = testing::insert_user(
        &app.pool,
        acme.id,
        "interviewer@acme.test",
        OrgRole::Member,
        None,
    )
    .await;
    testing::insert_membership(
        &app.pool,
        acme.id,
        interviewer,
        acme.unit,
        BusinessUnitRole::Interviewer,
    )
    .await;
    let token = session_for(&app.pool, acme.id, interviewer).await;
    assert_problem(
        &search(&app, &acme, &token, body.clone()).await,
        403,
        "forbidden",
    );

    let key = call(
        &app.router,
        "POST",
        "/v1/api-keys",
        &acme.owner_token,
        Some(json!({ "name": "CI", "grant": { "role": "admin" } })),
    )
    .await;
    assert_eq!(key.status, 201, "{}", key.text);
    let key = key.json()["key"].as_str().expect("a key").to_owned();
    for (operation, body) in [
        ("search", body),
        ("natural-search", json!({ "query": "engineer" })),
    ] {
        let request = axum::http::Request::post(format!(
            "/v1/business-units/{}/talent-pool/{operation}",
            acme.unit.as_uuid()
        ))
        .header("authorization", format!("Bearer {key}"))
        .header("content-type", "application/json")
        .body(axum::body::Body::from(body.to_string()))
        .expect("a request");
        assert_problem(&common::send(&app.router, request).await, 403, "forbidden");
    }
}

#[tokio::test]
async fn a_request_is_refused_for_its_fields_and_its_words() {
    let (app, acme) = pool_of(1).await;
    let refused = async |body: Value| {
        let response = search(&app, &acme, &acme.owner_token, body).await;
        (error_codes(&response), response)
    };

    let (_, response) = refused(json!({
        "semantic_text": "x".repeat(501),
        "limit": 51,
        "filter": {
            "experience": { "min_years": 5, "max_years": 1 },
            "location": { "country_code": "US", "radius": 10 },
            "contract_types": ["nothing"],
        },
    }))
    .await;
    let pointers: Vec<String> = response.json()["errors"]
        .as_array()
        .expect("errors")
        .iter()
        .map(|e| e["pointer"].as_str().expect("a pointer").to_owned())
        .collect();
    assert_eq!(
        pointers,
        [
            "/semantic_text",
            "/limit",
            "/filter/experience",
            "/filter/location/radius",
            "/filter/contract_types/0",
        ]
    );

    let (codes, _) = refused(json!({ "semantic_text": " ", "filter": {} })).await;
    assert_eq!(codes, ["talent_search.empty_query"]);

    let (codes, response) = refused(json!({
        "semantic_text": "java jane@example.test",
        "filter": {},
    }))
    .await;
    assert_eq!(codes, ["talent_search.query_holds_identity_key"]);
    let error = &response.json()["errors"][0];
    assert_eq!(
        (&error["key_kind"], &error["start"], &error["end"]),
        (&json!("email"), &json!(5), &json!(22))
    );
    assert!(!response.text.contains("jane@"));

    for text in ["male only", "applicants under 30"] {
        let (codes, response) = refused(json!({ "semantic_text": text, "filter": {} })).await;
        assert_eq!(codes, ["talent_search.query_blocked"], "{text}");
        assert!(response.json()["errors"][0]["rule_id"].is_string());
    }
}

#[tokio::test]
async fn a_hidden_character_does_not_pass_a_blocked_phrase_to_a_provider() {
    let (app, acme) = pool_of(1).await;
    let fake = Arc::new(FakeProvider::new());
    let router = router_with_embeddings(&app, fake.clone());

    for c in ['\u{1}', '\u{FFF9}', '\u{B}', '\u{C}', '\u{85}'] {
        let hidden = format!("ma{c}le only");
        for body in [
            json!({ "semantic_text": hidden, "filter": {} }),
            json!({ "semantic_text": "rust", "filter": { "skills": [{ "name": hidden }] } }),
        ] {
            let response = search_on(&router, &acme, body).await;
            assert_eq!(response.status, 422, "{}", response.text);
            assert_eq!(
                error_codes(&response),
                ["talent_search.query_blocked"],
                "{c:?}"
            );
        }
    }
    assert!(fake.embed_requests().is_empty());

    // The same router does reach the provider for a query it accepts.
    search_on(
        &router,
        &acme,
        json!({ "semantic_text": "rust", "filter": {} }),
    )
    .await;
    assert_eq!(fake.embed_requests().len(), 1);
}

/// Spec §7.2: the text is also checked as it will be used, without numbers and words for sex or
/// age.
#[tokio::test]
async fn a_phrase_that_is_blocked_once_reduced_reaches_no_provider() {
    let (app, acme) = pool_of(1).await;
    let fake = Arc::new(FakeProvider::new());
    let router = router_with_embeddings(&app, fake.clone());
    let refused = |text: &str, chip: bool| {
        if chip {
            json!({ "semantic_text": "rust", "filter": { "skills": [{ "name": text }] } })
        } else {
            json!({ "semantic_text": text, "filter": {} })
        }
    };

    for chip in [false, true] {
        let plain = search_on(&router, &acme, refused("christians only", chip)).await;
        assert_eq!(plain.status, 422, "{}", plain.text);
        for text in ["christians 12 only", "christians young only"] {
            let response = search_on(&router, &acme, refused(text, chip)).await;
            assert_eq!(response.status, 422, "{}", response.text);
            assert_eq!(error_codes(&response), ["talent_search.query_blocked"]);
            assert_eq!(
                response.json()["errors"][0]["rule_id"],
                plain.json()["errors"][0]["rule_id"],
                "{text}"
            );
        }
    }

    assert!(fake.embed_requests().is_empty());
}

#[tokio::test]
async fn the_sixty_first_search_of_a_minute_is_rate_limited() {
    let (app, acme) = pool_of(0).await;
    let body = json!({ "semantic_text": "engineer", "filter": {} });
    for _ in 0..60 {
        let response = search(&app, &acme, &acme.owner_token, body.clone()).await;
        assert_eq!(response.status, 200, "{}", response.text);
    }

    let response = search(&app, &acme, &acme.owner_token, body).await;

    assert_problem(&response, 429, "rate-limited");
}

#[tokio::test]
async fn the_entries_of_a_search_show_their_ranking_settings_and_none_of_its_words() {
    let (app, acme) = pool_of(1).await;
    let found = search(
        &app,
        &acme,
        &acme.owner_token,
        json!({
            "semantic_text": "engineer canaryword",
            "filter": { "experience": { "min_years": 1, "max_years": 47 } },
        }),
    )
    .await;
    assert_eq!(found.status, 200, "{}", found.text);
    let candidate = found.json()["items"][0]["candidate"]["id"]
        .as_str()
        .expect("a candidate")
        .to_owned();

    let logs = call(
        &app.router,
        "GET",
        "/v1/ai-audit-logs",
        &acme.owner_token,
        None,
    )
    .await;
    assert_eq!(logs.status, 200, "{}", logs.text);
    let entry = &logs.json()["items"][0];
    let settings = json!({ "kind": "structured", "rrf_k": 60 });
    assert_eq!(entry["weights"]["talent_search"], settings);
    assert_eq!(entry["usage_record_id"], Value::Null);

    // The export signs the candidate's resume, so it needs an object store.
    let files = tempfile::tempdir().expect("temp dir");
    let router = router_with_files(&app, files.path()).await;

    let staff = call(
        &router,
        "POST",
        &format!(
            "/v1/business-units/{}/candidates/{candidate}/export",
            acme.unit.as_uuid()
        ),
        &acme.owner_token,
        None,
    )
    .await;
    let (_, session) = testing::insert_portal_session(
        &app.pool,
        acme.id,
        acme.unit,
        ats_core::ids::CandidateId::from_uuid(candidate.parse().expect("an id")),
        "search-export@acme.test",
        app.clock.now(),
    )
    .await;
    let cookie = session.cookie_value();
    let me = common::portal::portal_call(&router, "GET", "/v1/portal/me", cookie, None).await;
    let mut request = common::portal::unbound_portal_request(
        "GET",
        "/v1/portal/export",
        Some(cookie),
        None,
        common::PEER,
    );
    request.headers_mut().insert(
        "talvoro-portal-session-reference",
        me.json()["session_reference"]
            .as_str()
            .expect("a reference")
            .parse()
            .expect("a header"),
    );
    let portal = common::send(&router, request).await;

    for export in [staff, portal] {
        assert_eq!(export.status, 200, "{}", export.text);
        let evaluation = &export.json()["ai_evaluations"][0];
        assert_eq!(evaluation["feature"], "talent.search", "{}", export.text);
        assert_eq!(evaluation["weights"]["talent_search"], settings);
        assert!(!export.text.contains("canaryword"));
        assert!(!export.text.contains("max_years"));
    }
}

#[tokio::test]
async fn an_unset_contact_key_is_null_and_not_masked() {
    let (app, acme) = pool_of(1).await;
    let mut tx = app.pool.begin().await.expect("begin");
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .expect("system access");
    sqlx::query(
        "UPDATE candidates SET email = NULL, linkedin_url = 'https://www.linkedin.com/in/ana'",
    )
    .execute(&mut *tx)
    .await
    .expect("a LinkedIn URL only");
    tx.commit().await.expect("commit");

    let response = search(
        &app,
        &acme,
        &acme.owner_token,
        json!({ "semantic_text": "engineer", "filter": {} }),
    )
    .await;

    assert_eq!(response.status, 200, "{}", response.text);
    let candidate = &response.json()["items"][0]["candidate"];
    assert_eq!(candidate["email"], Value::Null);
    assert_eq!(candidate["phone"], Value::Null);
    assert_eq!(candidate["linkedin_url"], "https://www.linkedin.com/in/ana");
    assert_eq!(candidate["masked_fields"], json!([]));
    assert!(candidate.get("tax_id").is_none());
}

/// Hides every contact field and where a person lives.
#[derive(Debug)]
struct HidesContact;

impl PiiMasker for HidesContact {
    fn mask(
        &self,
        _viewer: Viewer<'_>,
        _business_unit: BusinessUnitId,
        field: PiiField,
        value: &str,
    ) -> FieldView {
        match field {
            PiiField::FullName => FieldView::Visible(value.to_owned()),
            _ => FieldView::Masked,
        }
    }
}

#[tokio::test]
async fn a_restricted_viewer_gets_no_contact_no_skills_and_no_distance() {
    let (app, acme) = pool_of(1).await;
    let mut tx = app.pool.begin().await.expect("begin");
    system_access(&mut tx).await;
    sqlx::query("UPDATE candidates SET linkedin_url = 'https://www.linkedin.com/in/ana'")
        .execute(&mut *tx)
        .await
        .expect("a profile URL");
    sqlx::query(
        "UPDATE talent_profiles SET country_code = 'US', latitude = 37.78, longitude = -122.41,
             location_source = 'candidate'",
    )
    .execute(&mut *tx)
    .await
    .expect("a place");
    tx.commit().await.expect("commit");
    let router = app.router_with_masker(Arc::new(HidesContact));

    let response = search_on(&router, &acme, placed_body()).await;

    assert_eq!(response.status, 200, "{}", response.text);
    let item = &response.json()["items"][0];
    assert_eq!(item["candidate"]["email"], Value::Null);
    assert_eq!(item["candidate"]["linkedin_url"], Value::Null);
    assert_eq!(item["candidate"]["phone"], Value::Null);
    assert_eq!(
        item["candidate"]["masked_fields"],
        json!(["email", "phone", "linkedin_url"])
    );
    let justification = &item["justification"];
    for member in ["matched_skills", "distance", "preferences"] {
        assert_eq!(justification[member], Value::Null, "{member}");
    }
    assert_eq!(
        justification["masked_fields"],
        json!(["matched_skills", "distance", "preferences"])
    );
    assert!(!response.text.contains("linkedin.com") && !response.text.contains("@acme.test"));
}

/// Hides one field and nothing else.
#[derive(Debug)]
struct Hides(PiiField);

impl PiiMasker for Hides {
    fn mask(
        &self,
        _viewer: Viewer<'_>,
        _business_unit: BusinessUnitId,
        field: PiiField,
        value: &str,
    ) -> FieldView {
        if field == self.0 {
            FieldView::Masked
        } else {
            FieldView::Visible(value.to_owned())
        }
    }
}

#[tokio::test]
async fn preferences_follow_their_own_field_and_skills_and_distance_the_address() {
    let (app, acme) = pool_of(1).await;
    let mut tx = app.pool.begin().await.expect("begin");
    system_access(&mut tx).await;
    sqlx::query(
        "UPDATE talent_profiles SET country_code = 'US', latitude = 37.78, longitude = -122.41,
             location_source = 'candidate'",
    )
    .execute(&mut *tx)
    .await
    .expect("a place");
    tx.commit().await.expect("commit");

    for (field, withheld) in [
        (PiiField::JobPreferences, vec!["preferences"]),
        (PiiField::PostalAddress, vec!["matched_skills", "distance"]),
    ] {
        let router = app.router_with_masker(Arc::new(Hides(field)));

        let response = search_on(&router, &acme, placed_body()).await;

        assert_eq!(response.status, 200, "{}", response.text);
        let justification = &response.json()["items"][0]["justification"];
        for member in ["matched_skills", "distance", "preferences"] {
            assert_eq!(
                justification[member].is_null(),
                withheld.contains(&member),
                "{field:?} {member}: {justification}"
            );
        }
        assert_eq!(justification["masked_fields"], json!(withheld), "{field:?}");
    }
}

fn placed_body() -> Value {
    json!({
        "semantic_text": "",
        "filter": {
            "location": { "country_code": "US", "postal_code": "94103", "radius": 10 },
        },
    })
}

async fn search_on(router: &Router, acme: &Org, body: Value) -> TestResponse {
    let uri = format!(
        "/v1/business-units/{}/talent-pool/search",
        acme.unit.as_uuid()
    );
    call(router, "POST", &uri, &acme.owner_token, Some(body)).await
}

async fn system_access(tx: &mut Transaction<'_, Postgres>) {
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut **tx)
        .await
        .expect("system access");
}

/// The AI audit rows and the `talent_pool.searched` rows.
async fn written(app: &AuthApp) -> (i64, i64) {
    let mut tx = app.pool.begin().await.expect("begin");
    system_access(&mut tx).await;
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM ai_scoring_audit_logs),
                (SELECT count(*) FROM audit_logs WHERE action = 'talent_pool.searched')",
    )
    .fetch_one(&mut *tx)
    .await
    .expect("counts")
}

#[tokio::test]
async fn a_busy_audit_chain_is_a_retryable_503_that_writes_nothing() {
    let (app, acme) = pool_of(1).await;
    let body = json!({ "semantic_text": "engineer", "filter": {} });
    let first = search(&app, &acme, &acme.owner_token, body.clone()).await;
    assert_eq!(first.status, 200, "{}", first.text);
    let mut holder = app.pool.begin().await.expect("begin");
    system_access(&mut holder).await;
    sqlx::query("SELECT 1 FROM ai_audit_chain_heads FOR UPDATE")
        .execute(&mut *holder)
        .await
        .expect("the chain head");

    let response = search(&app, &acme, &acme.owner_token, body).await;

    assert_problem(&response, 503, "service-unavailable");
    assert!(response.headers.contains_key("retry-after"));
    holder.rollback().await.expect("release");
    assert_eq!(written(&app).await, (1, 1));
}

/// Waits until `count` backends of this database wait for a lock.
async fn lock_waiters(app: &AuthApp, count: i64) {
    loop {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity
             WHERE datname = current_database() AND wait_event_type = 'Lock'",
        )
        .fetch_one(&app.pool)
        .await
        .expect("activity");
        if waiting == count {
            return;
        }
        tokio::task::yield_now().await;
    }
}

/// A transaction that holds a candidate's row, so the guard of a page waits for it.
async fn hold(pool: PgPool, candidate: Uuid) -> Transaction<'static, Postgres> {
    let mut tx = pool.begin().await.expect("begin");
    system_access(&mut tx).await;
    sqlx::query("SELECT 1 FROM candidates WHERE id = $1 FOR NO KEY UPDATE")
        .bind(candidate)
        .execute(&mut *tx)
        .await
        .expect("a lock");
    tx
}

async fn withdraw(mut tx: Transaction<'static, Postgres>, candidate: Uuid) {
    sqlx::query(
        "INSERT INTO privacy_consents
         SELECT (jsonb_populate_record(g, jsonb_build_object('id', gen_random_uuid(),
             'action', 'withdrawn', 'expires_at', NULL,
             'occurred_at', g.occurred_at + interval '1 second'))).*
         FROM privacy_consents g WHERE g.candidate_id = $1 AND g.purpose = 'ai_scoring'",
    )
    .bind(candidate)
    .execute(&mut *tx)
    .await
    .expect("a withdrawal");
    tx.commit().await.expect("release");
}

#[tokio::test]
async fn three_dropped_attempts_show_nothing_and_keep_the_cursor() {
    let (app, acme) = pool_of(5).await;
    let body = json!({ "semantic_text": "", "filter": { "experience": { "max_years": 40 } } });
    let mut first_body = body.clone();
    first_body["limit"] = json!(1);
    let first = search(&app, &acme, &acme.owner_token, first_body).await;
    let cursor = first.json()["next_cursor"].clone();
    let shown = first.json()["items"][0]["candidate"]["id"].clone();
    let mut second_body = body;
    second_body["cursor"] = cursor;
    let mut tx = app.pool.begin().await.expect("begin");
    system_access(&mut tx).await;
    // The guard locks in ascending order, so each attempt reaches the next of these in turn.
    let ids: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM candidates WHERE id::text <> $1 ORDER BY id DESC")
            .bind(shown.as_str().expect("an id"))
            .fetch_all(&mut *tx)
            .await
            .expect("the others");
    drop(tx);

    let mut held = hold(app.pool.clone(), ids[0]).await;
    let release = async {
        for attempt in 0..3 {
            lock_waiters(&app, 1).await;
            if attempt == 2 {
                withdraw(held, ids[attempt]).await;
                break;
            }
            let next = tokio::spawn(hold(app.pool.clone(), ids[attempt + 1]));
            lock_waiters(&app, 2).await;
            withdraw(held, ids[attempt]).await;
            held = next.await.expect("the next lock");
        }
    };

    let (response, ()) = tokio::join!(
        search(&app, &acme, &acme.owner_token, second_body.clone()),
        release
    );

    assert_problem(&response, 503, "service-unavailable");
    assert_eq!(response.headers["retry-after"], "1");
    for id in &ids {
        assert!(!response.text.contains(&id.to_string()));
    }
    assert!(!response.text.contains("rrf"));
    assert_eq!(written(&app).await, (1, 1));
    let retried = search(&app, &acme, &acme.owner_token, second_body).await;
    assert_eq!(retried.status, 200, "{}", retried.text);
    assert_eq!(retried.json()["items"][0]["candidate"]["id"], json!(ids[3]));
}

#[tokio::test]
async fn a_page_beside_a_bulk_move_does_not_deadlock() {
    let (app, acme) = pool_of(2).await;
    let mut tx = app.pool.begin().await.expect("begin");
    system_access(&mut tx).await;
    let ids: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM candidates ORDER BY id")
        .fetch_all(&mut *tx)
        .await
        .expect("the candidates");
    drop(tx);
    // As a bulk move does (ADR 0008 section 3): `FOR UPDATE`, ascending.
    let mut mover = app.pool.begin().await.expect("begin");
    system_access(&mut mover).await;
    let lock = "SELECT 1 FROM candidates WHERE id = $1 FOR UPDATE";
    sqlx::query(lock)
        .bind(ids[0])
        .execute(&mut *mover)
        .await
        .expect("the lower");
    let advance = async {
        lock_waiters(&app, 1).await;
        sqlx::query(lock)
            .bind(ids[1])
            .execute(&mut *mover)
            .await
            .expect("the higher, with no deadlock");
        mover.commit().await.expect("commit");
    };

    let (response, ()) = tokio::join!(
        search(
            &app,
            &acme,
            &acme.owner_token,
            json!({ "semantic_text": "engineer", "filter": {} })
        ),
        advance
    );

    assert_eq!(response.status, 200, "{}", response.text);
    assert_eq!(response.json()["total"], 2);
}

/// Two candidates of the pool: one whose resume states "female" and "male" and lists both as
/// skills, and one who states neither.
async fn pool_that_states_sex() -> (AuthApp, Org) {
    let (app, acme) = pool_of(0).await;
    let world = World::attach(
        app.pool.clone(),
        acme.id,
        acme.unit,
        acme.owner,
        start_time(),
    );
    world
        .profile(Profile {
            words: "rust engineer female male",
            months: 24,
            skill_keys: &["rust", "female", "male"],
            parsed: r#"{"version":1,"positions":[],"languages":[],"skills":[{"name":"Rust"},
                {"name":"female"},{"name":"male"}]}"#,
            ..Profile::default()
        })
        .await;
    world
        .profile(Profile {
            words: "rust engineer",
            months: 36,
            skill_keys: &["rust"],
            parsed: r#"{"version":1,"positions":[],"languages":[],"skills":[{"name":"Rust"}]}"#,
            ..Profile::default()
        })
        .await;
    (app, acme)
}

#[tokio::test]
async fn the_plural_of_a_word_for_sex_neither_ranks_nor_filters() {
    let (app, acme) = pool_that_states_sex().await;
    let ask = async |body: Value| {
        let response = search(&app, &acme, &acme.owner_token, body).await;
        assert_eq!(response.status, 200, "{}", response.text);
        response.json()
    };
    let without = ask(chips("engineer", &[])).await;
    assert_eq!(without["total"], 2);

    for word in ["females", "males"] {
        for body in [
            chips(&format!("{word} engineer"), &[]),
            chips("engineer", &[word]),
        ] {
            let with = ask(body).await;

            assert_eq!(with["total"], without["total"], "{word}");
            assert_eq!(with["items"], without["items"], "{word}");
            assert_eq!(protected(&with["findings"]).len(), 1, "{word}");
        }
    }

    let alone = search(&app, &acme, &acme.owner_token, chips("females", &[])).await;
    assert_eq!(alone.status, 422, "{}", alone.text);
    let error = &alone.json()["errors"][0];
    assert_eq!(error["code"], "talent_search.query_blocked");
    assert_eq!(error["rule_id"], "talent_search.protected_term");
}

/// Stemming gives some unlisted forms the lexemes of listed words, so PostgreSQL is asked.
#[tokio::test]
async fn no_form_that_stems_like_a_listed_word_is_left_in_a_text() {
    let (app, _) = pool_of(0).await;
    let listed: Vec<&str> =
        include_str!("../../ats-core/src/country_packs/generic/protected_search_terms.tsv")
            .lines()
            .filter_map(|line| {
                line.strip_prefix("sex\t")
                    .or_else(|| line.strip_prefix("age\t"))
            })
            .collect();

    for word in [
        "males",
        "females",
        "mens",
        "womens",
        "masculine",
        "feminine",
        "younger",
    ] {
        let left = without_protected_terms(word);
        for language in ["english", "portuguese"] {
            let shares: bool = sqlx::query_scalar(
                "SELECT tsvector_to_array(to_tsvector($1::regconfig, $2))
                     && tsvector_to_array(to_tsvector($1::regconfig, $3))",
            )
            .bind(language)
            .bind(&left)
            .bind(listed.join(" "))
            .fetch_one(&app.pool)
            .await
            .expect("lexemes");
            assert!(!shares, "{language}: {word}");
        }
    }
}

#[tokio::test]
async fn a_word_for_sex_or_age_does_not_search() {
    let (app, acme) = pool_of(1).await;

    let ignored = search(
        &app,
        &acme,
        &acme.owner_token,
        json!({ "semantic_text": "engineer male", "filter": {} }),
    )
    .await;

    assert_eq!(ignored.status, 200, "{}", ignored.text);
    let finding = ignored.json()["findings"][0].clone();
    assert_eq!(finding["code"], "talent_search.protected_term");
    assert_eq!(finding["category"], "sex_or_gender");
    assert_eq!(finding["pointer"], "/semantic_text");
    assert_eq!(finding["excerpt"], "male");

    let alone = search(
        &app,
        &acme,
        &acme.owner_token,
        json!({ "semantic_text": "mulheres, 2019", "filter": {} }),
    )
    .await;

    assert_eq!(alone.status, 422, "{}", alone.text);
    assert_eq!(
        alone.json()["errors"][0]["code"],
        "talent_search.query_blocked"
    );
}

/// Three candidates of the pool who list Rust, "female", "female nurse" and "women's health"
/// only where `nurse` says so.
async fn pool_with_skills() -> (AuthApp, Org) {
    let (app, acme) = pool_of(0).await;
    let world = World::attach(
        app.pool.clone(),
        acme.id,
        acme.unit,
        acme.owner,
        start_time(),
    );
    for (months, nurse) in [(24, false), (36, false), (48, true)] {
        let (skill_keys, parsed): (&[&str], _) = if nurse {
            (
                &["rust", "female", "female nurse", "women's health"],
                r#"{"version":1,"positions":[],"languages":[],"skills":[{"name":"Rust"},
                    {"name":"female"},{"name":"female nurse"},{"name":"women's health"}]}"#,
            )
        } else {
            (
                &["rust"],
                r#"{"version":1,"positions":[],"languages":[],"skills":[{"name":"Rust"}]}"#,
            )
        };
        world
            .profile(Profile {
                words: "rust engineer",
                months,
                skill_keys,
                parsed,
                ..Profile::default()
            })
            .await;
    }
    (app, acme)
}

fn chips(semantic_text: &str, names: &[&str]) -> Value {
    let skills: Vec<Value> = names.iter().map(|name| json!({ "name": name })).collect();
    json!({ "semantic_text": semantic_text, "filter": { "skills": skills } })
}

/// The pointer and excerpt of each finding of a word for sex or age.
fn protected(findings: &Value) -> Vec<(String, String)> {
    findings
        .as_array()
        .expect("findings")
        .iter()
        .filter(|finding| finding["code"] == "talent_search.protected_term")
        .map(|finding| {
            let text = |name: &str| finding[name].as_str().expect("text").to_owned();
            (text("pointer"), text("excerpt"))
        })
        .collect()
}

#[tokio::test]
async fn a_chip_of_only_words_for_sex_or_age_does_not_filter() {
    let (app, acme) = pool_with_skills().await;
    let ask = async |body: Value| {
        let response = search(&app, &acme, &acme.owner_token, body).await;
        assert_eq!(response.status, 200, "{}", response.text);
        response.json()
    };
    let without = ask(chips("engineer", &["Rust"])).await;
    assert_eq!(without["total"], 3);

    for chip in ["female", "mulheres", "young female"] {
        let with = ask(chips("engineer", &[chip, "Rust"])).await;

        assert_eq!(with["total"], without["total"], "{chip}");
        assert_eq!(with["items"], without["items"], "{chip}");
        let found = protected(&with["findings"]);
        assert!(!found.is_empty(), "{chip}");
        assert!(
            found
                .iter()
                .all(|(pointer, _)| pointer == "/filter/skills/0/name"),
            "{found:?}"
        );
    }

    let second = ask(chips("", &["Rust", "female"])).await;
    assert_eq!(second["total"], 3);
    assert_eq!(
        protected(&second["findings"]),
        [("/filter/skills/1/name".to_owned(), "female".to_owned())]
    );

    for chip in [
        "female 30",
        "female30",
        "30 female",
        "female 3",
        "young, 25-30",
        "mulheres 2024",
        "fem\u{B}ale",
        "fem\u{C}ale",
        "fem\u{85}ale",
    ] {
        let with = ask(chips("engineer", &["Rust", chip])).await;

        assert_eq!(with["total"], without["total"], "{chip:?}");
        assert_eq!(with["items"], without["items"], "{chip:?}");
        let found = protected(&with["findings"]);
        assert!(!found.is_empty(), "{chip:?}");
        assert!(
            found.iter().all(|(pointer, excerpt)| {
                pointer == "/filter/skills/1/name" && chip.contains(excerpt.as_str())
            }),
            "{found:?}"
        );
    }

    for kept in [
        "female nurse",
        "female nurse 30",
        "women's health",
        "women's health 24",
    ] {
        let filtered = ask(chips("engineer", &[kept])).await;
        assert_eq!(filtered["total"], 1, "{kept}");
    }

    let logs = call(
        &app.router,
        "GET",
        "/v1/ai-audit-logs?limit=100",
        &acme.owner_token,
        None,
    )
    .await;
    assert_eq!(logs.status, 200, "{}", logs.text);
    assert!(!logs.text.contains("\"female\""), "{}", logs.text);
}

#[tokio::test]
async fn a_search_of_only_such_chips_is_refused_and_writes_nothing() {
    let (app, acme) = pool_of(1).await;
    let before = written(&app).await;

    for (text, names, pointers) in [
        ("", &["female"][..], &["/filter/skills/0/name"][..]),
        (
            "mulheres, 2019",
            &["female", "young male"][..],
            &[
                "/semantic_text",
                "/filter/skills/0/name",
                "/filter/skills/1/name",
                "/filter/skills/1/name",
            ][..],
        ),
        ("", &["female 3"][..], &["/filter/skills/0/name"][..]),
        ("", &["female30"][..], &["/filter/skills/0/name"][..]),
        ("", &["fem\u{B}ale"][..], &["/filter/skills/0/name"][..]),
    ] {
        let response = search(&app, &acme, &acme.owner_token, chips(text, names)).await;

        assert_eq!(response.status, 422, "{}", response.text);
        let body = response.json();
        let errors = body["errors"].as_array().expect("errors");
        let found: Vec<&str> = errors
            .iter()
            .map(|error| {
                assert_eq!(error["code"], "talent_search.query_blocked");
                assert_eq!(error["rule_id"], "talent_search.protected_term");
                assert!(error["start"].is_u64() && error["end"].is_u64(), "{error}");
                error["pointer"].as_str().expect("a pointer")
            })
            .collect();
        assert_eq!(found, pointers, "{}", response.text);
    }

    // A refusal on a chip after a dropped one keeps the submitted index.
    let refused = chips("engineer", &["female", "male candidates only"]);
    let response = search(&app, &acme, &acme.owner_token, refused).await;
    assert_eq!(response.status, 422, "{}", response.text);
    assert_eq!(
        response.json()["errors"][0]["pointer"],
        "/filter/skills/1/name"
    );
    assert_eq!(written(&app).await, before);
}

#[tokio::test]
async fn the_next_page_of_a_search_with_a_dropped_chip_opens() {
    let (app, acme) = pool_of(2).await;
    let mut body = chips("engineer", &["female"]);
    body["limit"] = json!(1);
    let first = search(&app, &acme, &acme.owner_token, body.clone()).await;
    assert_eq!(first.status, 200, "{}", first.text);
    body["cursor"] = first.json()["next_cursor"].clone();

    let next = search(&app, &acme, &acme.owner_token, body).await;

    assert_eq!(next.status, 200, "{}", next.text);
    assert_eq!(next.json()["items"][0]["rank"], 2, "{}", next.text);
}

/// Two candidates of the pool, `stated` given `pay` through the API, and the IDs a search with a
/// yearly USD ceiling returns.
async fn found_under_a_usd_ceiling(pay: Value) -> (Uuid, Uuid, Vec<Value>) {
    let (app, acme) = pool_of(0).await;
    let world = World::attach(
        app.pool.clone(),
        acme.id,
        acme.unit,
        acme.owner,
        start_time(),
    );
    let stated = world.profile(Profile::default()).await.as_uuid();
    let unstated = world.profile(Profile::default()).await.as_uuid();
    let uri = format!(
        "/v1/business-units/{}/candidates/{stated}",
        acme.unit.as_uuid()
    );
    let changed = call(
        &app.router,
        "PATCH",
        &uri,
        &acme.owner_token,
        Some(json!({ "job_preferences": { "desired_pay": pay, "contract_types": [] } })),
    )
    .await;
    assert_eq!(changed.status, 200, "{}", changed.text);

    let response = search(
        &app,
        &acme,
        &acme.owner_token,
        json!({
            "semantic_text": "engineer",
            "filter": {
                "compensation": { "max_cents": 10_000_000, "currency": "USD", "period": "year" },
            },
        }),
    )
    .await;

    assert_eq!(response.status, 200, "{}", response.text);
    let items = response.json()["items"].as_array().expect("items").clone();
    (stated, unstated, items)
}

#[tokio::test]
async fn a_stated_pay_in_another_currency_fails_the_compensation_filter() {
    let (stated, unstated, items) =
        found_under_a_usd_ceiling(json!({ "min_cents": 100, "currency": "EUR", "period": "year" }))
            .await;

    let ids: Vec<&Value> = items.iter().map(|item| &item["candidate"]["id"]).collect();
    assert_eq!(ids, [&json!(unstated)], "{stated} states EUR");
}

#[tokio::test]
async fn an_unstated_pay_passes_the_compensation_filter() {
    let (stated, unstated, items) = found_under_a_usd_ceiling(
        json!({ "min_cents": 9_000_000, "currency": "USD", "period": "year" }),
    )
    .await;

    let pay_of = |id: Uuid| {
        items
            .iter()
            .find(|item| item["candidate"]["id"] == json!(id))
            .map(|item| item["justification"]["preferences"]["pay"].clone())
    };
    assert_eq!(pay_of(stated), Some(json!("match")));
    assert_eq!(pay_of(unstated), Some(json!("not_stated")));
}
