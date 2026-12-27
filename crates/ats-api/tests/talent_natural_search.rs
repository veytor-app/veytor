//! `POST …/talent-pool/natural-search` (talent pool search spec §7.3): what reaches the
//! provider, what the server does with its answer, and what a refused query leaves behind.

mod common;
#[path = "../../ats-core/tests/talent_world/mod.rs"]
mod talent_world;

use std::sync::Arc;

use ats_api::app::{AppState, AuthConfig, LayerConfig};
use ats_core::ai::{
    Clock, EnvCredentialResolver, FakeProvider, FakeStep, GatewaySettings, LlmGateway, PgUsageStore,
};
use ats_core::llm_credentials::{CredentialsFallback, DbCredentialResolver};
use ats_core::talent::jobs::TalentAi;
use ats_core::testing;
use axum::Router;
use common::team::{Org, assert_problem, error_codes, org};
use common::{AuthApp, TestResponse, call, start_time};
use serde_json::{Value, json};
use talent_world::{Profile, World};

/// An app, its organization, and a router whose provider the test reads and scripts.
struct Setup {
    app: AuthApp,
    acme: Org,
    fake: Arc<FakeProvider>,
    router: Router,
}

async fn setup(candidates: usize) -> Setup {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let world = World::attach(
        app.pool.clone(),
        acme.id,
        acme.unit,
        acme.owner,
        start_time(),
    );
    for _ in 0..candidates {
        world
            .profile(Profile {
                words: "rust engineer developer",
                skill_keys: &["rust"],
                ..Profile::default()
            })
            .await;
    }
    let fake = Arc::new(FakeProvider::new());
    ats_core::ai::fake::talent_search::register_fixtures(&fake);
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
        Arc::new(PgUsageStore::new(app.pool.clone())),
        app.clock.clone() as Arc<dyn Clock>,
    )
    .with_provider(fake.clone())
    .with_authorization_pool(app.pool.clone());
    let router = router(
        &app,
        Some(gateway.clone()),
        Some(TalentAi {
            gateway,
            credentials,
        }),
    );
    Setup {
        app,
        acme,
        fake,
        router,
    }
}

fn router(app: &AuthApp, gateway: Option<LlmGateway>, talent_ai: Option<TalentAi>) -> Router {
    let mut state = AppState::new(app.pool.clone(), testing::digest_keys())
        .with_clock(app.clock.clone())
        .with_auth(AuthConfig {
            public_origin: Some(common::ORIGIN.to_owned()),
            ..AuthConfig::default()
        });
    if let Some(gateway) = gateway {
        state = state.with_llm_gateway(gateway);
    }
    state.talent_ai = talent_ai;
    state.geocoder = Arc::new(ats_core::geo::FixturePostalGeocoder);
    ats_api::app::router(state, LayerConfig::default())
}

impl Setup {
    async fn post(&self, operation: &str, body: Value) -> TestResponse {
        let uri = format!(
            "/v1/business-units/{}/talent-pool/{operation}",
            self.acme.unit.as_uuid()
        );
        call(
            &self.router,
            "POST",
            &uri,
            &self.acme.owner_token,
            Some(body),
        )
        .await
    }

    async fn ask(&self, query: &str) -> TestResponse {
        self.post("natural-search", json!({ "query": query })).await
    }

    async fn answered(&self, query: &str) -> Value {
        let response = self.ask(query).await;
        assert_eq!(response.status, 200, "{query}: {}", response.text);
        response.json()
    }

    fn script(&self, answer: Value) {
        self.fake.script(FakeStep::Respond(answer.to_string()));
    }

    /// The `talent.search` AI audit rows.
    async fn audit_rows(&self) -> i64 {
        let mut tx = self.app.pool.begin().await.expect("begin");
        sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
            .execute(&mut *tx)
            .await
            .expect("system access");
        sqlx::query_scalar(
            "SELECT count(*) FROM ai_scoring_audit_logs WHERE feature = 'talent.search'",
        )
        .fetch_one(&mut *tx)
        .await
        .expect("count")
    }

    /// Everything the provider received to embed.
    fn embedded(&self) -> Vec<String> {
        self.fake
            .embed_requests()
            .iter()
            .flat_map(|request| request.inputs.clone())
            .collect()
    }
}

fn answer(semantic_text: &str, filter: Value) -> Value {
    json!({ "semantic_text": semantic_text, "filter": filter, "unparsed": [] })
}

fn codes_of(findings: &Value) -> Vec<&str> {
    findings
        .as_array()
        .expect("findings")
        .iter()
        .map(|finding| finding["code"].as_str().expect("a code"))
        .collect()
}

