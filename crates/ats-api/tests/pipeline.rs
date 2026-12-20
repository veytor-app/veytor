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
