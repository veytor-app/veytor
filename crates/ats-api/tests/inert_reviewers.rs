//! Enterprise license spec §6.5 in the Community build, which allows no module: a stored
//! `client_reviewer` membership is inert (no role, no access, nothing of the directory or the
//! roles), the team listing still shows it, and a membership change refuses only a new grant.
//! The writes that re-read the stored rows under their locks give it nothing either.

mod common;

use ats_core::auth::OrgRole;
use ats_core::auth::permissions::BusinessUnitRole;
use ats_core::ids::{BusinessUnitId, CandidateId, OrganizationId, UserId};
use ats_core::jobs::JobStatus;
use ats_core::repo;
use ats_core::tenancy::TenantTx;
use ats_core::testing;
use common::{AuthApp, TestResponse, call, session_for};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::time::Duration;
use uuid::Uuid;

fn pair(unit: BusinessUnitId, role: &str) -> Value {
    json!({ "business_unit_id": unit.to_string(), "role": role })
}

async fn external_unit(
    app: &AuthApp,
    organization: ats_core::ids::OrganizationId,
    name: &str,
) -> BusinessUnitId {
    let unit = testing::create_business_unit(&app.pool, organization, name).await;
    testing::set_business_unit_state(&app.pool, unit, false, true).await;
    unit
}

#[tokio::test]
async fn an_inert_reviewer_membership_grants_nothing_and_is_kept() {
    let app = AuthApp::new().await;
    let (organization, _) = testing::create_organization(&app.pool, "acme").await;
    let owner = testing::insert_user(
        &app.pool,
        organization,
        "owner@example.com",
        OrgRole::Owner,
        None,
    )
    .await;
    let owner = common::session_for(&app.pool, organization, owner).await;
    let client = external_unit(&app, organization, "Client").await;
    let other = external_unit(&app, organization, "Other client").await;
    let reviewer = testing::insert_user(
        &app.pool,
        organization,
        "reviewer@client.example",
        OrgRole::Member,
        None,
    )
    .await;
    testing::insert_membership(
        &app.pool,
        organization,
        reviewer,
        client,
        BusinessUnitRole::ClientReviewer,
    )
    .await;
    let token = common::session_for(&app.pool, organization, reviewer).await;

    let me = common::call(&app.router, "GET", "/v1/me", &token, None).await;
    assert_eq!(me.status, 200, "{}", me.text);
    assert_eq!(me.json()["edition"], "community");
    assert_eq!(me.json()["business_units"], json!([]));
    assert_eq!(me.json()["permissions"]["business_units"], json!({}));
    for path in ["", "/members", "/candidates", "/jobs"] {
        let uri = format!("/v1/business-units/{client}{path}");
        let response = common::call(&app.router, "GET", &uri, &token, None).await;
        assert_eq!(response.status, 404, "{uri}: {}", response.text);
    }
    for uri in ["/v1/users", "/v1/roles"] {
        let response = common::call(&app.router, "GET", uri, &token, None).await;
        assert_eq!(response.status, 403, "{uri}: {}", response.text);
    }

    let listed = common::call(&app.router, "GET", "/v1/users", &owner, None).await;
    let memberships = listed.json()["users"]
        .as_array()
        .expect("users")
        .iter()
        .find(|user| user["id"] == reviewer.to_string())
        .expect("the reviewer is listed")["memberships"]
        .clone();
    assert_eq!(memberships, json!([pair(client, "client_reviewer")]));

    // Only a grant the user does not already hold is refused, and it writes nothing.
    let uri = format!("/v1/users/{reviewer}/memberships");
    let held = json!([pair(client, "client_reviewer")]);
    let put = |body: Value| common::call(&app.router, "PUT", &uri, &owner, Some(body));
    assert_eq!(put(held.clone()).await.status, 200);
    let before = testing::snapshot(&app.pool, "business_unit_memberships").await;
    for body in [
        json!([
            pair(client, "client_reviewer"),
            pair(other, "client_reviewer")
        ]),
        json!([pair(other, "client_reviewer")]),
    ] {
        let refused = put(body).await;
        assert_eq!(refused.status, 403, "{}", refused.text);
        assert_eq!(
            refused.json()["type"],
            "urn:talvoro:problem:enterprise-feature"
        );
    }
    assert_eq!(
        testing::snapshot(&app.pool, "business_unit_memberships").await,
        before
    );
    // Changing it to another role, and removing it, are always allowed. Once it is another
    // role, changing it back is a new grant.
    assert_eq!(put(json!([pair(client, "recruiter")])).await.status, 200);
    assert_eq!(put(held).await.status, 403);
    assert_eq!(put(json!([])).await.status, 200);
}