#[tokio::test]
async fn the_query_reaches_the_provider_only_as_delimited_untrusted_input() {
    let setup = setup(2).await;

    let body = setup.answered("rust canaryword developer").await;

    let requests = setup.fake.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].purpose, "talent_search.parse");
    assert!(!requests[0].instructions.contains("canaryword"));
    let content = &requests[0].content;
    assert!(content.starts_with("<untrusted-"), "{content}");
    assert!(
        content.contains(" label=\"recruiter_query\">\nrust canaryword developer\n</untrusted-"),
        "{content}"
    );
    assert_eq!(
        body["interpretation"]["semantic_text"],
        "rust canaryword developer"
    );
    assert_eq!(body["result"]["total"], 2);
    assert_eq!(setup.audit_rows().await, 2);
    let logs = call(
        &setup.router,
        "GET",
        "/v1/ai-audit-logs",
        &setup.acme.owner_token,
        None,
    )
    .await;
    assert_eq!(
        logs.json()["items"][0]["weights"]["talent_search"],
        json!({ "kind": "natural", "rrf_k": 60 }),
        "{}",
        logs.text
    );
}

#[tokio::test]
async fn an_answer_outside_the_schema_is_repaired_once_then_refused() {
    let setup = setup(1).await;
    let outside = json!({ "semantic_text": "", "filter": { "age": 30 }, "unparsed": [] });
    setup.script(outside.clone());
    setup.script(outside);

    let response = setup.ask("rust developer").await;

    assert_eq!(
        error_codes(&response),
        ["talent_search.translation_invalid"]
    );
    assert_eq!(setup.fake.requests().len(), 2);
    assert_eq!(setup.audit_rows().await, 0);
    assert!(setup.embedded().is_empty());
}

#[tokio::test]
async fn a_blocked_phrase_is_refused_before_and_after_the_translation() {
    let setup = setup(1).await;

    let before = setup.ask("developer, male only").await;

    assert_eq!(error_codes(&before)[0], "talent_search.query_blocked");
    assert_eq!(before.json()["errors"][0]["pointer"], "/query");
    assert!(setup.fake.requests().is_empty());

    let reduced = setup.ask("developer, christians 12 only").await;

    assert_eq!(error_codes(&reduced)[0], "talent_search.query_blocked");
    assert_eq!(reduced.json()["errors"][0]["pointer"], "/query");
    assert!(setup.fake.requests().is_empty());

    setup.script(answer("male candidates only", json!({})));
    let after = setup.ask("developer").await;

    assert_eq!(error_codes(&after)[0], "talent_search.query_blocked");
    assert_eq!(after.json()["errors"][0]["pointer"], "/semantic_text");
    assert!(setup.embedded().is_empty());
    assert_eq!(setup.audit_rows().await, 0);
}

#[tokio::test]
async fn a_warning_of_the_query_is_returned_with_the_result() {
    let setup = setup(0).await;
    setup.script(answer("developer", json!({})));

    let body = setup.answered("developer for a young team").await;

    assert_eq!(body["result"]["findings"][0]["pointer"], "/query", "{body}");
}

#[tokio::test]
async fn each_phrase_of_one_rule_is_warned_about_once() {
    let setup = setup(0).await;
    let youth = |body: &Value| -> Vec<(String, String)> {
        body["result"]["findings"]
            .as_array()
            .expect("findings")
            .iter()
            .filter(|finding| finding["rule_id"] == "generic.age.youth_preference")
            .map(|finding| {
                let text = |name: &str| finding[name].as_str().expect("a text").to_owned();
                (text("pointer"), text("excerpt"))
            })
            .collect()
    };
    let owned = |found: &[(&str, &str)]| -> Vec<(String, String)> {
        found
            .iter()
            .map(|(pointer, words)| ((*pointer).to_owned(), (*words).to_owned()))
            .collect()
    };

    // The translation keeps one of the two phrases, and repeats it.
    setup.script(answer("developer, young team", json!({})));
    let body = setup
        .answered("developer for a young team with young blood")
        .await;
    assert_eq!(
        youth(&body),
        owned(&[("/semantic_text", "young team"), ("/query", "young blood")]),
        "{body}"
    );

    // The query writes the repeated phrase with other spacing, capitals or hidden characters.
    for typed in [
        "young\nteam",
        "young  team",
        "Young Team",
        "young \u{200B} team",
    ] {
        setup.script(answer("developer, young team", json!({})));
        let body = setup.answered(&format!("developer for a {typed}")).await;
        assert_eq!(
            youth(&body),
            owned(&[("/semantic_text", "young team")]),
            "{typed:?}: {body}"
        );
    }

    // The translation keeps neither.
    setup.script(answer("developer", json!({})));
    let body = setup
        .answered("developer for a young team with young blood, a young team")
        .await;
    assert_eq!(
        youth(&body),
        owned(&[("/query", "young team"), ("/query", "young blood")]),
        "{body}"
    );
}

