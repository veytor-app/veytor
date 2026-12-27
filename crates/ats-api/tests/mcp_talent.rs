//! MCP spec §9 S3 items 1 and 6: `ats_search_talent_pool` is the REST talent pool search,
//! run as the key's user, and reaches no other organization.

mod common;
#[path = "../../ats-core/tests/talent_world/mod.rs"]
mod talent_world;

use std::sync::Arc;

use ats_core::auth::OrgRole;
use ats_core::auth::password::PasswordHasher;
use ats_core::auth::permissions::BusinessUnitRole;
use ats_core::country_packs::Purpose;
use ats_core::extensions::pii::{FieldView, PiiField, PiiMasker, Viewer};
use ats_core::ids::{BusinessUnitId, CandidateId, OrganizationId};
use ats_core::privacy::consents::ConsentAction;
use ats_core::testing;
use proptest::prelude::*;
use proptest::test_runner::{Config, TestRunner};
use serde_json::{Value, json};
use uuid::Uuid;

use common::mcp::{PASSWORD, message, new_key, tool, with_session};
use common::{AuthApp, TestResponse, call, session_for, start_time};
use talent_world::{Profile, World};

const SEARCH: &str = "ats_search_talent_pool";

struct Org {
    id: OrganizationId,
    unit: BusinessUnitId,
    session: String,
    key: String,
    candidates: Vec<CandidateId>,
}

impl Org {
    fn world(&self, app: &AuthApp) -> World {
        let owner = ats_core::ids::UserId::new();
        World::attach(app.pool.clone(), self.id, self.unit, owner, start_time())
    }

    async fn rest(&self, app: &AuthApp, token: &str, body: &Value) -> TestResponse {
        let uri = format!("/v1/business-units/{}/talent-pool/search", self.unit);
        call(&app.router, "POST", &uri, token, Some(body.clone())).await
    }

    fn arguments(&self, mut search: Value) -> Value {
        search["business_unit_id"] = json!(self.unit.as_uuid());
        search
    }

    async fn search(&self, app: &AuthApp, search: Value) -> Value {
        tool(app, &self.key, SEARCH, self.arguments(search)).await
    }
}

/// An organization whose unit holds `count` candidates in the talent pool.
async fn org(app: &AuthApp, slug: &str, count: usize) -> Org {
    let (id, unit) = testing::create_organization(&app.pool, slug).await;
    let hash = app.passwords.hash(PASSWORD).unwrap();
    let email = format!("owner@{slug}.example");
    let owner = testing::insert_user(&app.pool, id, &email, OrgRole::Owner, Some(&hash)).await;
    let session = session_for(&app.pool, id, owner).await;
    let (_, key) = new_key(app, &session).await;
    let world = World::attach(app.pool.clone(), id, unit, owner, start_time());
    let mut candidates = Vec::new();
    for months in 0..count {
        let profile = Profile {
            words: "rust engineer",
            months: 24 + i32::try_from(months).expect("small"),
            ..Profile::default()
        };
        candidates.push(world.profile(profile).await);
    }
    Org {
        id,
        unit,
        session,
        key,
        candidates,
    }
}

async fn searches_recorded(app: &AuthApp) -> Vec<Value> {
    testing::snapshot(&app.pool, "audit_logs")
        .await
        .iter()
        .filter(|row| row.contains("\"talent_pool.searched\""))
        .map(|row| serde_json::from_str(row).unwrap())
        .collect()
}

/// A result without its cursor, which is sealed for the caller that got it.
fn page(mut result: Value) -> Value {
    result.as_object_mut().unwrap().remove("next_cursor");
    result
}

