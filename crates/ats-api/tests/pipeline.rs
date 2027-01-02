//! Live pipeline behavior through the authenticated API.

mod common;

use ats_core::{
    auth::{OrgRole, permissions::BusinessUnitRole},
    ids::{BusinessUnitId, OrganizationId, UserId},
    testing,
};
use serde_json::{Value, json};

use common::{AuthApp, TestResponse, call, session_for};

struct Pipeline {
    app: AuthApp,
    org: OrganizationId,
    unit: BusinessUnitId,
    owner: UserId,
    session: String,
    stages: String,
    job: String,
}

impl Pipeline {
    async fn new() -> Self {
        let app = AuthApp::new().await;
        let (org, unit) = testing::create_organization(&app.pool, "pipeline").await;
        let owner =
            testing::insert_user(&app.pool, org, "owner@example.com", OrgRole::Owner, None).await;
        let session = session_for(&app.pool, org, owner).await;
        let jobs = format!("/v1/business-units/{unit}/jobs");
        let response = call(
            &app.router,
            "POST",
            &jobs,
            &session,
            Some(json!({"title": "Engineer"})),
        )
        .await;
        assert_eq!(response.status, 201, "{}", response.text);
        let job = response.json()["id"].as_str().unwrap().to_owned();
        let stages = format!("{jobs}/{job}/stages");
        Self {
            app,
            org,
            unit,
            owner,
            session,
            stages,
            job,
        }
    }

    async fn call(&self, method: &str, suffix: &str, body: Option<Value>) -> TestResponse {
        call(
            &self.app.router,
            method,
            &format!("{}{suffix}", self.stages),
            &self.session,
            body,
        )
        .await
    }
}

#[tokio::test]
async fn lists_the_defaults_in_board_order_for_the_jobs_unit() {
    let app = AuthApp::new().await;
    let (org, unit) = testing::create_organization(&app.pool, "pipeline-list").await;
    let other_unit = testing::create_business_unit(&app.pool, org, "Other unit").await;
    let owner =
        testing::insert_user(&app.pool, org, "owner@example.com", OrgRole::Owner, None).await;
    let session = session_for(&app.pool, org, owner).await;
    let jobs = format!("/v1/business-units/{unit}/jobs");
    let created = call(
        &app.router,
        "POST",
        &jobs,
        &session,
        Some(json!({"title": "Engineer"})),
    )
    .await;
    assert_eq!(created.status, 201, "{}", created.text);
    let created = created.json();
    let job = created["id"].as_str().unwrap();
    let response = call(
        &app.router,
        "GET",
        &format!("{jobs}/{job}/stages"),
        &session,
        None,
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.text);
    let body = response.json();
    let keys: Vec<&str> = body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|stage| stage["default_key"].as_str().unwrap())
        .collect();
    assert_eq!(
        keys,
        [
            "applied",
            "screening",
            "interview",
            "offer",
            "hired",
            "rejected"
        ]
    );

    let response = call(
        &app.router,
        "GET",
        &format!("/v1/business-units/{other_unit}/jobs/{job}/stages"),
        &session,
        None,
    )
    .await;
    assert_eq!(response.status, 404, "{}", response.text);
}

