//! ATS-011 S1: assessment templates and a job's ideal DISC profile (assessments spec §5.1,
//! §5.3, §7.1, §7.2). The question rules and the guardrail matrix are `ats-core`'s own tests.

mod common;

use ats_core::auth::OrgRole;
use ats_core::auth::permissions::BusinessUnitRole;
use ats_core::ids::{BusinessUnitId, JobId, OrganizationId};
use ats_core::jobs::JobStatus;
use ats_core::jobs::testing as jobs_testing;
use ats_core::testing;
use serde_json::{Value, json};

use common::{AuthApp, TestResponse, call};

const PREGNANCY: &str = "assessment.compliance.generic.knockout.pregnancy";

struct Org {
    app: AuthApp,
    id: OrganizationId,
    unit: BusinessUnitId,
    owner: String,
}

impl Org {
    async fn new(slug: &str) -> Self {
        let app = AuthApp::new().await;
        let (id, unit) = testing::create_organization(&app.pool, slug).await;
        let owner_id =
            testing::insert_user(&app.pool, id, "owner@example.com", OrgRole::Owner, None).await;
        let owner = common::session_for(&app.pool, id, owner_id).await;
        Self {
            app,
            id,
            unit,
            owner,
        }
    }

    async fn member(&self, email: &str, role: BusinessUnitRole) -> String {
        let user =
            testing::insert_user(&self.app.pool, self.id, email, OrgRole::Member, None).await;
        testing::insert_membership(&self.app.pool, self.id, user, self.unit, role).await;
        common::session_for(&self.app.pool, self.id, user).await
    }

    async fn call(
        &self,
        token: &str,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> TestResponse {
        let uri = format!("/v1/business-units/{}{path}", self.unit);
        call(&self.app.router, method, &uri, token, body).await
    }

    async fn create(&self, body: Value) -> TestResponse {
        self.call(&self.owner, "POST", "/assessment-templates", Some(body))
            .await
    }

    async fn created(&self, body: Value) -> Value {
        let response = self.create(body).await;
        assert_eq!(response.status, 201, "{}", response.text);
        response.json()
    }

    async fn job(&self) -> String {
        let response = self
            .call(&self.owner, "POST", "/jobs", Some(json!({"title": "Cook"})))
            .await;
        assert_eq!(response.status, 201, "{}", response.text);
        response.json()["id"].as_str().unwrap().to_owned()
    }

    async fn audit_rows(&self) -> Vec<Value> {
        testing::snapshot(&self.app.pool, "audit_logs")
            .await
            .iter()
            .map(|row| serde_json::from_str(row).unwrap())
            .collect()
    }
}

fn question(prompt: &str) -> Value {
    json!({
        "type": "single_choice",
        "prompt": prompt,
        "points": 2,
        "options": [{ "label": "PUT", "correct": true }, { "label": "POST" }],
    })
}

fn questionnaire(title: &str, prompt: &str) -> Value {
    json!({ "kind": "questionnaire", "title": title, "questions": [question(prompt)] })
}

/// Each error of a refused template as `(pointer, code, start, end)`.
fn errors(response: &TestResponse) -> Vec<(String, String, Option<u64>, Option<u64>)> {
    assert_eq!(response.status, 422, "{}", response.text);
    response.json()["errors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["pointer"].as_str().unwrap().to_owned(),
                e["code"].as_str().unwrap().to_owned(),
                e["start"].as_u64(),
                e["end"].as_u64(),
            )
        })
        .collect()
}