#[tokio::test]
async fn the_tool_answers_what_the_rest_search_answers() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme-search", 3).await;
    let search = json!({
        "semantic_text": "engineer",
        "filter": { "experience": { "max_years": 40 } },
        "limit": 2,
    });
    let rest = acme.rest(&app, &acme.session, &search).await;
    assert_eq!(rest.status, 200, "{}", rest.text);

    let result = acme.search(&app, search.clone()).await;

    assert_eq!(result["isError"], false, "{result}");
    let first = result["structuredContent"].clone();
    assert_eq!(page(first.clone()), page(rest.json()));
    assert_eq!(first["total"], 3);
    let rows = searches_recorded(&app).await;
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert!(
        rows.iter().any(|row| row["actor"]["via"] == "mcp"),
        "{rows:?}"
    );

    let mut next = search;
    next["cursor"] = first["next_cursor"].clone();
    let result = acme.search(&app, next).await;
    assert_eq!(
        result["structuredContent"]["items"][0]["rank"], 3,
        "{result}"
    );
}

#[tokio::test]
async fn the_tool_drops_a_chip_of_only_words_for_sex_or_age() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme-chips", 2).await;
    let search = json!({
        "semantic_text": "engineer",
        "filter": { "skills": [{ "name": "female 30" }] },
    });
    let rest = acme.rest(&app, &acme.session, &search).await;
    assert_eq!(rest.status, 200, "{}", rest.text);

    let result = acme.search(&app, search).await;

    assert_eq!(result["isError"], false, "{result}");
    let found = &result["structuredContent"];
    assert_eq!(page(found.clone()), page(rest.json()));
    assert_eq!(found["total"], 2, "{result}");
    assert_eq!(found["findings"][0]["pointer"], "/filter/skills/0/name");
}

#[tokio::test]
async fn the_text_and_the_filter_may_each_be_left_out() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme-optional", 2).await;

    for search in [
        json!({ "semantic_text": "engineer" }),
        json!({ "filter": { "experience": { "min_years": 1 } } }),
    ] {
        let result = acme.search(&app, search.clone()).await;
        assert_eq!(result["isError"], false, "{search} {result}");
        assert_eq!(result["structuredContent"]["total"], 2, "{search} {result}");
    }
}

#[tokio::test]
async fn a_candidate_who_withdrew_is_not_found() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme-withdrawn", 2).await;
    let withdrawn = acme.candidates[0];
    acme.world(&app)
        .consent(withdrawn, Purpose::TalentPool, ConsentAction::Withdrawn)
        .await;

    let result = acme
        .search(&app, json!({ "semantic_text": "engineer" }))
        .await;

    assert_eq!(result["structuredContent"]["total"], 1, "{result}");
    assert!(
        !result
            .to_string()
            .contains(&withdrawn.as_uuid().to_string())
    );
}

#[tokio::test]
async fn the_tool_refuses_what_the_rest_search_refuses() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme-refused", 1).await;

    for (search, status, code) in [
        (json!({}), 422, "talent_search.empty_query"),
        (
            json!({ "semantic_text": "male only" }),
            422,
            "talent_search.query_blocked",
        ),
        (
            json!({ "semantic_text": "engineer", "cursor": "forged" }),
            400,
            "",
        ),
    ] {
        let result = acme.search(&app, search.clone()).await;
        assert_eq!(result["isError"], true, "{search} {result}");
        let problem = &result["structuredContent"];
        assert_eq!(problem["status"], status, "{search} {result}");
        if !code.is_empty() {
            assert_eq!(problem["errors"][0]["code"], code, "{search} {result}");
        }
    }

    let user = testing::insert_user(
        &app.pool,
        acme.id,
        "interviewer@acme.test",
        OrgRole::Member,
        Some(&app.passwords.hash(PASSWORD).unwrap()),
    )
    .await;
    testing::insert_membership(
        &app.pool,
        acme.id,
        user,
        acme.unit,
        BusinessUnitRole::Interviewer,
    )
    .await;
    let token = session_for(&app.pool, acme.id, user).await;
    let body = message(
        "tools/call",
        json!({
            "name": SEARCH,
            "arguments": acme.arguments(json!({ "semantic_text": "engineer" })),
        }),
    );
    let answer = with_session(&app, &token, &body).await.json();
    assert_eq!(
        answer["result"]["structuredContent"]["status"], 403,
        "{answer}"
    );
    assert_eq!(searches_recorded(&app).await.len(), 0);
}