#[tokio::test]
async fn stage_changes_preserve_the_default_labels_and_terminal_order() {
    let pipeline = Pipeline::new().await;
    let defaults = pipeline.call("GET", "", None).await.json();
    let applied = defaults["items"][0]["id"].as_str().unwrap();
    let screening = defaults["items"][1]["id"].as_str().unwrap();
    let hired = defaults["items"][4]["id"].as_str().unwrap();

    let created = pipeline
        .call(
            "POST",
            "",
            Some(json!({
                "name": "Phone review", "after_stage_id": applied,
            })),
        )
        .await;
    assert_eq!(created.status, 201, "{}", created.text);
    let created = created.json();
    assert_eq!(created["job_id"], pipeline.job);
    let stage = created["id"].as_str().unwrap();
    let stages = pipeline.call("GET", "", None).await.json();
    assert_eq!(stages["items"][1]["id"], stage);

    let response = pipeline
        .call(
            "PATCH",
            &format!("/{screening}"),
            Some(json!({
                "name": "Review", "after_stage_id": null,
            })),
        )
        .await;
    assert_eq!(response.status, 200, "{}", response.text);
    assert_eq!(response.json()["name"], "Review");
    let response = pipeline
        .call(
            "PATCH",
            &format!("/{screening}"),
            Some(json!({"name": null})),
        )
        .await;
    assert_eq!(response.status, 200, "{}", response.text);
    assert!(response.json()["name"].is_null());
    let stages = pipeline.call("GET", "", None).await.json();
    assert_eq!(stages["items"][0]["id"], screening);

    for (method, suffix, body) in [
        (
            "PATCH",
            format!("/{hired}"),
            Some(json!({"after_stage_id": null})),
        ),
        ("POST", format!("/{hired}/archive"), None),
    ] {
        let response = pipeline.call(method, &suffix, body).await;
        assert_eq!(response.status, 409, "{}", response.text);
        assert_eq!(
            response.json()["type"],
            "urn:talvoro:problem:pipeline-conflict"
        );
    }
    let response = pipeline
        .call("POST", &format!("/{stage}/archive"), None)
        .await;
    assert_eq!(response.status, 200, "{}", response.text);
    assert!(response.json()["archived_at"].is_string());
    common::assert_pipeline_events(
        &pipeline.app,
        pipeline.org,
        pipeline.unit,
        pipeline.job.parse().unwrap(),
        &pipeline.session,
        &[stage, screening, screening, stage].map(|id| ("stages_changed", json!([id]), json!([]))),
    )
    .await;
    for (suffix, expected) in [("", false), ("?include_archived=true", true)] {
        let stages = pipeline.call("GET", suffix, None).await.json();
        assert_eq!(
            stages["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["id"] == stage),
            expected
        );
    }
}

#[tokio::test]
async fn automation_validation_checks_placeholder_and_recipient_access_and_audits_only_field_names()
{
    let pipeline = Pipeline::new().await;
    let response = pipeline
        .call("POST", "", Some(json!({"name": "Stage Audit Canary"})))
        .await;
    assert_eq!(response.status, 201, "{}", response.text);
    let stage = response.json();
    let path = format!("/{}", stage["id"].as_str().unwrap());
    let denied = testing::insert_user(
        &pipeline.app.pool,
        pipeline.org,
        "interviewer@example.com",
        OrgRole::Member,
        None,
    )
    .await;
    testing::insert_membership(
        &pipeline.app.pool,
        pipeline.org,
        denied,
        pipeline.unit,
        BusinessUnitRole::Interviewer,
    )
    .await;
    let masked = testing::insert_user(
        &pipeline.app.pool,
        pipeline.org,
        "masked@example.test",
        OrgRole::Member,
        None,
    )
    .await;
    testing::set_business_unit_state(&pipeline.app.pool, pipeline.unit, false, true).await;
    testing::insert_membership(
        &pipeline.app.pool,
        pipeline.org,
        masked,
        pipeline.unit,
        BusinessUnitRole::ClientReviewer,
    )
    .await;
    for (automation, code) in [
        (
            json!({"type": "send_candidate_email", "subject":"Hello {{unknown}}", "body":"Message"}),
            "automation.unknown_placeholder",
        ),
        (
            json!({"type": "notify_users", "user_ids":[denied]}),
            "automation.recipient_without_access",
        ),
        (
            json!({"type": "notify_users", "user_ids":[masked]}),
            "automation.recipient_without_access",
        ),
    ] {
        let response = pipeline
            .call(
                "PATCH",
                &path,
                Some(json!({"entry_automations":[automation]})),
            )
            .await;
        assert_eq!(response.status, 422, "{}", response.text);
        assert_eq!(response.json()["errors"][0]["code"], code);
    }
    for (automation, pointer) in [
        (
            json!({"type": "send_candidate_email", "subject": "Hello", "body": "Before\0after"}),
            "/entry_automations/0/body",
        ),
        (
            json!({"type": "notify_users", "user_ids": [pipeline.owner], "message": "Before\0after"}),
            "/entry_automations/0/message",
        ),
    ] {
        let response = pipeline
            .call(
                "PATCH",
                &path,
                Some(json!({"entry_automations": [automation]})),
            )
            .await;
        assert_eq!(response.status, 422, "{}", response.text);
        assert_eq!(response.json()["errors"][0]["pointer"], pointer);
    }
    let response = pipeline.call("PATCH", &path, Some(json!({
        "name": "Renamed Audit Canary",
        "entry_automations": [
            {"type":"send_candidate_email","subject":"Hello {{candidate_name}}","body":"Automation Audit Canary"},
            {"type":"notify_users","user_ids":[pipeline.owner]},
        ],
    }))).await;
    assert_eq!(response.status, 200, "{}", response.text);
    let returned = response.json();
    assert!(returned["entry_automations"][0]["id"].is_string());
    common::assert_pipeline_events(
        &pipeline.app,
        pipeline.org,
        pipeline.unit,
        pipeline.job.parse().unwrap(),
        &pipeline.session,
        &[stage["id"].as_str().unwrap(); 2].map(|id| ("stages_changed", json!([id]), json!([]))),
    )
    .await;
    assert!(returned["entry_automations"][1]["id"].is_string());
    assert_ne!(
        returned["entry_automations"][0]["id"],
        returned["entry_automations"][1]["id"]
    );
    assert_eq!(
        returned["entry_automations"][0]["subject"],
        "Hello {{candidate_name}}"
    );

    let trail = call(
        &pipeline.app.router,
        "GET",
        "/v1/audit-logs",
        &pipeline.session,
        None,
    )
    .await;
    assert_eq!(trail.status, 200, "{}", trail.text);
    assert!(!trail.text.contains("Audit Canary"));
    let audit = trail.json();
    let update = audit["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|event| event["action"] == "pipeline.stage_updated")
        .unwrap();
    assert_eq!(update["subject"]["id"], pipeline.job);
    assert_eq!(
        update["details"],
        json!({
            "stage_id": stage["id"],
            "changed_fields": ["name", "entry_automations"],
        })
    );
}

#[tokio::test]
async fn concurrent_stage_creates_with_the_same_key_create_and_audit_one_stage() {
    let pipeline = Pipeline::new().await;
    let key = uuid::Uuid::new_v4();
    let body = json!({ "name": "Technical test", "request_key": key });
    let (first, second) = tokio::join!(
        pipeline.call("POST", "", Some(body.clone())),
        pipeline.call("POST", "", Some(body.clone())),
    );
    let mut statuses = [first.status, second.status];
    statuses.sort();
    assert_eq!(statuses, [200, 201], "{} / {}", first.text, second.text);
    assert_eq!(first.json()["id"], second.json()["id"]);

    // A later intentional create may have the same name.
    let other = pipeline
        .call("POST", "", Some(json!({ "name": "Technical test" })))
        .await;
    assert_eq!(other.status, 201, "{}", other.text);
    assert_ne!(other.json()["id"], first.json()["id"]);
    let audit = call(
        &pipeline.app.router,
        "GET",
        "/v1/audit-logs",
        &pipeline.session,
        None,
    )
    .await;
    let audit = audit.json();
    let creates = audit["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|event| event["action"] == "pipeline.stage_created");
    assert_eq!(creates.count(), 2);
}

#[tokio::test]
async fn concurrent_automation_updates_cannot_restore_an_action_from_a_stale_draft() {
    let pipeline = Pipeline::new().await;
    let defaults = pipeline.call("GET", "", None).await.json();
    let stage = defaults["items"][0]["id"].as_str().unwrap();
    let path = format!("/{stage}");
    let created = pipeline
        .call(
            "PATCH",
            &path,
            Some(json!({
                "entry_automations": [{"type": "send_candidate_email", "subject": "Update", "body": "Thank you."}],
                "expected_entry_automations": [],
            })),
        )
        .await;
    assert_eq!(created.status, 200, "{}", created.text);
    let saved = created.json()["entry_automations"].clone();

    let (left, right) = tokio::join!(
        pipeline.call(
            "PATCH",
            &path,
            Some(json!({
                "entry_automations": [],
                "expected_entry_automations": saved,
            }))
        ),
        pipeline.call(
            "PATCH",
            &path,
            Some(json!({
                "entry_automations": [{"type": "notify_users", "user_ids": [pipeline.owner]}],
                "expected_entry_automations": saved,
            }))
        ),
    );
    let (winner, loser) = if left.status == 200 {
        (left, right)
    } else {
        (right, left)
    };
    assert_eq!(winner.status, 200, "{}", winner.text);
    assert_eq!(loser.status, 409, "{}", loser.text);
    assert_eq!(
        loser.json()["detail"],
        "The stage automations changed since they were loaded."
    );

    let stages = pipeline.call("GET", "", None).await.json();
    assert_eq!(
        stages["items"][0]["entry_automations"],
        winner.json()["entry_automations"]
    );
}

#[tokio::test]
async fn distinguishes_active_stage_limit_and_last_stage_refusals() {
    let pipeline = Pipeline::new().await;
    for stage in 4..20 {
        let response = pipeline
            .call("POST", "", Some(json!({"name": format!("Stage {stage}")})))
            .await;
        assert_eq!(response.status, 201, "{}", response.text);
    }
    let refused = pipeline
        .call("POST", "", Some(json!({"name": "One stage too many"})))
        .await;
    assert_eq!(refused.status, 409, "{}", refused.text);
    assert_eq!(
        refused.json()["detail"],
        "The pipeline already has 20 active stages."
    );

    let stages = pipeline.call("GET", "", None).await.json();
    let active: Vec<_> = stages["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|stage| stage["category"] == "active")
        .collect();
    assert_eq!(active.len(), 20);
    for (index, stage) in active.into_iter().enumerate() {
        let path = format!("/{}/archive", stage["id"].as_str().unwrap());
        let response = pipeline.call("POST", &path, None).await;
        if index == 19 {
            assert_eq!(response.status, 409, "{}", response.text);
            assert_eq!(
                response.json()["detail"],
                "The pipeline must have at least one active stage."
            );
        } else {
            assert_eq!(response.status, 200, "{}", response.text);
        }
    }
}

#[tokio::test]
async fn assessment_stage_validation_uses_the_job_unit_and_final_board_order() {
    let pipeline = Pipeline::new().await;
    let stages = pipeline.call("GET", "", None).await.json()["items"].clone();
    let id = |index: usize| stages[index]["id"].clone();
    let path = format!("/{}", id(1).as_str().unwrap());
    let create = |unit, body| {
        let uri = format!("/v1/business-units/{unit}/assessment-templates");
        let pipeline = &pipeline;
        async move {
            let response = call(
                &pipeline.app.router,
                "POST",
                &uri,
                &pipeline.session,
                Some(body),
            )
            .await;
            assert_eq!(response.status, 201, "{}", response.text);
            response.json()["id"].clone()
        }
    };
    let scored = json!({"kind":"questionnaire", "title":"Scored", "questions":[
        {"type":"single_choice", "prompt":"Which method?", "points":2,
        "options":[{"label":"PUT", "correct":true}, {"label":"POST"}]}]});
    let template = create(pipeline.unit, scored.clone()).await;
    let disc = create(pipeline.unit, json!({"kind":"disc","title":"Profile"})).await;
    let option = uuid::Uuid::new_v4();
    let unscored = create(
        pipeline.unit,
        json!({"kind":"questionnaire","title":"Survey",
        "questions":[{"type":"single_choice","prompt":"Which method?", "points":0,
        "options":[{"id":option,"label":"PUT"},{"label":"POST"}],
        "knockout":{"disqualifying_option_ids":[option]}}]}),
    )
    .await;
    let other_unit =
        testing::create_business_unit(&pipeline.app.pool, pipeline.org, "Other unit").await;
    let foreign = create(other_unit, scored.clone()).await;
    let archived = create(pipeline.unit, scored).await;
    let archive = format!(
        "/v1/business-units/{}/assessment-templates/{}/archive",
        pipeline.unit,
        archived.as_str().unwrap()
    );
    assert_eq!(
        call(
            &pipeline.app.router,
            "POST",
            &archive,
            &pipeline.session,
            None
        )
        .await
        .status,
        200
    );
    let other_job = call(
        &pipeline.app.router,
        "POST",
        &format!("/v1/business-units/{}/jobs", pipeline.unit),
        &pipeline.session,
        Some(json!({"title":"Other job"})),
    )
    .await;
    assert_eq!(other_job.status, 201);
    let other_stages = call(
        &pipeline.app.router,
        "GET",
        &format!(
            "/v1/business-units/{}/jobs/{}/stages",
            pipeline.unit,
            other_job.json()["id"].as_str().unwrap()
        ),
        &pipeline.session,
        None,
    )
    .await;
    let other_target = other_stages.json()["items"][2]["id"].clone();
    let archive_path = format!("/{}/archive", id(3).as_str().unwrap());
    assert_eq!(pipeline.call("POST", &archive_path, None).await.status, 200);
    let before = pipeline.call("GET", "", None).await.json();
    let base = json!({"type":"send_assessment", "template_id":template});
    let mut forward = base.clone();
    forward["passing_score"] = json!(70);
    forward["advance_to_stage_id"] = id(2);
    let check = |body, code: &'static str| {
        let pipeline = &pipeline;
        let path = &path;
        async move {
            let response = pipeline.call("PATCH", path, Some(body)).await;
            assert_eq!(response.status, 422, "{}", response.text);
            assert_eq!(
                response.json()["errors"][0]["code"],
                code,
                "{}",
                response.text
            );
        }
    };
    for (field, value, code) in [
        ("template_id", foreign, "automation.template_unavailable"),
        ("template_id", archived, "automation.template_unavailable"),
        ("template_id", disc, "automation.no_passing_score"),
        ("template_id", unscored, "automation.no_passing_score"),
        ("passing_score", json!(-1), "automation.passing_score"),
        ("passing_score", json!(101), "automation.passing_score"),
        ("expires_in_days", json!(0), "automation.expires_in_days"),
        ("expires_in_days", json!(31), "automation.expires_in_days"),
        (
            "advance_to_stage_id",
            id(0),
            "automation.target_not_forward",
        ),
        (
            "advance_to_stage_id",
            id(1),
            "automation.target_not_forward",
        ),
        (
            "advance_to_stage_id",
            id(3),
            "automation.target_not_forward",
        ),
        (
            "advance_to_stage_id",
            other_target,
            "automation.target_not_forward",
        ),
        (
            "advance_to_stage_id",
            id(4),
            "automation.target_not_forward",
        ),
        (
            "advance_to_stage_id",
            id(5),
            "automation.target_not_forward",
        ),
        (
            "advance_to_stage_id",
            json!(uuid::Uuid::new_v4()),
            "automation.target_not_forward",
        ),
    ] {
        let mut entry = forward.clone();
        entry[field] = value;
        check(json!({"entry_automations":[entry]}), code).await;
    }
    for field in ["passing_score", "advance_to_stage_id"] {
        let mut entry = forward.clone();
        entry.as_object_mut().unwrap().remove(field);
        check(
            json!({"entry_automations":[entry]}),
            "automation.progression_pair",
        )
        .await;
    }
    let mut explicit = forward.clone();
    explicit["id"] = json!(uuid::Uuid::new_v4());
    let mut six = vec![explicit.clone()];
    for _ in 0..5 {
        six.push(json!({
            "id": uuid::Uuid::new_v4(), "type": "send_candidate_email",
            "subject": "Interview", "body": "Welcome to the interview."
        }));
    }
    for (entries, code, pointer) in [
        (
            vec![explicit.clone(), explicit],
            "automation.duplicate_id",
            "/entry_automations/1/id",
        ),
        (six, "automation.too_many", "/entry_automations"),
    ] {
        let response = pipeline
            .call("PATCH", &path, Some(json!({"entry_automations": entries})))
            .await;
        assert_eq!(response.status, 422, "{}", response.text);
        let failure = &response.json()["errors"][0];
        assert_eq!(failure["code"], code, "{}", response.text);
        assert_eq!(failure["pointer"], pointer);
        assert_eq!(pipeline.call("GET", "", None).await.json(), before);
    }
    check(
        json!({"entry_automations":[base,forward]}),
        "automation.duplicate_assessment",
    )
    .await;
    check(
        json!({"entry_automations":[forward],"after_stage_id":id(2)}),
        "automation.target_not_forward",
    )
    .await;
    let saved = pipeline.call("GET", "", None).await.json();
    assert_eq!(saved, before);
    for entry in [
        base,
        forward.clone(),
        json!({"type":"send_assessment","template_id":template,"passing_score":0,"advance_to_stage_id":id(2),"expires_in_days":1}),
        json!({"type":"send_assessment","template_id":template,"passing_score":100,"advance_to_stage_id":id(2),"expires_in_days":30}),
    ] {
        let response = pipeline
            .call("PATCH", &path, Some(json!({"entry_automations":[entry]})))
            .await;
        assert_eq!(response.status, 200, "{}", response.text);
        let saved = pipeline.call("GET", "", None).await.json();
        let automation = &saved["items"][1]["entry_automations"][0];
        assert_eq!(automation["type"], "send_assessment");
        assert_eq!(automation["template_id"], template);
        assert_eq!(
            automation["expires_in_days"],
            entry.get("expires_in_days").cloned().unwrap_or(json!(7))
        );
        assert!(automation["id"].is_string());
    }
}