#[tokio::test]
async fn the_schema_rejects_invalid_templates_and_ideal_profiles() {
    let org = Org::new("at-schema").await;
    let template = org
        .created(json!({"kind": "disc", "title": "Profile"}))
        .await;
    let template_id: uuid::Uuid = template["id"].as_str().unwrap().parse().unwrap();
    let job_id: uuid::Uuid = org.job().await.parse().unwrap();

    // Each failed statement aborts its transaction. Start each probe from the valid row.
    for (assignment, code) in [
        ("kind = 'other'", "23000"),
        (
            "kind = 'technical', instrument = NULL, questions = '[{}]'",
            "23000",
        ),
        ("title = ''", "23514"),
        ("language = 'de-DE'", "23514"),
        ("instructions = repeat('a', 5001)", "23514"),
        ("time_limit_minutes = 0", "23514"),
        ("time_limit_minutes = 241", "23514"),
        ("instrument = NULL", "23514"),
        ("instrument = 'other'", "23514"),
        ("questions = '[{}]'", "23514"),
        ("questions = '{}'", "23514"),
    ] {
        let mut tx = org.app.pool.begin().await.unwrap();
        sqlx::query("SET LOCAL talvoro.system_access = 'on'")
            .execute(&mut *tx)
            .await
            .unwrap();
        let error = sqlx::query(&format!(
            "UPDATE assessment_templates SET {assignment} WHERE id = $1"
        ))
        .bind(template_id)
        .execute(&mut *tx)
        .await
        .expect_err(assignment);
        assert_eq!(
            error.as_database_error().unwrap().code().as_deref(),
            Some(code),
            "{assignment}"
        );
        tx.rollback().await.unwrap();
    }

    for vector in [
        json!({"d": 9999, "i": 0, "s": 0, "c": 0}),
        json!({"d": -1, "i": 1, "s": 5000, "c": 5000}),
        json!({"d": 10000, "i": 0, "s": 0}),
        json!({"d": 10000, "i": 0, "s": 0, "c": 0, "extra": 0}),
        json!({"d": "10000", "i": 0, "s": 0, "c": 0}),
    ] {
        let mut tx = org.app.pool.begin().await.unwrap();
        sqlx::query("SET LOCAL talvoro.system_access = 'on'")
            .execute(&mut *tx)
            .await
            .unwrap();
        let error = sqlx::query("UPDATE jobs SET ideal_disc_vector = $1 WHERE id = $2")
            .bind(&vector)
            .bind(job_id)
            .execute(&mut *tx)
            .await
            .expect_err("an invalid ideal profile");
        assert_eq!(
            error.as_database_error().unwrap().constraint(),
            Some("jobs_ideal_disc_vector_check"),
            "{vector}"
        );
        tx.rollback().await.unwrap();
    }
}

#[tokio::test]
async fn a_template_is_created_read_edited_listed_and_archived() {
    let org = Org::new("at-life").await;
    let first = org
        .created(questionnaire("First", "Which HTTP method is idempotent?"))
        .await;
    assert_eq!(first["language"], "en-US");
    assert_eq!(first["instrument"], Value::Null);
    assert_eq!(first["compliance"]["findings"], json!([]));
    assert!(first["questions"][0]["options"][0]["id"].is_string());
    // The list is newest first.
    org.app.clock.advance(std::time::Duration::from_secs(1));
    let disc = org
        .created(json!({"kind": "disc", "title": "Profile"}))
        .await;
    assert_eq!(disc["instrument"], "talvoro-disc-v1");
    assert_eq!(disc["questions"], json!([]));

    let path = format!("/assessment-templates/{}", first["id"].as_str().unwrap());
    let read = org.call(&org.owner, "GET", &path, None).await;
    assert_eq!(read.json(), first);

    let edited = org
        .call(
            &org.owner,
            "PATCH",
            &path,
            Some(json!({"title": "Renamed", "time_limit_minutes": 10})),
        )
        .await;
    assert_eq!(edited.status, 200, "{}", edited.text);
    assert_eq!(edited.json()["title"], "Renamed");
    // The questions keep their identity.
    assert_eq!(edited.json()["questions"], first["questions"]);
    let cleared = org
        .call(
            &org.owner,
            "PATCH",
            &path,
            Some(json!({"time_limit_minutes": null})),
        )
        .await;
    assert_eq!(cleared.json()["time_limit_minutes"], Value::Null);
    let kind = org
        .call(&org.owner, "PATCH", &path, Some(json!({"kind": "disc"})))
        .await;
    assert_eq!(kind.status, 422, "{}", kind.text);

    let page = org
        .call(&org.owner, "GET", "/assessment-templates?limit=1", None)
        .await
        .json();
    assert_eq!(page["items"][0]["id"], disc["id"]);
    let cursor = page["next_cursor"].as_str().unwrap();
    let next = org
        .call(
            &org.owner,
            "GET",
            &format!("/assessment-templates?limit=1&cursor={cursor}"),
            None,
        )
        .await
        .json();
    assert_eq!(next["items"][0]["id"], first["id"]);
    assert_eq!(next["next_cursor"], Value::Null);

    let archive = format!("{path}/archive");
    let archived = org.call(&org.owner, "POST", &archive, None).await;
    assert_eq!(archived.status, 200, "{}", archived.text);
    assert!(archived.json()["archived_at"].is_string());
    let again = org.call(&org.owner, "POST", &archive, None).await;
    assert_eq!(again.json()["archived_at"], archived.json()["archived_at"]);
    let refused = org
        .call(&org.owner, "PATCH", &path, Some(json!({"title": "No"})))
        .await;
    assert_eq!(refused.status, 409, "{}", refused.text);
    assert_eq!(
        refused.json()["type"],
        "urn:talvoro:problem:template-archived"
    );

    let listed = org
        .call(&org.owner, "GET", "/assessment-templates", None)
        .await
        .json();
    assert_eq!(listed["items"].as_array().unwrap().len(), 1);
    let all = org
        .call(
            &org.owner,
            "GET",
            "/assessment-templates?include_archived=true&kind=questionnaire",
            None,
        )
        .await
        .json();
    assert_eq!(all["items"][0]["id"], first["id"]);

    let actions: Vec<(String, Value)> = org
        .audit_rows()
        .await
        .into_iter()
        .filter(|row| row["subject"]["id"] == first["id"])
        .map(|row| {
            (
                row["action"].as_str().unwrap().to_owned(),
                row["details"].clone(),
            )
        })
        .collect();
    let count = |action: &str| actions.iter().filter(|(a, _)| a == action).count();
    assert_eq!(count("assessment.template_created"), 1);
    assert_eq!(count("assessment.template_updated"), 2);
    assert_eq!(count("assessment.template_archived"), 1);
    assert!(
        actions
            .iter()
            .any(|(_, details)| details == &json!({"fields": ["title", "time_limit_minutes"]}))
    );
}