#[tokio::test]
async fn the_tool_and_the_rest_search_share_one_rate_limit() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme-limited", 0).await;
    let search = json!({ "semantic_text": "engineer", "filter": {} });
    for _ in 0..59 {
        let response = acme.rest(&app, &acme.session, &search).await;
        assert_eq!(response.status, 200, "{}", response.text);
    }

    let sixtieth = acme.search(&app, search.clone()).await;
    let refused = acme.search(&app, search.clone()).await;
    let rest = acme.rest(&app, &acme.session, &search).await;

    assert_eq!(sixtieth["isError"], false, "{sixtieth}");
    assert_eq!(refused["structuredContent"]["status"], 429, "{refused}");
    assert_eq!(rest.status, 429, "{}", rest.text);
}

/// Shows the name of a candidate and nothing else.
#[derive(Debug)]
struct NameOnly;

impl PiiMasker for NameOnly {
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
async fn the_result_is_masked_as_rest_masks_it() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme-hidden", 1).await;
    let masked = app.router_with_masker(Arc::new(NameOnly));
    let search = json!({ "semantic_text": "engineer", "filter": {} });
    let uri = format!("/v1/business-units/{}/talent-pool/search", acme.unit);
    let rest = call(&masked, "POST", &uri, &acme.session, Some(search.clone()))
        .await
        .json();
    assert_eq!(rest["items"][0]["candidate"]["email"], Value::Null);

    let body = message(
        "tools/call",
        json!({ "name": SEARCH, "arguments": acme.arguments(search) }),
    );
    let cookie = format!("__Host-talvoro_session={}", acme.session);
    let request = common::mcp::request(
        &[
            ("cookie", &cookie),
            ("origin", common::ORIGIN),
            ("content-type", "application/json"),
        ],
        body.to_string(),
    );
    let answer = common::send(&masked, request).await.json();

    assert_eq!(
        page(answer["result"]["structuredContent"].clone()),
        page(rest),
        "{answer}"
    );
    assert!(!answer.to_string().contains("@acme.test"), "{answer}");
}

/// Item 6: a foreign unit, or a cursor of another organization, answers an error and writes no
/// row.
#[test]
fn the_search_tool_reaches_no_other_organization() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (app, acme, other, foreign_cursor) = runtime.block_on(async {
        let app = AuthApp::new().await;
        let acme = org(&app, "acme-walls", 1).await;
        let other = org(&app, "other-walls", 2).await;
        let found = other
            .search(&app, json!({ "semantic_text": "engineer", "limit": 1 }))
            .await;
        let cursor = found["structuredContent"]["next_cursor"]
            .as_str()
            .expect("a cursor")
            .to_owned();
        // The first call records the key's use.
        acme.search(&app, json!({ "semantic_text": "engineer" }))
            .await;
        (app, acme, other, cursor)
    });
    let rows = || {
        runtime.block_on(async {
            let mut all = testing::snapshot(&app.pool, "audit_logs").await;
            all.extend(testing::snapshot(&app.pool, "ai_scoring_audit_logs").await);
            all
        })
    };
    let before = rows();
    let mut runner = TestRunner::new(Config::with_cases(48));
    let unit = prop_oneof![
        Just(other.unit.as_uuid()),
        any::<u128>().prop_map(Uuid::from_u128),
        Just(acme.unit.as_uuid()),
    ];
    runner
        .run(&(unit, "[a-z]{1,8}", 1..50u32), |(unit, text, limit)| {
            let mut arguments = json!({
                "business_unit_id": unit,
                "semantic_text": text,
                "limit": limit,
            });
            // In the caller's own unit, only the other organization's cursor is foreign.
            let own = unit == acme.unit.as_uuid();
            if own {
                arguments["cursor"] = json!(foreign_cursor);
            }
            let result = runtime.block_on(tool(&app, &acme.key, SEARCH, arguments.clone()));
            let status = if own { 400 } else { 404 };
            prop_assert_eq!(
                &result["structuredContent"]["status"],
                status,
                "{} {}",
                arguments,
                result
            );
            Ok(())
        })
        .unwrap();
    assert_eq!(rows(), before);
}
