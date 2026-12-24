//! Spec §9.1 in the Enterprise build: on
//! `GET /v1/business-units/{business_unit_id}/jobs/{job_id}/approvals`, a `client_reviewer` of an
//! external-client unit sees the name of each user who submitted or decided shortened to the
//! given name and the last name's initial; the unit's recruiter sees the full names. An API key's
//! name is not a person's, so everyone sees it whole.
#![cfg(feature = "enterprise")]

mod common;

use ats_core::auth::OrgRole;
use ats_core::auth::api_keys::ApiKeyToken;
use ats_core::auth::permissions::{ApiKeyGrant, BusinessUnitRole};
use ats_core::ids::ApiKeyId;
use ats_core::testing;
use serde_json::{Value, json};

use common::{EnterpriseApp, now};

#[tokio::test]
async fn a_client_reviewer_sees_shortened_staff_names_in_the_approval_history() {
    let app = EnterpriseApp::new().await;
    let unit = app.unit;
    testing::set_business_unit_state(&app.pool, unit, false, true).await;
    let (recruiter, recruiter_session) = app.user("recruiter@example.com", OrgRole::Member).await;
    let (reviewer, reviewer_session) = app.user("client@example.com", OrgRole::Member).await;
    for (user, role) in [
        (recruiter, BusinessUnitRole::Recruiter),
        (reviewer, BusinessUnitRole::ClientReviewer),
    ] {
        testing::insert_membership(&app.pool, app.organization, user, unit, role).await;
    }
    for (user, name) in [
        (app.owner, "Olivia Quintanilha"),
        (recruiter, "Rita Zanetti"),
    ] {
        let renamed = app
            .send(
                "PATCH",
                &format!("/v1/users/{user}"),
                Some(&app.owner_session),
                json!({ "display_name": name }),
            )
            .await;
        assert_eq!(renamed.status, 200, "{}", renamed.text);
    }

    let jobs = format!("/v1/business-units/{unit}/jobs");
    let created = app
        .send(
            "POST",
            &jobs,
            Some(&recruiter_session),
            json!({
                "title": "Engineer",
                "description": "Build and run the services.",
                "contract_type": "full_time",
                "location_subdivision_code": "US-TX",
                "requirements_json": { "criteria": [
                    { "name": "Rust", "description": "", "weight": 100, "must_have": true },
                ] },
            }),
        )
        .await;
    assert_eq!(created.status, 201, "{}", created.text);
    let job = format!("{jobs}/{}", created.json["id"].as_str().unwrap());
    let submitted = app
        .send(
            "POST",
            &format!("{job}/submit"),
            Some(&recruiter_session),
            Value::Null,
        )
        .await;
    assert_eq!(submitted.status, 200, "{}", submitted.text);
    let approval = submitted.json["pending_approval"]["id"].clone();
    let approved = app
        .send(
            "POST",
            &format!("{job}/approve"),
            Some(&app.owner_session),
            json!({ "approval_id": approval }),
        )
        .await;
    assert_eq!(approved.status, 200, "{}", approved.text);

    let uri = format!("{job}/approvals");
    let names = async |session: &str| {
        let response = app.send("GET", &uri, Some(session), Value::Null).await;
        assert_eq!(response.status, 200, "{}", response.text);
        let item = &response.json["items"][0];
        (
            item["submitted_by_name"].clone(),
            item["decided_by_name"].clone(),
            response.text,
        )
    };
    let (submitted_by, decided_by, _) = names(&recruiter_session).await;
    assert_eq!(submitted_by, "Rita Zanetti");
    assert_eq!(decided_by, "Olivia Quintanilha");
    let (submitted_by, decided_by, text) = names(&reviewer_session).await;
    assert_eq!(submitted_by, "Rita Z.");
    assert_eq!(decided_by, "Olivia Q.");
    assert!(!text.contains("Zanetti"), "{text}");
    assert!(!text.contains("Quintanilha"), "{text}");

    // The same history, as if an API key had submitted it: the key's name stays whole.
    let token = ApiKeyToken::generate();
    let key = ApiKeyId::new();
    let mut tx = testing::tenant_tx(&app.pool, app.organization).await;
    ats_core::repo::api_keys::create(
        &mut tx,
        &ats_core::repo::api_keys::NewApiKey {
            id: key,
            token: &token,
            name: "Payroll Sync Integration",
            grant: ApiKeyGrant::OrganizationAdmin,
            created_by: app.owner,
            now: now(),
            expires_at: None,
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    testing::system_execute(
        &app.pool,
        &format!(
            "UPDATE job_approvals SET submitted_by = \
             jsonb_build_object('kind', 'api_key', 'id', '{key}')"
        ),
    )
    .await;
    let (submitted_by, decided_by, _) = names(&reviewer_session).await;
    assert_eq!(submitted_by, "Payroll Sync Integration");
    assert_eq!(decided_by, "Olivia Q.");
    app.pool.close().await;
}