#[tokio::test]
async fn without_a_provider_the_search_is_not_configured() {
    let mut setup = setup(0).await;
    setup.router = router(&setup.app, None, None);

    let response = setup.ask("rust developer").await;

    assert_problem(&response, 409, "ai-not-configured");
}

#[tokio::test]
async fn a_key_in_the_query_never_reaches_the_provider() {
    let setup = setup(1).await;

    for query in [
        "jane.sample@example.test",
        "senior java developer, call +55 11 98765-4321",
        "profile linkedin.com/in/janeq-sample",
        "developer 529.982.247-25",
        "developer jane\u{200B}.sample@example.test",
        "call +55 11 98\u{AD}765-4321",
        "call +５５ １１ 98765-4321",
    ] {
        let response = setup.ask(query).await;

        assert_eq!(
            error_codes(&response)[0],
            "talent_search.query_holds_identity_key",
            "{query}"
        );
        assert_eq!(response.json()["errors"][0]["pointer"], "/query");
        // Whole numbers: a few digits also turn up in the response's random trace ID.
        for phone in ["987654321", "765-4321"] {
            assert!(!response.text.contains(phone), "{}", response.text);
        }
    }
    assert!(setup.fake.requests().is_empty());
    assert!(setup.embedded().is_empty());
    assert_eq!(setup.audit_rows().await, 0);
}

#[tokio::test]
async fn a_key_the_model_writes_is_refused_before_any_embedding() {
    let setup = setup(1).await;

    for written in [
        answer("call +55 11 98765-4321", json!({})),
        answer("", json!({ "skills": [{ "name": "+55 11 98765-4321" }] })),
    ] {
        setup.script(written);

        let response = setup.ask("developer").await;

        assert_eq!(
            error_codes(&response),
            ["talent_search.query_holds_identity_key"]
        );
    }
    assert_eq!(setup.fake.requests().len(), 2);
    assert!(setup.embedded().is_empty());
}

#[tokio::test]
async fn numbers_are_held_back_from_the_provider_and_the_embedding() {
    let setup = setup(1).await;

    for (query, written) in [
        ("rust developer 4321", "rust developer 4321"),
        ("rust developer 1,5", "rust developer 1,5"),
    ] {
        setup.script(answer(written, json!({})));

        setup.answered(query).await;

        let sent = setup.fake.requests().pop().expect("a translation");
        assert!(
            sent.content.contains("rust developer ⟦n1⟧"),
            "{}",
            sent.content
        );
    }
    assert_eq!(setup.embedded(), ["rust developer"]);
}

#[tokio::test]
async fn references_and_repairs_reach_the_filter_and_the_notes() {
    let setup = setup(0).await;
    setup.script(json!({
        "semantic_text": "developer",
        "filter": {
            "experience": { "min_years": { "ref": "n1", "times": 1 } },
            "location": { "country_code": "US", "radius": { "ref": "n9", "times": 1 } },
            "compensation": {
                "max_amount": { "ref": "n2", "times": 1000 }, "currency": "USD", "period": "year"
            },
            "contract_types": ["nope"],
        },
        "unparsed": ["team of ⟦n3⟧"],
    }));

    let body = setup
        .answered("developer, at least 10 years, under $120k, team of 12")
        .await;

    let interpretation = &body["interpretation"];
    assert_eq!(interpretation["filter"]["experience"]["min_years"], 10);
    assert_eq!(
        interpretation["filter"]["compensation"]["max_cents"],
        12_000_000
    );
    assert_eq!(interpretation["unparsed"], json!(["team of 12"]));
    assert_eq!(
        interpretation["notes"],
        json!([
            { "code": "number_reference_unknown", "pointer": "/filter/location/radius" },
            { "code": "contract_type_unknown", "pointer": "/filter/contract_types/0" },
        ])
    );
}

#[tokio::test]
async fn a_demonym_is_warned_about_by_name_and_a_place_is_not() {
    let setup = setup(0).await;

    for (query, demonym) in [
        ("Brazilian backend engineers", "Brazilian"),
        ("engenheiros de backend brasileiros", "brasileiros"),
    ] {
        let body = setup.answered(query).await;

        let filter = &body["interpretation"]["filter"];
        assert_eq!(filter["location"]["country_code"], "BR", "{body}");
        let finding = &body["result"]["findings"][0];
        assert_eq!(finding["code"], "talent_search.country_without_place");
        assert_eq!(finding["source_text"], demonym);

        let reload = setup
            .post(
                "search",
                json!({
                    "semantic_text": body["interpretation"]["semantic_text"],
                    "filter": filter,
                }),
            )
            .await;
        assert_eq!(reload.status, 200, "{}", reload.text);
        let again = &reload.json()["findings"][0];
        assert_eq!(again["code"], "talent_search.country_without_place");
        assert_eq!(again["source_text"], Value::Null);
    }

    let placed = setup
        .answered("backend engineers within 30 km of 01310-100")
        .await;
    assert_eq!(
        placed["interpretation"]["filter"]["location"]["country_code"],
        "BR"
    );
    assert!(
        !codes_of(&placed["result"]["findings"]).contains(&"talent_search.country_without_place"),
        "{placed}"
    );
}

