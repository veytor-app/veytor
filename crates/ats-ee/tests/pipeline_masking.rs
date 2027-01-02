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
        if path.starts_with("/applications/") {
            assert_eq!(response.json["distance"], Value::Null);
            assert_eq!(response.json["masked_fields"], json!(["distance"]));
        }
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

#[tokio::test]
async fn historical_panel_membership_does_not_grant_client_reviewers_evaluation_access() {
    let app = EnterpriseApp::new().await;
    testing::set_business_unit_state(&app.pool, app.unit, false, true).await;
    let (first, first_session) = app.user("first@example.com", OrgRole::Member).await;
    let (peer, peer_session) = app.user("peer@example.com", OrgRole::Member).await;
    for member in [first, peer] {
        testing::insert_membership(
            &app.pool,
            app.organization,
            member,
            app.unit,
            BusinessUnitRole::Interviewer,
        )
        .await;
    }
    let candidate = testing::insert_candidate(
        &app.pool,
        app.organization,
        app.unit,
        app.owner,
        "Candidate",
        "candidate@example.com",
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
    ats_core::jobs::testing::set_job_status(
        &app.pool,
        ats_core::ids::JobId::from_uuid(fixture.job_id),
        ats_core::jobs::JobStatus::Open,
        app.clock.now(),
    )
    .await;
    let root = format!("/v1/business-units/{}", app.unit);
    let stage_id = fixture.interview_stage_id;
    let application = fixture.application_id;
    let stage = format!("{root}/applications/{application}/stages/{stage_id}");
    let template = format!(
        "{root}/jobs/{}/stages/{stage_id}/scorecard-template",
        fixture.job_id
    );
    let owner = Some(app.owner_session.as_str());
    let response = app
        .send(
            "PUT",
            &template,
            owner,
            json!({"attributes":[{"name":"Communication"}]}),
        )
        .await;
    assert_eq!(response.status, 200, "{}", response.text);
    let attribute = response.json["attributes"][0]["id"].clone();
    assert!(attribute.is_string(), "{}", response.text);
    let response = app
        .send(
            "PUT",
            &format!("{stage}/panel"),
            owner,
            json!({"user_ids":[first, peer]}),
        )
        .await;
    assert_eq!(response.status, 200, "{}", response.text);
    for (session, note) in [
        (&first_session, "first-canary"),
        (&peer_session, "peer-canary"),
    ] {
        let response = app.send("POST", &format!("{stage}/scorecard"), Some(session),
            json!({"ratings":[{"attribute_id":attribute,"rating":"yes"}],"recommendation":"yes","notes":note})).await;
        assert_eq!(response.status, 201, "{}", response.text);
    }
    let cards = format!("{root}/applications/{application}/scorecards");
    let response = app
        .send("GET", &cards, Some(&first_session), Value::Null)
        .await;
    assert_eq!(response.status, 200, "{}", response.text);
    assert!(response.text.contains("peer-canary"));
    let changed = app
        .send(
            "PUT",
            &format!("/v1/users/{first}/memberships"),
            owner,
            json!([{"business_unit_id":app.unit,"role":"client_reviewer"}]),
        )
        .await;
    assert_eq!(changed.status, 200, "{}", changed.text);
    let client_session =
        testing::insert_session(&app.pool, app.organization, first, app.clock.now()).await;
    let denied = app
        .send(
            "GET",
            &cards,
            Some(client_session.cookie_value()),
            Value::Null,
        )
        .await;
    common::assert_problem(&denied, 403, "forbidden");
    assert!(!denied.text.contains("peer-canary"));
    let retained = app.send("GET", &cards, owner, Value::Null).await;
    assert_eq!(retained.status, 200, "{}", retained.text);
    assert!(retained.text.contains("first-canary"));
    assert!(retained.text.contains("peer-canary"));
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

    // A new name and email leave the reviewer's filtered counts as they were.
    let mut tx = app.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(app.organization.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    let renamed = sqlx::query(
        "UPDATE candidates SET full_name = 'Morgan Renamed', email = 'morgan@example.com'
         WHERE organization_id = $1 AND id = $2",
    )
    .bind(app.organization.as_uuid())
    .bind(candidate.as_uuid())
    .execute(&mut *tx)
    .await
    .unwrap();
    assert_eq!(renamed.rows_affected(), 1);
    tx.commit().await.unwrap();
    for (filter, matched) in [("none", 1), ("pending", 0)] {
        let response = app
            .send(
                "GET",
                &format!("{board}?scorecards={filter}"),
                Some(&session),
                Value::Null,
            )
            .await;
        assert_eq!(response.status, 200, "{}", response.text);
        assert_eq!(response.json["stages"][0]["application_count"], 1);
        assert_eq!(response.json["stages"][0]["matched_count"], matched);
        assert!(
            !response.text.contains("Morgan Renamed"),
            "{}",
            response.text
        );
        assert!(!response.text.contains("morgan@"), "{}", response.text);
    }

    // The owner of the organization sees both fields in full and can search.
    let owner = &app.owner_session;
    let response = app
        .send(
            "GET",
            &format!("{board}?q=morgan"),
            Some(owner),
            Value::Null,
        )
        .await;
    assert_eq!(response.status, 200, "{}", response.text);
    assert_eq!(response.json["stages"][0]["matched_count"], 1);
}

#[tokio::test]
async fn assessment_and_api_key_history_share_one_masked_projection() {
    use ats_core::ids::{ApiKeyId, ApplicationId, JobId, PipelineStageId};
    use ats_core::pipeline::applications::{Move, MoveItem, move_stage};
    use ats_core::pipeline::events::{self, EventKind, Position};
    use ats_core::repo::candidates::CreatedBy;

    let app = EnterpriseApp::new().await;
    testing::set_business_unit_state(&app.pool, app.unit, false, true).await;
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
    let queue = testing::pipeline::stage_entry_queue(&app.pool).await;
    let key = ApiKeyId::new();
    let applied = PipelineStageId::from_uuid(fixture.applied_stage_id);
    let interview = PipelineStageId::from_uuid(fixture.interview_stage_id);
    let template = app
        .send(
            "POST",
            &format!("/v1/business-units/{}/assessment-templates", app.unit),
            Some(&app.owner_session),
            json!({
                "kind":"questionnaire", "title":"Skills",
                "questions":[{"type":"single_choice","prompt":"Choose one","points":1,
                   "options":[{"label":"First","correct":true},{"label":"Second"}]}]
            }),
        )
        .await;
    assert_eq!(template.status, 201, "{}", template.text);
    let queue_assessment = ats_core::assessments::jobs::Producer::build(app.pool.clone())
        .await
        .unwrap();
    let mut tx = testing::guarded_tenant_tx(
        &app.pool,
        app.organization,
        std::time::Duration::from_secs(5),
    )
    .await;
    testing::execute_plain(&mut tx, &format!(
        "UPDATE jobs SET status='open',opened_at=now(),approved_title=title WHERE organization_id='{}' AND id='{}'",
        app.organization, fixture.job_id
    )).await;
    let staff = ats_core::assessments::staff::Staff {
        unit: app.unit,
        principal: CreatedBy::User(app.owner),
        trace_id: None,
        queue: &queue_assessment,
    };
    let submission = staff
        .send(
            &mut tx,
            fixture.application_id,
            ats_core::assessments::staff::SendSettings {
                template: serde_json::from_value(template.json["id"].clone()).unwrap(),
                time_limit_minutes: None,
                passing_score: Some(70),
                advance_to_stage_id: Some(fixture.interview_stage_id),
                expires_in_days: None,
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let link =
        ats_core::assessments::credential::AssessmentLinkKey::parse(testing::TEST_OFFER_LINK_KEY)
            .unwrap();
    let token = link.issue(submission.as_uuid(), 1);
    let runner = ats_core::assessments::runner::Runner {
        pool: &app.pool,
        key: &link,
        token: &token,
        ip: "203.0.113.1".parse().unwrap(),
        lock_timeout: std::time::Duration::from_secs(5),
        origin: "https://example.test",
        stage_entry: &queue,
    };
    let notice = ats_core::assessments::runner::current(
        runner.pool,
        runner.key,
        runner.token,
        runner.ip,
        runner.lock_timeout,
        runner.origin,
    )
    .await
    .unwrap()
    .notice;
    let started = runner
        .start(&queue_assessment, notice.version, &notice.sha256)
        .await
        .unwrap();
    let item = &serde_json::to_value(started).unwrap()["items"][0];
    let answer = json!({(item["id"].as_str().unwrap()): {"revision":1, "option_id":item["options"][0]["id"]}});
    // An earlier writer can hold the live poll's horizon below both committed moves.
    let mut earlier = app.pool.begin().await.unwrap();
    let earlier_id: i64 = sqlx::query_scalar("SELECT pg_current_xact_id()::text::bigint")
        .fetch_one(&mut *earlier)
        .await
        .unwrap();
    runner
        .submit(Some(serde_json::from_value(answer).unwrap()))
        .await
        .unwrap();
    let mut tx = testing::guarded_tenant_tx(
        &app.pool,
        app.organization,
        std::time::Duration::from_secs(5),
    )
    .await;
    move_stage(
        &mut tx,
        app.unit,
        Move {
            job: None,
            to_stage: applied,
            items: vec![MoveItem {
                application: ApplicationId::from_uuid(fixture.application_id),
                from_stage: interview,
                expected_revision: 1,
            }],
            moved_by: CreatedBy::ApiKey(key).into(),
            trace_id: None,
            at: app.clock.now(),
            candidate_message_provenance: None,
        },
        &queue,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let start = Position::at_horizon(0);
    let poll = events::poll_after(&app.pool, start).await.unwrap();
    assert!(poll.horizon <= earlier_id);
    assert!(poll.events.is_empty());
    // Inspect the committed rows independently of delivery timing. The replay
    // is bounded by a transaction ID acquired after both moves committed.
    let end: i64 = sqlx::query_scalar("SELECT pg_current_xact_id()::text::bigint")
        .fetch_one(&app.pool)
        .await
        .unwrap();
    let replay = events::replay(
        &app.pool,
        app.organization,
        JobId::from_uuid(fixture.job_id),
        start,
        Position::at_horizon(end),
        3,
    )
    .await
    .unwrap();
    earlier.rollback().await.unwrap();
    let moves: Vec<_> = replay
        .events
        .iter()
        .filter(|event| event.kind == EventKind::ApplicationsMoved)
        .collect();
    assert_eq!(moves.len(), 2);
    for event in moves {
        assert_eq!(event.application_ids, [fixture.application_id]);
        assert_eq!(event.stage_ids.len(), 2);
        assert!(event.stage_ids.contains(&fixture.applied_stage_id));
        assert!(event.stage_ids.contains(&fixture.interview_stage_id));
    }
    let path = format!(
        "/v1/business-units/{}/applications/{}",
        app.unit, fixture.application_id
    );
    for (email, role) in [
        ("client@example.com", BusinessUnitRole::ClientReviewer),
        ("recruiter@example.com", BusinessUnitRole::Recruiter),
    ] {
        let (user, session) = app.user(email, OrgRole::Member).await;
        testing::insert_membership(&app.pool, app.organization, user, app.unit, role).await;
        let response = app.send("GET", &path, Some(&session), Value::Null).await;
        assert_eq!(response.status, 200);
        let history = response.json["history"].as_array().unwrap();
        assert_eq!(history.len(), 3);
        assert_eq!(history[0]["to_stage_id"], json!(applied));
        assert_eq!(history[1]["to_stage_id"], json!(interview));
        assert_eq!(
            history[2]["moved_by"],
            json!({"kind":"user","id":app.owner})
        );
        let api_key = &history[0]["moved_by"];
        let assessment = &history[1]["moved_by"];
        if role == BusinessUnitRole::Recruiter {
            assert_eq!(api_key, &json!({"kind":"api_key","id":key}));
            assert_eq!(assessment, &json!({"kind":"assessment","id":submission}));
        } else {
            assert_eq!(assessment, &json!({"kind":"automated","id":null}));
            assert_eq!(
                serde_json::to_vec(assessment).unwrap(),
                serde_json::to_vec(api_key).unwrap()
            );
            assert!(!response.text.contains(&submission.to_string()));
            assert!(!response.text.contains(&key.to_string()));
        }
    }
}
