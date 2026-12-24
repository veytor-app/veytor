//! `GET` and `PUT …/jobs/{job_id}/match-settings` and `GET …/jobs/{job_id}/ranking` (resume
//! matching spec §§6.6, 6.8, 7.5, 7.6). The scores behind a ranking are covered in `ats-core`.

mod common;

use ats_core::auth::OrgRole;
use ats_core::ids::BusinessUnitId;
use ats_core::testing;
use serde_json::{Value, json};

use common::{AuthApp, TestResponse, call};

struct Org {
    app: AuthApp,
    unit: BusinessUnitId,
    owner: String,
    job: String,
}

impl Org {
    async fn new(slug: &str) -> Self {
        let app = AuthApp::new().await;
        let (id, unit) = testing::create_organization(&app.pool, slug).await;
        let owner_id =
            testing::insert_user(&app.pool, id, "owner@example.com", OrgRole::Owner, None).await;
        let owner = common::session_for(&app.pool, id, owner_id).await;
        let response = call(
            &app.router,
            "POST",
            &format!("/v1/business-units/{unit}/jobs"),
            &owner,
            Some(json!({ "title": "Cook" })),
        )
        .await;
        assert_eq!(response.status, 201, "{}", response.text);
        let job = response.json()["id"].as_str().unwrap().to_owned();
        Self {
            app,
            unit,
            owner,
            job,
        }
    }

    async fn call(&self, method: &str, rest: &str, body: Option<Value>) -> TestResponse {
        let uri = format!("/v1/business-units/{}/jobs/{}/{rest}", self.unit, self.job);
        call(&self.app.router, method, &uri, &self.owner, body).await
    }

    async fn saves(&self) -> usize {
        testing::snapshot(&self.app.pool, "audit_logs")
            .await
            .iter()
            .filter(|row| row.contains("job.match_settings_updated"))
            .count()
    }
}

fn settings(overall: u8, recent: u8, seniority: u8, level: Value) -> Value {
    json!({
        "weights": { "overall_skill": overall, "recent_skill": recent, "seniority": seniority },
        "recency_window_months": 24,
        "seniority_level": level,
    })
}

#[tokio::test]
async fn settings_are_read_saved_and_recorded_once() {
    let org = Org::new("ms-a").await;
    let first = org.call("GET", "match-settings", None).await;
    assert_eq!(first.status, 200, "{}", first.text);
    let first = first.json();
    assert_eq!(first["weights"]["overall_skill"], 40);
    assert_eq!(first["recency_window_months"], 36);
    assert_eq!(first["seniority_level"], Value::Null);
    assert_eq!(first["similarity"]["floor"], 0.3);
    assert_eq!(first["seniority_levels"][3]["min_years"], 5);
    assert_eq!(first["candidate_explanation_visible"], false);

    let body = settings(50, 30, 20, json!("senior"));
    for _ in 0..2 {
        let saved = org.call("PUT", "match-settings", Some(body.clone())).await;
        assert_eq!(saved.status, 200, "{}", saved.text);
        assert_eq!(saved.json()["seniority_level"], "senior");
    }
    // The second save changes nothing, so it records nothing.
    assert_eq!(org.saves().await, 1);
    let read = org.call("GET", "match-settings", None).await;
    assert_eq!(read.json()["weights"]["recent_skill"], 30);
}

#[tokio::test]
async fn settings_that_break_a_rule_are_refused() {
    let org = Org::new("ms-b").await;
    let mut without_level = settings(50, 30, 20, Value::Null);
    without_level
        .as_object_mut()
        .unwrap()
        .remove("seniority_level");
    for body in [
        without_level,
        settings(50, 30, 19, Value::Null),
        settings(0, 0, 100, Value::Null),
    ] {
        let refused = org.call("PUT", "match-settings", Some(body.clone())).await;
        assert_eq!(refused.status, 422, "{body}: {}", refused.text);
    }
    assert_eq!(org.saves().await, 0);
}

#[tokio::test]
async fn the_ranking_of_a_job_without_applications_and_its_refusals() {
    let org = Org::new("ms-c").await;
    let ranked = org.call("GET", "ranking?weights=60,40,0", None).await;
    assert_eq!(ranked.status, 200, "{}", ranked.text);
    let ranked = ranked.json();
    assert_eq!(ranked["preview"], true);
    assert_eq!(ranked["settings"]["weights"]["overall_skill"], 60);
    assert_eq!(ranked["items"], json!([]));
    assert_eq!(ranked["pending_count"], 0);
    for (query, status) in [
        ("weights=60,40", 422),
        ("weights=60,40,1", 422),
        ("weights=0,0,100", 422),
        ("limit=101", 422),
        ("cursor=nothing", 400),
    ] {
        let refused = org.call("GET", &format!("ranking?{query}"), None).await;
        assert_eq!(refused.status, status, "{query}: {}", refused.text);
    }
}