async fn user(app: &AuthApp, org: OrganizationId, email: &str, role: OrgRole) -> (UserId, String) {
    let id = testing::insert_user(&app.pool, org, email, role, None).await;
    (id, session_for(&app.pool, org, id).await)
}

async fn member(
    app: &AuthApp,
    org: OrganizationId,
    unit: BusinessUnitId,
    email: &str,
    role: BusinessUnitRole,
) -> (UserId, String) {
    let (id, session) = user(app, org, email, OrgRole::Member).await;
    testing::insert_membership(&app.pool, org, id, unit, role).await;
    (id, session)
}

/// Sends `request`, which authenticates with the membership the user still has and then waits
/// on `holder`. `holder` stores a `client_reviewer` membership in its place and commits, so the
/// re-check under the locks reads the inert row.
async fn demoted_while_waiting(
    app: &AuthApp,
    mut holder: TenantTx,
    user: UserId,
    unit: BusinessUnitId,
    request: impl Future<Output = TestResponse>,
) -> TestResponse {
    let pid = testing::backend_pid(&mut holder).await;
    let release = async {
        testing::until_someone_waits_on(&app.pool, pid).await;
        repo::memberships::replace_for_user(
            &mut holder,
            user,
            &BTreeMap::from([(unit, BusinessUnitRole::ClientReviewer)]),
            common::start_time(),
        )
        .await
        .expect("store the reviewer membership");
        holder.commit().await.expect("commit");
    };
    let (response, ()) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(request, release)
    })
    .await
    .expect("the request waited for the lock");
    response
}