#[tokio::test]
async fn a_blocked_text_stores_nothing_and_a_warn_is_saved() {
    let org = Org::new("at-guard").await;
    let response = org
        .create(questionnaire("Screening", "Are you pregnant?"))
        .await;
    assert_eq!(
        errors(&response),
        [(
            "/questions/0/prompt".to_owned(),
            PREGNANCY.to_owned(),
            Some(0),
            Some(16)
        )]
    );
    // Portuguese in a template labelled `en-US`, as the title.
    let title = errors(
        &org.create(questionnaire("Você está grávida?", "Any question?"))
            .await,
    );
    assert_eq!(title[0].0, "/title");
    assert_eq!(title[0].1, PREGNANCY);
    assert!(
        testing::snapshot(&org.app.pool, "assessment_templates")
            .await
            .is_empty()
    );

    let warned = org
        .created(questionnaire("Screening", "Are you at least 18 years old?"))
        .await;
    assert_eq!(
        warned["compliance"]["findings"][0]["code"],
        "assessment.compliance.generic.knockout.age_bound"
    );
    assert_eq!(warned["compliance"]["blocking"], false);
}

#[tokio::test]
async fn a_template_stored_before_a_rule_reports_it_and_saves_only_once_fixed() {
    let org = Org::new("at-old").await;
    let stored = org.created(questionnaire("Screening", "Why?")).await;
    let id: uuid::Uuid = stored["id"].as_str().unwrap().parse().unwrap();
    let mut tx = org.app.pool.begin().await.expect("a transaction");
    sqlx::query("SET LOCAL talvoro.system_access = 'on'")
        .execute(&mut *tx)
        .await
        .expect("system access");
    let changed = sqlx::query("UPDATE assessment_templates SET instructions = $2 WHERE id = $1")
        .bind(id)
        .bind("Are you pregnant?")
        .execute(&mut *tx)
        .await
        .expect("the old row");
    assert_eq!(changed.rows_affected(), 1);
    tx.commit().await.expect("commit");

    let path = format!("/assessment-templates/{id}");
    let read = org.call(&org.owner, "GET", &path, None).await.json();
    assert_eq!(read["compliance"]["blocking"], true);
    assert_eq!(
        read["compliance"]["findings"][0]["pointer"],
        "/instructions"
    );
    let refused = org
        .call(&org.owner, "PATCH", &path, Some(json!({"title": "New"})))
        .await;
    assert_eq!(errors(&refused)[0].0, "/instructions");
    let fixed = org
        .call(
            &org.owner,
            "PATCH",
            &path,
            Some(json!({"instructions": ""})),
        )
        .await;
    assert_eq!(fixed.status, 200, "{}", fixed.text);
}

