//! The Enterprise client reviewer sees the same masked candidate in every pipeline read.

#![cfg(feature = "enterprise")]

mod common;

use ats_core::ai::Clock;
use ats_core::auth::{OrgRole, permissions::BusinessUnitRole};
use ats_core::testing;
use serde_json::{Value, json};

use common::EnterpriseApp;

#[tokio::test]
async fn client_reviewer_cannot_read_candidate_contact_data_from_any_pipeline_surface() {
    let app = EnterpriseApp::new().await;
    testing::set_business_unit_state(&app.pool, app.unit, false, true).await;
    let (reviewer, session) = app.user("reviewer@example.com", OrgRole::Member).await;
    testing::insert_membership(
        &app.pool,
        app.organization,
        reviewer,
        app.unit,
        BusinessUnitRole::ClientReviewer,
    )
    .await;
    let candidate = testing::insert_candidate(
        &app.pool,
        app.organization,
        app.unit,
        app.owner,
        "Casey Pipeline",
        "casey@example.com",
        app.clock.now(),
    )
    .await;
    let fixture = testing::pipeline::insert_application(
        &app.pool,
        app.organization,
        app.unit,
        candidate,
        app.owner,
        app.clock.now(),
    )
    .await;
    let root = format!("/v1/business-units/{}", app.unit);
    let job = fixture.job_id;
    let application = fixture.application_id;
    for (path, pointer) in [
        (
            format!("/jobs/{job}/pipeline"),
            "/stages/0/items/0/candidate",
        ),
        (
            format!(
                "/jobs/{job}/applications?stage_id={}",
                fixture.applied_stage_id
            ),
            "/items/0/candidate",
        ),
        (format!("/applications/{application}"), "/candidate"),
        (
            format!("/candidates/{candidate}/applications"),
            "/items/0/candidate",
        ),
    ] {
        let response = app
            .send("GET", &format!("{root}{path}"), Some(&session), Value::Null)
            .await;
        assert_eq!(response.status, 200, "{}", response.text);
        assert_eq!(
            response.json.pointer(pointer).unwrap(),
            &json!({
                "id": candidate,
                "full_name": "Casey P.",
                "email": null,
                "anonymized": false,
            })
        );
        assert!(!response.text.contains("casey@example.com"));
        assert!(!response.text.contains("Casey Pipeline"));
    }
    let response = app
        .send(
            "GET",
            &format!("{root}/applications/{application}/scorecards"),
            Some(&session),
            Value::Null,
        )
        .await;
    common::assert_problem(&response, 403, "forbidden");
    assert!(!response.text.contains("Casey Pipeline"));
}
