//! Staff intake through the live pipeline.

mod common;

use ats_core::auth::OrgRole;
use ats_core::ids::JobId;
use ats_core::jobs::{JobStatus, testing as jobs_testing};
use ats_core::testing;
use serde_json::json;
use uuid::Uuid;

use common::{AuthApp, call, session_for};

#[tokio::test]
async fn staff_intake_requires_an_open_job_and_returns_the_existing_application_on_retry() {
    let app = AuthApp::new().await;
    let (org, unit) = testing::create_organization(&app.pool, "pipeline-intake").await;
    let owner =
        testing::insert_user(&app.pool, org, "owner@example.com", OrgRole::Owner, None).await;
    let session = session_for(&app.pool, org, owner).await;
    let scope = format!("/v1/business-units/{unit}");
    let candidate = call(
        &app.router,
        "POST",
        &format!("{scope}/candidates"),
        &session,
        Some(json!({"full_name": "Applicant Canary", "email": "applicant@example.com"})),
    )
    .await;
    assert_eq!(candidate.status, 201, "{}", candidate.text);
    let candidate = candidate.json();
    let job = call(
        &app.router,
        "POST",
        &format!("{scope}/jobs"),
        &session,
        Some(json!({"title": "Engineer"})),
    )
    .await;
    assert_eq!(job.status, 201, "{}", job.text);
    let job = job.json();
    let job = job["id"].as_str().unwrap();
    let uri = format!("{scope}/jobs/{job}/applications");
    let request = json!({"candidate_id": candidate["id"]});

    let job_id = JobId::from_uuid(Uuid::parse_str(job).unwrap());
    for status in [
        JobStatus::Draft,
        JobStatus::PendingApproval,
        JobStatus::Closed,
        JobStatus::Filled,
    ] {
        jobs_testing::set_job_status(&app.pool, job_id, status, common::start_time()).await;
        let response = call(&app.router, "POST", &uri, &session, Some(request.clone())).await;
        assert_eq!(response.status, 409, "{}", response.text);
        assert_eq!(
            response.json()["type"],
            "urn:talvoro:problem:job-state-conflict"
        );
    }
    jobs_testing::set_job_status(&app.pool, job_id, JobStatus::Open, common::start_time()).await;
    let stages = call(
        &app.router,
        "GET",
        &format!("{scope}/jobs/{job}/stages"),
        &session,
        None,
    )
    .await;
    assert_eq!(stages.status, 200, "{}", stages.text);
    let entered = stages.json()["items"][0]["id"].clone();
    let created = call(&app.router, "POST", &uri, &session, Some(request.clone())).await;
    assert_eq!(created.status, 201, "{}", created.text);
    let created = created.json();
    assert_eq!(created["job_id"], job);
    assert_eq!(created["stage_id"], entered);
    assert_eq!(created["candidate"]["id"], candidate["id"]);
    assert_eq!(created["unconfirmed"], false);
    assert_eq!(created["confirmed_after_move"], false);
    assert_eq!(created["history"].as_array().unwrap().len(), 1);
    assert!(created["history"][0]["from_stage_id"].is_null());
    assert_eq!(created["history"][0]["to_stage_id"], entered);

    let retry = call(&app.router, "POST", &uri, &session, Some(request)).await;
    assert_eq!(retry.status, 409, "{}", retry.text);
    assert_eq!(
        retry.json()["type"],
        "urn:talvoro:problem:application-exists"
    );
    assert_eq!(retry.json()["application_id"], created["id"]);
}