#[tokio::test]
async fn only_assessment_roles_reach_templates_and_the_unit_key_stays_in_its_unit() {
    let org = Org::new("at-roles").await;
    let template = org.created(questionnaire("Screening", "Why?")).await;
    let path = format!("/assessment-templates/{}", template["id"].as_str().unwrap());
    let interviewer = org
        .member("i@example.com", BusinessUnitRole::Interviewer)
        .await;
    for (method, path, body) in [
        ("GET", "/assessment-templates".to_owned(), None),
        (
            "POST",
            "/assessment-templates".to_owned(),
            Some(questionnaire("Screening", "Why?")),
        ),
        ("GET", path.clone(), None),
        ("PATCH", path.clone(), Some(json!({"title": "No"}))),
        ("POST", format!("{path}/archive"), None),
        (
            "GET",
            "/assessment-instruments/talvoro-disc-v1".to_owned(),
            None,
        ),
    ] {
        let response = org.call(&interviewer, method, &path, body).await;
        assert_eq!(response.status, 403, "{method} {path}: {}", response.text);
    }

    let manager = org
        .member("h@example.com", BusinessUnitRole::HiringManager)
        .await;
    assert_eq!(org.call(&manager, "GET", &path, None).await.status, 200);
    assert_eq!(
        org.call(&manager, "PATCH", &path, Some(json!({"title": "No"})))
            .await
            .status,
        403
    );

    let created = call(
        &org.app.router,
        "POST",
        "/v1/api-keys",
        &org.owner,
        Some(json!({"name": "ats", "grant": {"role": "recruiter", "business_unit_id": org.unit}})),
    )
    .await;
    assert_eq!(created.status, 201, "{}", created.text);
    let key = created.json()["key"].as_str().unwrap().to_owned();
    let other = testing::create_business_unit(&org.app.pool, org.id, "Other").await;
    let with_key = |unit: BusinessUnitId| {
        let request = axum::http::Request::builder()
            .method("POST")
            .uri(format!("/v1/business-units/{unit}/assessment-templates"))
            .header("authorization", format!("Bearer {key}"))
            .header("content-type", "application/json")
            .body(axum::body::Body::from(
                questionnaire("By key", "Why?").to_string(),
            ))
            .unwrap();
        common::send(&org.app.router, common::from_peer(request, common::PEER))
    };
    let own = with_key(org.unit).await;
    assert_eq!(own.status, 201, "{}", own.text);
    assert_eq!(own.json()["created_by"]["kind"], "api_key");
    let foreign = with_key(other).await;
    assert_eq!(foreign.status, 404, "{}", foreign.text);
}

#[tokio::test]
async fn the_audit_trail_holds_no_template_text() {
    let org = Org::new("at-canary").await;
    let template = org
        .created(questionnaire("CANARY-title", "CANARY-prompt?"))
        .await;
    let path = format!("/assessment-templates/{}", template["id"].as_str().unwrap());
    let edited = org
        .call(
            &org.owner,
            "PATCH",
            &path,
            Some(json!({"instructions": "CANARY-instructions"})),
        )
        .await;
    assert_eq!(edited.status, 200, "{}", edited.text);
    let rows = org.audit_rows().await;
    assert!(rows.len() >= 2);
    for row in rows {
        assert!(!row.to_string().contains("CANARY"), "{row}");
    }
}