#[tokio::test]
async fn the_messaging_recheck_gives_a_stored_reviewer_nothing() {
    let app = AuthApp::new().await;
    let (org, unit) = testing::create_organization(&app.pool, "acme").await;
    testing::set_business_unit_state(&app.pool, unit, false, true).await;
    let (_, owner) = user(&app, org, "owner@example.com", OrgRole::Owner).await;
    let (recruiter, session) = member(
        &app,
        org,
        unit,
        "recruiter@example.com",
        BusinessUnitRole::Recruiter,
    )
    .await;
    let jobs = format!("/v1/business-units/{unit}/jobs");
    let job = call(
        &app.router,
        "POST",
        &jobs,
        &owner,
        Some(json!({ "title": "Cook" })),
    )
    .await;
    assert_eq!(job.status, 201, "{}", job.text);
    let job = job.json()["id"].as_str().expect("job id").to_owned();
    let uri = format!("{jobs}/{job}/screening-questions");
    let body = json!({ "questions": [
        { "text": "Why this role?", "criteria": [{ "text": "Names a concrete project" }] }
    ] });

    let mut holder = testing::tenant_tx(&app.pool, org).await;
    repo::organizations::lock(&mut holder).await.expect("lock");
    let request = call(&app.router, "PUT", &uri, &session, Some(body));
    let refused = demoted_while_waiting(&app, holder, recruiter, unit, request).await;

    // `403` is the re-check's answer: authentication would have answered `404`.
    assert_eq!(refused.status, 403, "{}", refused.text);
    assert!(
        testing::snapshot(&app.pool, "screening_question_sets")
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn a_stored_reviewer_takes_no_panel_seat_and_reads_and_writes_no_scorecard() {
    let app = AuthApp::new().await;
    let (org, unit) = testing::create_organization(&app.pool, "acme").await;
    testing::set_business_unit_state(&app.pool, unit, false, true).await;
    let (owner_id, owner) = user(&app, org, "owner@example.com", OrgRole::Owner).await;
    let (reviewer, _) = member(
        &app,
        org,
        unit,
        "reviewer@client.example",
        BusinessUnitRole::ClientReviewer,
    )
    .await;
    let (interviewer, interviewer_session) = member(
        &app,
        org,
        unit,
        "interviewer@example.com",
        BusinessUnitRole::Interviewer,
    )
    .await;
    let (manager, manager_session) = member(
        &app,
        org,
        unit,
        "manager@example.com",
        BusinessUnitRole::HiringManager,
    )
    .await;
    let at = common::start_time();
    let candidate = testing::insert_candidate(
        &app.pool,
        org,
        unit,
        owner_id,
        "Candidate",
        "candidate@example.test",
        at,
    )
    .await;
    let fixture =
        testing::pipeline::insert_application(&app.pool, org, unit, candidate, owner_id, at).await;
    ats_core::jobs::testing::set_job_status(
        &app.pool,
        ats_core::ids::JobId::from_uuid(fixture.job_id),
        JobStatus::Open,
        at,
    )
    .await;
    let prefix = format!("/v1/business-units/{unit}");
    let stage = fixture.interview_stage_id;
    let template = format!(
        "{prefix}/jobs/{}/stages/{stage}/scorecard-template",
        fixture.job_id
    );
    let application = format!("{prefix}/applications/{}", fixture.application_id);
    let panel = format!("{application}/stages/{stage}/panel");
    let submit = format!("{application}/stages/{stage}/scorecard");
    let attribute = Uuid::new_v4();
    let body = json!({"attributes": [
        {"id": attribute, "name": "Communication", "description": "", "criterion_id": null}
    ]});
    let saved = call(&app.router, "PUT", &template, &owner, Some(body)).await;
    assert_eq!(saved.status, 200, "{}", saved.text);

    // A panel seat, which would also send the request to the reviewer.
    let body = json!({ "user_ids": [reviewer] });
    let refused = call(&app.router, "PUT", &panel, &owner, Some(body)).await;
    assert_eq!(refused.status, 422, "{}", refused.text);
    let scorecards = format!("{application}/scorecards");
    let stages = || async {
        let response = call(&app.router, "GET", &scorecards, &owner, None).await;
        assert_eq!(response.status, 200, "{}", response.text);
        response.json()["stages"].clone()
    };
    for stage in stages().await.as_array().expect("stages") {
        assert_eq!(stage["panel"], json!([]), "{stage}");
    }

    let body = json!({ "user_ids": [interviewer] });
    let seated = call(&app.router, "PUT", &panel, &owner, Some(body)).await;
    assert_eq!(seated.status, 200, "{}", seated.text);
    let before = stages().await;
    let scorecard = json!({
        "ratings": [{"attribute_id": attribute, "rating": "yes", "note": ""}],
        "recommendation": "strong_yes",
        "notes": ""
    });
    let candidate = CandidateId::from_uuid(candidate.as_uuid());

    let mut holder = testing::tenant_tx(&app.pool, org).await;
    repo::candidates::get_for_update(&mut holder, unit, candidate)
        .await
        .expect("lock");
    let request = call(
        &app.router,
        "POST",
        &submit,
        &interviewer_session,
        Some(scorecard),
    );
    let refused = demoted_while_waiting(&app, holder, interviewer, unit, request).await;
    assert_eq!(refused.status, 403, "{}", refused.text);
    assert_eq!(stages().await, before);

    let mut holder = testing::tenant_tx(&app.pool, org).await;
    repo::candidates::get_for_update(&mut holder, unit, candidate)
        .await
        .expect("lock");
    let request = call(&app.router, "GET", &scorecards, &manager_session, None);
    let refused = demoted_while_waiting(&app, holder, manager, unit, request).await;
    assert_eq!(refused.status, 403, "{}", refused.text);
}
