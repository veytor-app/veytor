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
}

#[tokio::test]
async fn search_is_unavailable_to_the_client_reviewer_and_never_depends_on_a_value() {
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
    let stage = fixture.applied_stage_id;
    let board = format!("{root}/jobs/{job}/pipeline");
    let column = format!("{root}/jobs/{job}/applications?stage_id={stage}");

    // A term that matches the hidden name, one that does not, a 2-character term, and one with
    // no usable run at all: the same refusal, to the byte, on both reads.
    let mut refusals = Vec::new();
    for (path, joiner) in [(&board, "?"), (&column, "&")] {
        for term in [
            "casey",
            "nobody-by-that-name",
            "ca",
            "@@@",
            "case%40example",
        ] {
            let response = app
                .send(
                    "GET",
                    &format!("{path}{joiner}q={term}"),
                    Some(&session),
                    Value::Null,
                )
                .await;
            assert_eq!(response.status, 422, "{term}: {}", response.text);
            let error = response.json["errors"][0].clone();
            assert_eq!(error["code"], "search.unavailable");
            assert_eq!(error["pointer"], "/q");
            refusals.push((
                response.json["type"].clone(),
                response.json["title"].clone(),
                response.json["errors"].clone(),
            ));
            assert!(!response.text.contains("Casey"), "{}", response.text);
        }
    }
    assert!(refusals.windows(2).all(|pair| pair[0] == pair[1]));

    // The filters still work, and the counts do not depend on the hidden value.
    let response = app
        .send(
            "GET",
            &format!("{board}?scorecards=none"),
            Some(&session),
            Value::Null,
        )
        .await;
    assert_eq!(response.status, 200, "{}", response.text);
    assert_eq!(response.json["stages"][0]["application_count"], 1);
    assert_eq!(response.json["stages"][0]["matched_count"], 1);
    assert_eq!(
        response.json["stages"][0]["items"][0]["candidate"]["full_name"],
        "Casey P."
    );
    let response = app
        .send(
            "GET",
            &format!("{board}?scorecards=pending"),
            Some(&session),
            Value::Null,
        )
        .await;
    assert_eq!(response.json["stages"][0]["matched_count"], 0);

    // The owner of the organization sees both fields in full and can search.
    let owner = &app.owner_session;
    let response = app
        .send("GET", &format!("{board}?q=casey"), Some(owner), Value::Null)
        .await;
    assert_eq!(response.status, 200, "{}", response.text);
    assert_eq!(response.json["stages"][0]["matched_count"], 1);
}