#[tokio::test]
async fn the_instrument_has_24_blocks_of_four_dimensions() {
    let org = Org::new("at-disc").await;
    let response = org
        .call(
            &org.owner,
            "GET",
            "/assessment-instruments/talvoro-disc-v1",
            None,
        )
        .await;
    assert_eq!(response.status, 200, "{}", response.text);
    let blocks = response.json()["blocks"].as_array().unwrap().clone();
    assert_eq!(blocks.len(), 24);
    for block in blocks {
        let mut dimensions: Vec<&str> = block["statements"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["dimension"].as_str().unwrap())
            .collect();
        dimensions.sort_unstable();
        assert_eq!(dimensions, ["C", "D", "I", "S"]);
    }
}

#[tokio::test]
async fn the_ideal_profile_is_normalized_and_shown_to_assessment_readers_only() {
    let org = Org::new("at-ideal").await;
    let job = org.job().await;
    let profile = format!("/jobs/{job}/ideal-disc-profile");
    let weights = |d: i64, i: i64, s: i64, c: i64| Some(json!({"d": d, "i": i, "s": s, "c": c}));
    let stored = json!({"d": 5000, "i": 1667, "s": 1667, "c": 1666});

    let put = org
        .call(&org.owner, "PUT", &profile, weights(3, 1, 1, 1))
        .await;
    assert_eq!(put.status, 200, "{}", put.text);
    assert_eq!(put.json(), stored);
    for (body, code) in [
        (weights(0, 0, 0, 0), "assessment.disc_weights_zero"),
        (weights(-1, 1, 1, 1), "assessment.disc_weight_range"),
        (weights(10_001, 1, 1, 1), "assessment.disc_weight_range"),
    ] {
        let refused = org.call(&org.owner, "PUT", &profile, body).await;
        assert_eq!(errors(&refused)[0].1, code);
    }

    let read = |token: String| {
        let path = format!("/jobs/{job}");
        let org = &org;
        async move {
            let response = org.call(&token, "GET", &path, None).await;
            assert_eq!(response.status, 200, "{}", response.text);
            response.json()["ideal_disc_vector"].clone()
        }
    };
    assert_eq!(read(org.owner.clone()).await, stored);
    let interviewer = org
        .member("i@example.com", BusinessUnitRole::Interviewer)
        .await;
    assert_eq!(read(interviewer.clone()).await, Value::Null);
    let listed = org.call(&org.owner, "GET", "/jobs", None).await.json();
    assert_eq!(listed["items"][0]["ideal_disc_vector"], stored);
    let listed = org.call(&interviewer, "GET", "/jobs", None).await.json();
    assert_eq!(listed["items"][0]["ideal_disc_vector"], Value::Null);
    assert_eq!(
        org.call(&interviewer, "PUT", &profile, weights(1, 1, 1, 1))
            .await
            .status,
        403
    );

    let id = JobId::from_uuid(job.parse().unwrap());
    jobs_testing::set_job_status(&org.app.pool, id, JobStatus::Open, common::start_time()).await;
    let public = call(
        &org.app.router,
        "GET",
        &format!("/v1/public/organizations/at-ideal/jobs/{job}"),
        "",
        None,
    )
    .await;
    assert_eq!(public.status, 200, "{}", public.text);
    assert!(!public.text.contains("ideal_disc"), "{}", public.text);
    // An open job takes a new profile: it is not job content.
    assert_eq!(
        org.call(&org.owner, "PUT", &profile, weights(1, 1, 1, 1))
            .await
            .status,
        200
    );

    for status in [JobStatus::Closed, JobStatus::Filled] {
        jobs_testing::set_job_status(&org.app.pool, id, status, common::start_time()).await;
        for (method, body) in [("PUT", weights(1, 0, 0, 0)), ("DELETE", None)] {
            let refused = org.call(&org.owner, method, &profile, body).await;
            assert_eq!(refused.status, 409, "{}", refused.text);
        }
    }
    jobs_testing::set_job_status(&org.app.pool, id, JobStatus::Open, common::start_time()).await;
    let deleted = org.call(&org.owner, "DELETE", &profile, None).await;
    assert_eq!(deleted.status, 204, "{}", deleted.text);
    assert_eq!(read(org.owner.clone()).await, Value::Null);
    let changes = org
        .audit_rows()
        .await
        .into_iter()
        .filter(|row| row["action"] == "job.ideal_disc_profile_changed")
        .count();
    assert_eq!(changes, 3);
}