#[tokio::test]
async fn an_experience_cap_is_warned_about() {
    let setup = setup(0).await;

    let body = setup
        .answered("rust developers with at most 5 years of experience")
        .await;

    assert_eq!(
        codes_of(&body["result"]["findings"]),
        ["talent_search.experience_cap"]
    );
}

#[tokio::test]
async fn the_twenty_first_search_of_a_minute_is_rate_limited() {
    let setup = setup(0).await;
    for _ in 0..20 {
        setup.answered("rust developer").await;
    }

    let response = setup.ask("rust developer").await;

    assert_problem(&response, 429, "rate-limited");
    // The structured search counts in a window of its own.
    let structured = setup
        .post("search", json!({ "semantic_text": "rust", "filter": {} }))
        .await;
    assert_eq!(structured.status, 200, "{}", structured.text);
}

#[tokio::test]
async fn a_word_for_sex_or_age_is_ignored_and_the_recruiter_is_told() {
    let setup = setup(1).await;
    setup.script(answer("rust jovem", json!({})));

    let body = setup.answered("rust jovem").await;

    let findings = body["result"]["findings"].as_array().expect("findings");
    for pointer in ["/query", "/semantic_text"] {
        let finding = findings
            .iter()
            .find(|f| f["code"] == "talent_search.protected_term" && f["pointer"] == pointer)
            .unwrap_or_else(|| panic!("no finding on {pointer}: {body}"));
        assert_eq!(finding["category"], "age");
        assert_eq!(finding["severity"], "warn");
        assert_eq!(
            (&finding["start"], &finding["end"]),
            (&json!(5), &json!(10))
        );
    }
    assert_eq!(setup.embedded(), ["rust"]);
}

#[tokio::test]
async fn a_chip_of_only_such_words_is_dropped() {
    let setup = setup(1).await;
    setup.script(answer(
        "rust",
        json!({ "skills": [{ "name": "female" }, { "name": "rust" }] }),
    ));

    let body = setup.answered("female rust developer").await;

    assert_eq!(
        body["interpretation"]["filter"]["skills"],
        json!([{ "name": "rust" }])
    );
    assert_eq!(body["result"]["total"], 1, "{body}");
    assert!(
        codes_of(&body["result"]["findings"]).contains(&"talent_search.protected_term"),
        "{body}"
    );
}

#[tokio::test]
async fn a_chip_of_such_a_word_and_a_number_is_dropped() {
    let setup = setup(1).await;
    setup.script(answer(
        "rust",
        json!({ "skills": [{ "name": "female30" }, { "name": "rust" }] }),
    ));

    let body = setup.answered("female rust developer").await;

    assert_eq!(
        body["interpretation"]["filter"]["skills"],
        json!([{ "name": "rust" }])
    );
    assert_eq!(body["result"]["total"], 1, "{body}");
}

#[tokio::test]
async fn a_query_of_such_a_word_and_a_number_is_blocked() {
    for query in ["female 30", "female30"] {
        let setup = setup(1).await;
        setup.script(answer("", json!({ "skills": [{ "name": query }] })));

        let response = setup.ask(query).await;

        assert_eq!(
            error_codes(&response),
            ["talent_search.query_blocked"],
            "{query}"
        );
        let error = response.json()["errors"][0].clone();
        assert_eq!(error["pointer"], "/query", "{query}");
        assert_eq!(error["rule_id"], "talent_search.protected_term", "{query}");
        assert!(setup.embedded().is_empty(), "{query}");
        assert_eq!(setup.audit_rows().await, 0, "{query}");
    }
}

#[tokio::test]
async fn a_query_of_only_such_words_is_blocked() {
    let setup = setup(1).await;
    setup.script(answer("", json!({ "skills": [{ "name": "male" }] })));

    let response = setup.ask("male").await;

    assert_eq!(error_codes(&response), ["talent_search.query_blocked"]);
    let error = response.json()["errors"][0].clone();
    assert_eq!(error["pointer"], "/query");
    assert_eq!(error["rule_id"], "talent_search.protected_term");
    assert_eq!((&error["start"], &error["end"]), (&json!(0), &json!(4)));
    assert!(setup.embedded().is_empty());
    assert_eq!(setup.audit_rows().await, 0);
}
