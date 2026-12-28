//! The live board, its per-stage keyset page, and application reads.

mod common;

use ats_core::auth::{OrgRole, permissions::BusinessUnitRole};
use ats_core::ids::{BusinessUnitId, JobId, OrganizationId};
use ats_core::jobs::{JobStatus, testing as jobs_testing};
use ats_core::testing;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use uuid::Uuid;

use common::{AuthApp, TestResponse, call};

struct Board {
    app: AuthApp,
    org: OrganizationId,
    unit: BusinessUnitId,
    scope: String,
    job: String,
    session: String,
}

impl Board {
    async fn new() -> Self {
        let app = AuthApp::new().await;
        let (org, unit) = testing::create_organization(&app.pool, "pipeline-board").await;
        let owner =
            testing::insert_user(&app.pool, org, "owner@example.com", OrgRole::Owner, None).await;
        let session = common::session_for(&app.pool, org, owner).await;
        let scope = format!("/v1/business-units/{unit}");
        let job = call(
            &app.router,
            "POST",
            &format!("{scope}/jobs"),
            &session,
            Some(json!({"title": "Engineer"})),
        )
        .await;
        assert_eq!(job.status, 201, "{}", job.text);
        let job = job.json()["id"].as_str().unwrap().to_owned();
        jobs_testing::set_job_status(
            &app.pool,
            JobId::from_uuid(Uuid::parse_str(&job).unwrap()),
            JobStatus::Open,
            common::start_time(),
        )
        .await;
        Self {
            app,
            org,
            unit,
            scope,
            job,
            session,
        }
    }

    async fn call(&self, method: &str, suffix: &str, body: Option<Value>) -> TestResponse {
        call(
            &self.app.router,
            method,
            &format!("{}{suffix}", self.scope),
            &self.session,
            body,
        )
        .await
    }

    fn job_path(&self) -> String {
        format!("/jobs/{}", self.job)
    }

    async fn add(&self, number: usize) -> Value {
        let candidate = self
            .call(
                "POST",
                "/candidates",
                Some(json!({
                    "full_name": format!("Candidate {number}"),
                    "email": format!("candidate-{number}@example.com"),
                })),
            )
            .await;
        assert_eq!(candidate.status, 201, "{}", candidate.text);
        let application = self
            .call(
                "POST",
                &format!("{}/applications", self.job_path()),
                Some(json!({
                    "candidate_id": candidate.json()["id"],
                })),
            )
            .await;
        assert_eq!(application.status, 201, "{}", application.text);
        application.json()
    }
}

#[tokio::test]
async fn the_board_and_column_page_keep_timestamp_ties_and_scope_the_cursor() {
    let board = Board::new().await;
    let mut expected = Vec::new();
    for number in 0..4 {
        expected.push(board.add(number).await);
    }
    expected.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));

    let job_path = board.job_path();
    let response = board
        .call(
            "GET",
            &format!("{job_path}/pipeline?limit_per_stage=2"),
            None,
        )
        .await;
    assert_eq!(response.status, 200, "{}", response.text);
    let body = response.json();
    assert_eq!(
        body["job"],
        json!({"id": board.job, "title": "Engineer", "status": "open"})
    );
    let stages = body["stages"].as_array().unwrap();
    let keys: Vec<_> = stages
        .iter()
        .map(|column| column["stage"]["default_key"].as_str().unwrap())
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
    let column = &stages[0];
    let applied = column["stage"]["id"].as_str().unwrap();
    let interview = stages[2]["stage"]["id"].as_str().unwrap();
    assert_eq!(column["application_count"], 4);
    assert_eq!(column["items"][0]["id"], expected[0]["id"]);
    assert_eq!(column["items"][1]["id"], expected[1]["id"]);
    assert_eq!(
        column["items"][1]["scorecards"],
        json!({"requested": 0, "submitted": 0})
    );
    // No provider and no consent: the card says why it has no score.
    assert_eq!(
        column["items"][0]["fit"],
        json!({"status": "not_scored", "score": null, "score_100": null, "tier": null,
               "reason": "no_consent"})
    );
    let cursor = column["next_cursor"].as_str().unwrap();

    let read_page = |stage: &str, cursor: &str| {
        format!("{job_path}/applications?stage_id={stage}&limit=2&cursor={cursor}")
    };
    let response = board.call("GET", &read_page(applied, cursor), None).await;
    assert_eq!(response.status, 200, "{}", response.text);
    let page = response.json();
    assert_eq!(page["items"].as_array().unwrap().len(), 2);
    assert_eq!(page["items"][0]["id"], expected[2]["id"]);
    assert_eq!(page["items"][1]["id"], expected[3]["id"]);
    assert!(page["next_cursor"].is_null());
    let other = board.call("GET", &read_page(interview, cursor), None).await;
    assert_eq!(other.status, 200, "{}", other.text);
    assert_eq!(other.json()["items"], json!([]));

    let bce_cursor = URL_SAFE_NO_PAD.encode(
        [
            &(-65_325_225_600_000_000_i64).to_be_bytes()[..],
            Uuid::nil().as_bytes(),
        ]
        .concat(),
    );
    let early_page = board
        .call("GET", &read_page(applied, &bce_cursor), None)
        .await;
    assert_eq!(early_page.status, 200, "{}", early_page.text);
    assert_eq!(early_page.json()["items"][0]["id"], expected[0]["id"]);

    let invalid_time =
        URL_SAFE_NO_PAD.encode([&i64::MAX.to_be_bytes()[..], Uuid::nil().as_bytes()].concat());
    for cursor in ["!", &invalid_time] {
        let malformed = board.call("GET", &read_page(applied, cursor), None).await;
        assert_eq!(malformed.status, 400, "{}", malformed.text);
        assert_eq!(
            malformed.json()["type"],
            "urn:talvoro:problem:malformed-request"
        );
    }
    let id = expected[0]["id"].as_str().unwrap();
    let response = board
        .call("GET", &format!("/applications/{id}"), None)
        .await;
    assert_eq!(response.status, 200, "{}", response.text);
    assert_eq!(response.json(), expected[0]);
    let candidate = expected[0]["candidate"]["id"].as_str().unwrap();
    let response = board
        .call(
            "GET",
            &format!("/candidates/{candidate}/applications"),
            None,
        )
        .await;
    assert_eq!(response.status, 200, "{}", response.text);
    assert_eq!(response.json()["items"][0]["id"], id);
    assert!(response.json()["items"][0].get("history").is_none());
}

#[tokio::test]
async fn board_and_column_reject_out_of_range_integer_limits() {
    let board = Board::new().await;
    let job_path = board.job_path();
    let stage = board.add(1).await["stage_id"].as_str().unwrap().to_owned();

    for (path, field) in [
        (format!("{job_path}/pipeline?"), "limit_per_stage"),
        (
            format!("{job_path}/applications?stage_id={stage}&"),
            "limit",
        ),
    ] {
        for limit in ["-1", "0", "101", "256", "9223372036854775808"] {
            let response = board
                .call("GET", &format!("{path}{field}={limit}"), None)
                .await;
            assert_eq!(response.status, 422, "{field}={limit}: {}", response.text);
            assert_eq!(response.json()["errors"][0]["pointer"], format!("/{field}"));
        }
        let malformed = board.call("GET", &format!("{path}{field}=1.5"), None).await;
        assert_eq!(malformed.status, 400, "{}", malformed.text);
    }
}

#[tokio::test]
async fn application_history_lists_two_fixed_clock_moves_before_creation() {
    let board = Board::new().await;
    let first = board.add(1).await;
    let second = board.add(2).await;
    let job_path = board.job_path();
    let stages = board
        .call("GET", &format!("{job_path}/stages"), None)
        .await
        .json();
    let applied = &stages["items"][0]["id"];
    let screening = &stages["items"][1]["id"];
    let interview = &stages["items"][2]["id"];
    let first_path = format!("/applications/{}", first["id"].as_str().unwrap());

    let single = board
        .call(
            "POST",
            &format!("{first_path}/move-stage"),
            Some(
                json!({"from_stage_id": applied, "to_stage_id": screening, "expected_revision": 0}),
            ),
        )
        .await;
    assert_eq!(single.status, 200, "{}", single.text);
    let single = single.json();
    let bulk = board
        .call(
            "POST",
            &format!("{job_path}/applications/move-stage"),
            Some(json!({
                "to_stage_id": interview,
                "items": [
                    {"application_id": first["id"], "from_stage_id": screening, "expected_revision": 1},
                    {"application_id": second["id"], "from_stage_id": applied, "expected_revision": 0},
                ],
            })),
        )
        .await;
    assert_eq!(bulk.status, 200, "{}", bulk.text);
    let bulk = bulk.json();
    let response = board.call("GET", &first_path, None).await;
    assert_eq!(response.status, 200, "{}", response.text);
    let response = response.json();
    let history = response["history"].as_array().unwrap();
    let stage_path: Vec<_> = history
        .iter()
        .map(|event| (&event["from_stage_id"], &event["to_stage_id"]))
        .collect();
    assert_eq!(
        stage_path,
        vec![
            (screening, interview),
            (applied, screening),
            (&Value::Null, applied)
        ]
    );
    assert_eq!(history[0]["bulk_move_id"], bulk["bulk_move_id"]);
    assert_eq!(history[1], single["history"][0]);
    assert_eq!(history[2], first["history"][0]);
    for pair in history.windows(2) {
        let timestamp = |event: &Value| {
            event["moved_at"]
                .as_str()
                .unwrap()
                .parse::<jiff::Timestamp>()
                .unwrap()
        };
        assert!(timestamp(&pair[0]) > timestamp(&pair[1]));
    }
    assert_eq!(
        bulk["items"][0]["stage_entered_at"],
        bulk["items"][1]["stage_entered_at"]
    );
    assert_eq!(
        bulk["items"][1]["history"][0]["moved_at"],
        history[0]["moved_at"]
    );
}

#[tokio::test]
async fn racing_moves_have_one_winner_and_a_stale_bulk_move_changes_nothing() {
    let board = Board::new().await;
    let first = board.add(1).await;
    let second = board.add(2).await;
    let job_path = board.job_path();
    let stages = board
        .call("GET", &format!("{job_path}/stages"), None)
        .await
        .json();
    let applied = &stages["items"][0]["id"];
    let screening = &stages["items"][1]["id"];
    let interview = &stages["items"][2]["id"];
    let first_id = first["id"].as_str().unwrap();
    let second_id = second["id"].as_str().unwrap();
    let move_first = format!("/applications/{first_id}/move-stage");
    let request =
        json!({"from_stage_id": applied, "to_stage_id": screening, "expected_revision": 0});
    let (one, two) = tokio::join!(
        board.call("POST", &move_first, Some(request.clone())),
        board.call("POST", &move_first, Some(request)),
    );
    let (success, conflict) = if one.status == 200 {
        (one, two)
    } else {
        (two, one)
    };
    assert_eq!(success.status, 200, "{}", success.text);
    assert_eq!(conflict.status, 409, "{}", conflict.text);
    assert_eq!(
        conflict.json()["type"],
        "urn:talvoro:problem:stage-conflict"
    );
    assert_eq!(conflict.json()["current_stage_id"], *screening);

    let bulk_path = format!("{job_path}/applications/move-stage");
    let stale = board
        .call(
            "POST",
            &bulk_path,
            Some(json!({
                "to_stage_id": interview,
                "items": [
                    {"application_id": second_id, "from_stage_id": applied, "expected_revision": 0},
                    {"application_id": first_id, "from_stage_id": applied, "expected_revision": 0},
                ],
            })),
        )
        .await;
    assert_eq!(stale.status, 409, "{}", stale.text);
    assert_eq!(stale.json()["type"], "urn:talvoro:problem:stage-conflict");
    assert_eq!(
        stale.json()["items"],
        json!([{"application_id": first_id, "current_stage_id": screening, "revision": 1}])
    );
    let unchanged = board
        .call("GET", &format!("/applications/{second_id}"), None)
        .await;
    assert_eq!(unchanged.json(), second);

    let bulk = board
        .call(
            "POST",
            &bulk_path,
            Some(json!({
                "to_stage_id": interview,
                "items": [
                    {"application_id": second_id, "from_stage_id": applied, "expected_revision": 0},
                    {"application_id": first_id, "from_stage_id": screening, "expected_revision": 1},
                ],
            })),
        )
        .await;
    assert_eq!(bulk.status, 200, "{}", bulk.text);
    let body = bulk.json();
    let items = body["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    for card in items {
        assert_eq!(card["stage_id"], *interview);
        assert!(card["history"].as_array().unwrap().iter().any(|event| {
            event["bulk_move_id"] == body["bulk_move_id"] && event["to_stage_id"] == *interview
        }));
    }
    let replay = board
        .call(
            "POST",
            &bulk_path,
            Some(json!({
                "to_stage_id": interview,
                "items": [
                    {"application_id": second_id, "from_stage_id": interview, "expected_revision": 1},
                    {"application_id": first_id, "from_stage_id": interview, "expected_revision": 2},
                ],
            })),
        )
        .await;
    assert_eq!(replay.status, 409, "{}", replay.text);
    assert_eq!(replay.json()["items"].as_array().unwrap().len(), 2);
    let trail = call(
        &board.app.router,
        "GET",
        "/v1/audit-logs",
        &board.session,
        None,
    )
    .await;
    assert_eq!(trail.status, 200, "{}", trail.text);
    assert!(!trail.text.contains("Candidate 1") && !trail.text.contains("candidate-1@example.com"));
    let trail = trail.json();
    let moved: Vec<_> = trail["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|event| {
            event["action"] == "application.stage_moved"
                && event["details"]["bulk_move_id"] == body["bulk_move_id"]
        })
        .collect();
    assert_eq!(moved.len(), 2, "{trail}");
    for (application, from_stage) in [(&second, applied), (&first, screening)] {
        let rows: Vec<_> = moved
            .iter()
            .filter(|event| event["details"]["application_id"] == application["id"])
            .collect();
        assert_eq!(rows.len(), 1, "{trail}");
        assert_eq!(rows[0]["subject"]["id"], application["candidate"]["id"]);
        assert!(rows[0]["subject"]["id"].is_string(), "{trail}");
        assert_eq!(rows[0]["details"]["from_stage_id"], *from_stage);
        assert_eq!(rows[0]["details"]["to_stage_id"], *interview);
    }
}

#[tokio::test]
async fn queue_lock_timeout_rolls_back_move_and_is_retryable() {
    let board = Board::new().await;
    let application = board.add(1).await;
    let job_path = board.job_path();
    let stages = board
        .call("GET", &format!("{job_path}/stages"), None)
        .await
        .json();
    let target = stages["items"][1]["id"].as_str().unwrap();
    let configured = board.call("PATCH", &format!("{job_path}/stages/{target}"),
        Some(json!({"entry_automations":[{"type":"send_candidate_email","subject":"Welcome","body":"Hello"}]}))).await;
    assert_eq!(configured.status, 200, "{}", configured.text);
    let id = application["id"].as_str().unwrap();
    let before = testing::pipeline::queued_stage_entry_jobs(&board.app.pool).await;
    let mut blocker = board.app.pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE underway.task IN SHARE MODE")
        .execute(&mut *blocker)
        .await
        .unwrap();
    let response = board
        .call(
            "POST",
            &format!("/applications/{id}/move-stage"),
            Some(json!({"from_stage_id":application["stage_id"],"to_stage_id":target,"expected_revision":0})),
        )
        .await;
    blocker.rollback().await.unwrap();
    assert_eq!(response.status, 503, "{}", response.text);
    assert_eq!(response.headers["retry-after"], "2");
    let mut tx = board.app.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(board.org.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    let (transitions, runs): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM stage_transitions WHERE organization_id = $1),
                (SELECT count(*) FROM stage_automation_runs WHERE organization_id = $1)",
    )
    .bind(board.org.as_uuid())
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert_eq!((transitions, runs), (1, 0));
    tx.commit().await.unwrap();
    assert_eq!(
        testing::pipeline::queued_stage_entry_jobs(&board.app.pool).await,
        before
    );
}

#[tokio::test]
async fn overlapping_batches_of_one_hundred_items_commit_once_and_page_the_ties() {
    let board = Board::new().await;
    let path = board.job_path();
    let stages = board
        .call("GET", &format!("{path}/stages"), None)
        .await
        .json();
    let applied = &stages["items"][0]["id"];
    let target = stages["items"][1]["id"].as_str().unwrap().to_owned();

    let configured = board.call(
        "PATCH", &format!("{path}/stages/{target}"),
        Some(json!({"entry_automations":[{"type":"send_candidate_email","subject":"Welcome","body":"Hello"}]})),
    ).await;
    assert_eq!(configured.status, 200, "{}", configured.text);
    let mut items = Vec::new();
    let mut expected = Vec::new();
    for number in 0..100 {
        let application = board.add(number).await;
        expected.push(application["id"].as_str().unwrap().to_owned());
        items.push(json!({"application_id": application["id"], "from_stage_id": applied, "expected_revision": 0}));
    }
    let before = testing::pipeline::queued_stage_entry_jobs(&board.app.pool)
        .await
        .len();
    let request = |items| Some(json!({"to_stage_id": target, "items": items}));
    let mut reverse = items.clone();
    reverse.reverse();
    let endpoint = format!("{path}/applications/move-stage");
    let (one, two) = tokio::join!(
        board.call("POST", &endpoint, request(items)),
        board.call("POST", &endpoint, request(reverse)),
    );
    let (won, stale) = if one.status == 200 {
        (one, two)
    } else {
        (two, one)
    };
    assert_eq!(won.status, 200, "{}", won.text);
    assert_eq!(won.json()["items"].as_array().unwrap().len(), 100);
    use ats_core::pipeline::events::{EventKind, Position, replay};
    let rows = replay(
        &board.app.pool,
        board.org,
        JobId::from_uuid(board.job.parse().unwrap()),
        Position::at_horizon(0),
        Position::at_horizon(i64::MAX),
        200,
    )
    .await
    .unwrap();
    let moves: Vec<_> = rows
        .events
        .iter()
        .filter(|event| event.kind == EventKind::ApplicationsMoved)
        .collect();
    assert_eq!(moves.len(), 1);
    assert_eq!(moves[0].application_ids.len(), 100);
    let mut ids: Vec<_> = moves[0]
        .application_ids
        .iter()
        .map(ToString::to_string)
        .collect();
    ids.sort();
    expected.sort();
    assert_eq!(ids, expected);
    let mut events = vec![("stages_changed", json!([target]), json!([]))];
    for event in rows.events.iter().skip(1).take(100) {
        assert_eq!(event.application_ids.len(), 1);
        assert!(expected.contains(&event.application_ids[0].to_string()));
        events.push((
            "application_created",
            json!([applied]),
            json!(event.application_ids),
        ));
    }
    events.push((
        "applications_moved",
        json!([target, applied]),
        json!(moves[0].application_ids),
    ));
    common::assert_pipeline_events(
        &board.app,
        board.org,
        board.unit,
        board.job.parse().unwrap(),
        &board.session,
        &events,
    )
    .await;
    assert_eq!(stale.status, 409, "{}", stale.text);
    assert_eq!(stale.json()["items"].as_array().unwrap().len(), 100);

    let jobs = testing::pipeline::queued_stage_entry_jobs(&board.app.pool).await;
    assert_eq!(jobs.len(), before + 100);
    let body = won.json();
    for item in body["items"].as_array().unwrap() {
        assert_eq!(item["automation_runs"].as_array().unwrap().len(), 1);
        assert_eq!(item["automation_runs"][0]["status"], "pending");
    }

    expected.sort_unstable();
    let mut collected = Vec::new();
    let mut query = format!("{path}/applications?stage_id={target}&limit=7");
    loop {
        let response = board.call("GET", &query, None).await;
        assert_eq!(response.status, 200, "{}", response.text);
        let page = response.json();
        for card in page["items"].as_array().unwrap() {
            collected.push(card["id"].as_str().unwrap().to_owned());
        }
        assert!(
            collected.len() <= expected.len(),
            "paging repeated an application"
        );
        let Some(cursor) = page["next_cursor"].as_str() else {
            break;
        };
        query = format!("{path}/applications?stage_id={target}&limit=7&cursor={cursor}");
    }
    assert_eq!(collected, expected);
}

#[tokio::test]
async fn interviewers_cannot_read_or_write_applications_and_unit_keys_cannot_cross_units() {
    use axum::body::Body;
    use axum::http::Request;

    let board = Board::new().await;
    let job = board.job_path();
    let application = board.add(1).await;
    let stages = board
        .call("GET", &format!("{job}/stages"), None)
        .await
        .json();
    let target = &stages["items"][1]["id"];
    let id = application["id"].as_str().unwrap();
    let other_unit = testing::create_business_unit(&board.app.pool, board.org, "Other unit").await;
    let (user, session) = {
        let user = testing::insert_user(
            &board.app.pool,
            board.org,
            "interviewer@example.com",
            OrgRole::Member,
            None,
        )
        .await;
        (
            user,
            common::session_for(&board.app.pool, board.org, user).await,
        )
    };
    testing::insert_membership(
        &board.app.pool,
        board.org,
        user,
        board.unit,
        BusinessUnitRole::Interviewer,
    )
    .await;
    let candidate = application["candidate"]["id"].as_str().unwrap();
    let move_path = format!("/applications/{id}/move-stage");
    let payload = json!({"from_stage_id": application["stage_id"], "to_stage_id": target, "expected_revision": 0});
    for (method, suffix, body) in [
        ("GET", format!("{job}/pipeline"), None),
        ("GET", format!("{job}/pipeline/events"), None),
        (
            "GET",
            format!("{job}/applications?stage_id={}", target.as_str().unwrap()),
            None,
        ),
        ("GET", format!("/applications/{id}"), None),
        ("GET", format!("/candidates/{candidate}/applications"), None),
        (
            "POST",
            format!("{job}/applications"),
            Some(json!({"candidate_id": candidate})),
        ),
        ("POST", move_path.clone(), Some(payload.clone())),
        (
            "POST",
            format!("{job}/applications/move-stage"),
            Some(json!({"to_stage_id": target, "items": []})),
        ),
    ] {
        let uri = format!("{}{suffix}", board.scope);
        let response = call(&board.app.router, method, &uri, &session, body).await;
        assert_eq!(response.status, 403, "{} {uri}", response.text);
    }
    let key = call(
        &board.app.router,
        "POST",
        "/v1/api-keys",
        &board.session,
        Some(json!({
            "name": "Pipeline integration",
            "grant": {"role": "recruiter", "business_unit_id": board.unit},
        })),
    )
    .await;
    assert_eq!(key.status, 201);
    let key = key.json();
    let bearer = key["key"].as_str().unwrap();
    for (unit, status) in [(other_unit, 404), (board.unit, 200)] {
        let request = Request::builder()
            .method("POST")
            .uri(format!("/v1/business-units/{unit}{move_path}"))
            .header("authorization", format!("Bearer {bearer}"))
            .header("content-type", "application/json")
            .body(Body::from(payload.to_string()))
            .unwrap();
        let response = common::send(&board.app.router, request).await;
        assert_eq!(response.status, status, "{}", response.text);
    }
}

#[tokio::test]
async fn erased_candidates_and_uninitialized_pipelines_fail_closed() {
    let board = Board::new().await;
    let job = board.job_path();
    let candidate = board
        .call(
            "POST",
            "/candidates",
            Some(json!({
                "full_name":"Intake candidate", "email":"intake@example.com",
            })),
        )
        .await;
    assert_eq!(candidate.status, 201, "{}", candidate.text);
    let candidate = candidate.json();
    let erased = board
        .call(
            "POST",
            "/candidates",
            Some(json!({
                "full_name":"Erased candidate", "email":"erased@example.com",
            })),
        )
        .await;
    assert_eq!(erased.status, 201, "{}", erased.text);
    let erased = erased.json();
    let erased_id =
        ats_core::ids::CandidateId::from_uuid(erased["id"].as_str().unwrap().parse().unwrap());
    testing::anonymize_candidate(&board.app.pool, erased_id, common::start_time()).await;

    let response = board
        .call(
            "POST",
            &format!("{job}/applications"),
            Some(json!({
                "candidate_id":erased["id"],
            })),
        )
        .await;
    assert_eq!(response.status, 410, "{}", response.text);
    assert_eq!(
        response.json()["type"],
        "urn:talvoro:problem:candidate-anonymized"
    );

    let mut tx = board.app.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(board.org.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    let deleted = sqlx::query(
        "DELETE FROM pipeline_stages WHERE organization_id = $1 AND business_unit_id = $2 AND job_id = $3",
    )
    .bind(board.org.as_uuid()).bind(board.unit.as_uuid()).bind(board.job.parse::<Uuid>().unwrap())
    .execute(&mut *tx).await.unwrap();
    assert_eq!(deleted.rows_affected(), 6);
    tx.commit().await.unwrap();
    let before = testing::tenant_digest(&board.app.pool).await;
    for (method, path, body) in [
        ("GET", format!("{job}/pipeline"), None),
        ("GET", format!("{job}/pipeline/events"), None),
        (
            "POST",
            format!("{job}/applications"),
            Some(json!({"candidate_id":candidate["id"]})),
        ),
    ] {
        let response = board.call(method, &path, body).await;
        assert_eq!(response.status, 409, "{}", response.text);
        assert_eq!(
            response.json()["type"],
            "urn:talvoro:problem:pipeline-not-ready"
        );
    }
    assert_eq!(testing::tenant_digest(&board.app.pool).await, before);
}

// A check now has to finish inside its window. Use a real database budget
// for the authorization query, and require revocation inside one window
// instead of relying on the generic ten-second event timeout.
const ACCESS_WINDOW: std::time::Duration = std::time::Duration::from_secs(1);

async fn assert_stream_ended(body: &mut axum::body::Body) {
    let event = tokio::time::timeout(ACCESS_WINDOW, next_event(body))
        .await
        .expect("revoked stream outlived its authorization window");
    assert!(event.contains("event: ended"), "{event}");
}

/// The next frame that names an event; keep-alives are skipped.
async fn next_event(body: &mut axum::body::Body) -> String {
    loop {
        let frame = next_frame(body).await;
        if frame.lines().any(|line| line.starts_with("event:")) {
            return frame;
        }
    }
}

async fn next_frame(body: &mut axum::body::Body) -> String {
    use http_body_util::BodyExt;
    let frame = tokio::time::timeout(std::time::Duration::from_secs(10), body.frame())
        .await
        .expect("event deadline")
        .expect("stream ended")
        .expect("body error");
    String::from_utf8(frame.into_data().unwrap().to_vec()).unwrap()
}

#[tokio::test]
async fn live_board_replays_intake_then_delivers_a_move_from_another_router_and_ends_on_signout() {
    use ats_api::app::{LayerConfig, router};
    use ats_api::live::LiveHub;
    use ats_core::pipeline::events::{CursorKeys, LiveSettings};
    use std::sync::Arc;
    use tower::ServiceExt;

    let board = Board::new().await;
    let hub = LiveHub::for_tests(
        LiveSettings {
            check_interval: ACCESS_WINDOW,
            ..Default::default()
        },
        Arc::new(CursorKeys::for_tests(0x42)),
        board.app.clock.clone(),
        board.app.pool.clone(),
    );
    let subscriber = router(
        common::state(board.app.pool.clone())
            .with_clock(board.app.clock.clone())
            .with_live(hub.clone()),
        LayerConfig::default(),
    );
    let path = format!("{}/pipeline", board.job_path());
    let read = board.call("GET", &path, None).await.json();
    let after = read["events_position"].as_str().unwrap();
    let application = board.add(71).await;
    hub.poll_once().await.unwrap();
    hub.spawn();
    let uri = format!("{}{path}/events?after=invalid", board.scope);
    let mut request = common::session_request("GET", &uri, Some(&board.session), None);
    request
        .headers_mut()
        .insert("last-event-id", after.parse().unwrap());
    let response = subscriber.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["x-accel-buffering"], "no");
    let mut body = response.into_body();
    let first = next_event(&mut body).await;
    assert!(first.contains("event: application_created"), "{first}");
    assert!(first.contains(application["id"].as_str().unwrap()));
    assert!(!first.contains("Candidate 71") && !first.contains("candidate-71@example.com"));
    let moved = board
        .call(
            "POST",
            &format!(
                "/applications/{}/move-stage",
                application["id"].as_str().unwrap()
            ),
            Some(json!({
                "from_stage_id": read["stages"][0]["stage"]["id"],
                "to_stage_id": read["stages"][1]["stage"]["id"],
                "expected_revision": 0
            })),
        )
        .await;
    assert_eq!(moved.status, 200, "{}", moved.text);
    let second = next_event(&mut body).await;
    assert!(second.contains("event: applications_moved"), "{second}");
    let data: Value = serde_json::from_str(
        second
            .lines()
            .find_map(|line| line.strip_prefix("data: "))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(data.as_object().unwrap().len(), 3);
    assert_eq!(data["job_id"], board.job);
    assert_eq!(data["application_ids"], json!([application["id"]]));
    let applied = &read["stages"][0]["stage"]["id"];
    let target = &read["stages"][1]["stage"]["id"];
    common::assert_pipeline_events(
        &board.app,
        board.org,
        board.unit,
        board.job.parse().unwrap(),
        &board.session,
        &[
            (
                "application_created",
                json!([applied]),
                json!([application["id"]]),
            ),
            (
                "applications_moved",
                json!([target, applied]),
                json!([application["id"]]),
            ),
        ],
    )
    .await;
    let signed_out = common::sign_out(
        &board.app.router,
        Some(&board.session),
        Some(common::ORIGIN),
    )
    .await;
    assert!(signed_out.status.is_success());
    assert_stream_ended(&mut body).await;
}

#[tokio::test]
async fn live_board_refuses_keys_and_resyncs_on_missing_or_invalid_cursors() {
    use tower::ServiceExt;
    let board = Board::new().await;
    let uri = format!("{}{}/pipeline/events", board.scope, board.job_path());
    let mut request = common::session_request("GET", &uri, None, None);
    request
        .headers_mut()
        .insert("authorization", "Bearer invalid".parse().unwrap());
    assert_eq!(
        board
            .app
            .router
            .clone()
            .oneshot(request)
            .await
            .unwrap()
            .status(),
        403
    );
    for suffix in ["", "?after=invalid"] {
        let request =
            common::session_request("GET", &format!("{uri}{suffix}"), Some(&board.session), None);
        let mut body = board
            .app
            .router
            .clone()
            .oneshot(request)
            .await
            .unwrap()
            .into_body();
        assert!(next_event(&mut body).await.contains("event: resync"));
    }
}

#[test]
fn live_board_write_inventory_tracks_the_openapi_contract() {
    use std::collections::BTreeSet;
    let api = serde_json::to_value(ats_api::openapi::document()).unwrap();
    let mut writes = BTreeSet::new();
    for (path, methods) in api["paths"].as_object().unwrap() {
        if path.contains("/applications")
            || path.contains("/stages")
            || path.ends_with("/erasure")
            || path.ends_with("/candidates/{candidate_id}/documents")
            || path.ends_with("/candidates/{candidate_id}")
        {
            for (method, operation) in methods.as_object().unwrap() {
                // A contract preview is not served, so it cannot write to a board.
                if operation["x-contract-only"] != true
                    && matches!(method.as_str(), "post" | "put" | "patch" | "delete")
                {
                    writes.insert(operation["operationId"].as_str().unwrap());
                }
            }
        }
    }
    assert_eq!(
        writes,
        BTreeSet::from([
            // Writes only the offer: no card shows it, so it sends no board event.
            "createOffer",
            // Writes the link and the retention activity date: no card shows either.
            "createSchedulingLink",
            "createPipelineApplication",
            // Stores a submission only: it reaches a board at its confirmation.
            "submitApplication",
            "movePipelineApplication",
            "movePipelineApplications",
            "createPipelineStage",
            "updatePipelineStage",
            "archivePipelineStage",
            "setScorecardPanel",
            // The card's authenticity warning follows the resume document.
            "selectResumeDocument",
            "uploadCandidateDocument",
            "submitScorecard",
            "putScorecardTemplate",
            "updateCandidate",
            "eraseCandidate",
            "erasePortalCandidate",
            // A screening session changes nothing a card shows, so it publishes no event.
            "startScreening",
            // Only queues the evaluation: the request itself changes nothing a card shows.
            "evaluateApplicationFit",
        ])
    );
}

#[tokio::test]
async fn live_board_candidate_edits_and_all_three_erasure_paths_invalidate_the_card() {
    use ats_core::ids::CandidateId;
    use ats_core::pipeline::events::{EventKind, Position, replay};
    use ats_core::privacy::{erasure::Erasure, sweep::sweep_organization};
    for path in ["staff", "portal", "retention"] {
        let board = Board::new().await;
        // Exercise immediate erasure. The default US fixture would correctly
        // schedule a request under its one-year legal hold instead.
        let mut tx = board.app.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
            .bind(board.org.to_string())
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("UPDATE business_units SET country_code = 'BR', currency_code = 'BRL', distance_unit = 'km' WHERE id = $1 AND organization_id = $2")
            .bind(board.unit.as_uuid()).bind(board.org.as_uuid()).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
        let card = board.add(85).await;
        let candidate = CandidateId::from_uuid(
            serde_json::from_value(card["candidate"]["id"].clone()).unwrap(),
        );
        let job = JobId::from_uuid(board.job.parse().unwrap());
        let second = board
            .call("POST", "/jobs", Some(json!({"title":"Second Canary"})))
            .await
            .json();
        let other: Uuid = serde_json::from_value(second["id"].clone()).unwrap();
        jobs_testing::set_job_status(
            &board.app.pool,
            JobId::from_uuid(other),
            JobStatus::Open,
            common::start_time(),
        )
        .await;
        let second_card = board
            .call(
                "POST",
                &format!("/jobs/{other}/applications"),
                Some(json!({"candidate_id":candidate})),
            )
            .await
            .json();
        let uri = format!("/candidates/{candidate}");
        let edited = board
            .call("PATCH", &uri, Some(json!({"full_name":"Updated Canary"})))
            .await;
        assert_eq!(edited.status, 200, "{}", edited.text);
        // The phone decides which resumes count for the card, so it is announced too.
        let phoned = board
            .call("PATCH", &uri, Some(json!({"phone":"+5511912345678"})))
            .await;
        assert_eq!(phoned.status, 200, "{}", phoned.text);
        let read = format!("{}/pipeline", board.job_path());
        let before = board.call("GET", &read, None).await.json();
        assert_eq!(
            before["stages"][0]["items"][0]["candidate"]["full_name"],
            "Updated Canary"
        );
        match path {
            "staff" => {
                let response = board
                    .call(
                        "POST",
                        &format!("{uri}/erasure"),
                        Some(json!({"confirm":true})),
                    )
                    .await;
                assert_eq!(response.status, 200, "{}", response.text);
            }
            "portal" => {
                let (_, token) = common::portal::insert_portal_session(
                    &board.app.pool,
                    board.org,
                    board.unit,
                    candidate,
                    "candidate-85@example.com",
                    common::start_time(),
                )
                .await;
                let response = common::portal::portal_call(
                    &board.app.router,
                    "POST",
                    "/v1/portal/erasure",
                    token.cookie_value(),
                    Some(json!({"confirm":true})),
                )
                .await;
                assert_eq!(response.status, 200, "{}", response.text);
            }
            _ => {
                let mut tx = board.app.pool.begin().await.unwrap();
                sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
                    .bind(board.org.to_string())
                    .execute(&mut *tx)
                    .await
                    .unwrap();
                sqlx::query("UPDATE candidates SET retention_until = '2000-01-01' WHERE id = $1 AND organization_id = $2")
                    .bind(candidate.as_uuid()).bind(board.org.as_uuid())
                    .execute(&mut *tx)
                    .await
                    .unwrap();
                tx.commit().await.unwrap();
                let erasure = Erasure::new(board.app.pool.clone(), testing::digest_keys());
                sweep_organization(&erasure, board.org, common::start_time())
                    .await
                    .unwrap();
            }
        }
        let after = board.call("GET", &read, None).await.json();
        let erased = &after["stages"][0]["items"][0]["candidate"];
        assert_eq!(erased["anonymized"], true, "{path}: {after}");
        assert!(erased["full_name"].is_null() && erased["email"].is_null());
        for (job_id, application) in [(job.as_uuid(), &card), (other, &second_card)] {
            let ids = json!([application["id"]]);
            common::assert_pipeline_events(
                &board.app,
                board.org,
                board.unit,
                job_id,
                &board.session,
                &[
                    (
                        "application_created",
                        json!([application["stage_id"]]),
                        ids.clone(),
                    ),
                    ("candidates_changed", json!([]), ids.clone()),
                    ("candidates_changed", json!([]), ids.clone()),
                    ("candidates_changed", json!([]), ids),
                ],
            )
            .await;
        }
        let rows = replay(
            &board.app.pool,
            board.org,
            job,
            Position::at_horizon(0),
            Position::at_horizon(i64::MAX),
            10,
        )
        .await
        .unwrap()
        .events;
        let changes: Vec<_> = rows
            .iter()
            .filter(|e| e.kind == EventKind::CandidatesChanged)
            .collect();
        assert_eq!(changes.len(), 3, "{path}");
        for event in changes {
            assert_eq!(json!(event.application_ids), json!([card["id"]]));
            assert!(event.stage_ids.is_empty());
        }
    }
}

#[tokio::test]
async fn live_board_rechecks_role_membership_revocation_and_idle_expiry() {
    check_access_window(ACCESS_WINDOW, false).await;
}

#[tokio::test]
async fn live_board_revocation_after_a_successful_guard_ends_within_one_check_interval() {
    check_access_window(ACCESS_WINDOW, true).await;
}

async fn check_access_window(window: std::time::Duration, short: bool) {
    use ats_api::app::{LayerConfig, router};
    use ats_api::live::LiveHub;
    use ats_core::pipeline::events::{CursorKeys, LiveSettings};
    use std::{sync::Arc, time::Duration};
    use tower::ServiceExt;
    let board = Board::new().await;
    let hub = LiveHub::for_tests(
        LiveSettings {
            check_interval: window,
            ..Default::default()
        },
        Arc::new(CursorKeys::for_tests(0x42)),
        board.app.clock.clone(),
        board.app.pool.clone(),
    );
    let subscriber = router(
        common::state(board.app.pool.clone())
            .with_clock(board.app.clock.clone())
            .with_live(hub.clone()),
        LayerConfig::default(),
    );
    let board_url = format!("{}{}/pipeline", board.scope, board.job_path());
    let other = testing::create_business_unit(&board.app.pool, board.org, "Remaining unit").await;
    for (case, statement) in [
        (
            "role",
            "UPDATE business_unit_memberships SET role = 'interviewer' WHERE user_id = $1 AND organization_id = $2 AND business_unit_id = $3",
        ),
        (
            "remove",
            "DELETE FROM business_unit_memberships WHERE user_id = $1 AND organization_id = $2 AND business_unit_id = $3",
        ),
        (
            "revoke",
            "UPDATE sessions SET revoked_at = now() WHERE user_id = $1 AND organization_id = $2",
        ),
        (if short { "signout" } else { "idle" }, ""),
    ] {
        let user = testing::insert_user(
            &board.app.pool,
            board.org,
            &format!("{case}@example.test"),
            OrgRole::Member,
            None,
        )
        .await;
        testing::insert_membership(
            &board.app.pool,
            board.org,
            user,
            other,
            BusinessUnitRole::Recruiter,
        )
        .await;
        let token = common::session_for(&board.app.pool, board.org, user).await;
        let uri = format!("{board_url}/events");
        let request = common::session_request("GET", &uri, Some(&token), None);
        assert_eq!(
            subscriber.clone().oneshot(request).await.unwrap().status(),
            404
        );
        testing::insert_membership(
            &board.app.pool,
            board.org,
            user,
            board.unit,
            BusinessUnitRole::Recruiter,
        )
        .await;

        if case == "idle" {
            board.app.clock.advance(Duration::from_secs(120));
        }
        let request =
            common::session_request("GET", &format!("{board_url}/events"), Some(&token), None);
        let response = subscriber.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), 200);
        let mut body = response.into_body();
        assert!(next_event(&mut body).await.contains("event: resync"));
        let mut checked = hub.guard_checks();
        if short {
            tokio::time::timeout(Duration::from_secs(10), checked.changed())
                .await
                .unwrap()
                .unwrap();
        }
        if case == "signout" {
            let result =
                common::sign_out(&board.app.router, Some(&token), Some(common::ORIGIN)).await;
            assert!(result.status.is_success());
        } else if case == "idle" {
            hub.poll_once().await.unwrap();
            hub.spawn();
            board.add(90).await;
            assert!(
                next_event(&mut body)
                    .await
                    .contains("event: application_created")
            );
            let mut request = common::session_request("GET", &board_url, Some(&token), None);
            request
                .headers_mut()
                .insert("x-veytor-background", "1".parse().unwrap());
            assert_eq!(common::send(&board.app.router, request).await.status, 200);
            board.app.clock.advance(
                ats_core::auth::SessionSettings::DEFAULT_IDLE_TIMEOUT - Duration::from_secs(120),
            );
        } else {
            let mut tx = board.app.pool.begin().await.unwrap();
            sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
                .bind(board.org.to_string())
                .execute(&mut *tx)
                .await
                .unwrap();
            let update = sqlx::query(statement)
                .bind(user.as_uuid())
                .bind(board.org.as_uuid());
            let update = if case == "revoke" {
                update
            } else {
                update.bind(board.unit.as_uuid())
            };
            let changed = update.execute(&mut *tx).await.unwrap();
            assert_eq!(changed.rows_affected(), 1);
            let role: String = sqlx::query_scalar("SELECT role FROM business_unit_memberships WHERE organization_id = $1 AND user_id = $2 AND business_unit_id = $3")
                .bind(board.org.as_uuid()).bind(user.as_uuid()).bind(other.as_uuid()).fetch_one(&mut *tx).await.unwrap();
            assert_eq!(role, "recruiter");
            tx.commit().await.unwrap();
        }
        let deadline = tokio::time::Instant::now() + window;
        tokio::time::timeout_at(deadline, assert_stream_ended(&mut body))
            .await
            .expect("one authorization window");
        assert!(tokio::time::Instant::now() <= deadline);
        use http_body_util::BodyExt;
        assert!(
            tokio::time::timeout(window, body.frame())
                .await
                .unwrap()
                .is_none()
        );
    }
    hub.shutdown();
}

fn stream_router(
    board: &Board,
    settings: ats_core::pipeline::events::LiveSettings,
) -> (axum::Router, std::sync::Arc<ats_api::live::LiveHub>) {
    use ats_api::app::{LayerConfig, router};
    use ats_core::pipeline::events::CursorKeys;
    let hub = ats_api::live::LiveHub::for_tests(
        settings,
        std::sync::Arc::new(CursorKeys::for_tests(0x42)),
        board.app.clock.clone(),
        board.app.pool.clone(),
    );
    (
        router(
            common::state(board.app.pool.clone())
                .with_clock(board.app.clock.clone())
                .with_live(hub.clone()),
            LayerConfig::default(),
        ),
        hub,
    )
}

#[tokio::test]
async fn live_board_archival_ends_owner_access_and_hides_the_unit() {
    use tower::ServiceExt;
    let board = Board::new().await;
    let (subscriber, _hub) = stream_router(
        &board,
        ats_core::pipeline::events::LiveSettings {
            check_interval: ACCESS_WINDOW,
            ..Default::default()
        },
    );
    let board_url = format!("{}{}/pipeline", board.scope, board.job_path());
    let owner = board.session.clone();
    let uri = format!("{board_url}/events");
    let request = || common::session_request("GET", &uri, Some(&owner), None);
    let mut body = subscriber
        .clone()
        .oneshot(request())
        .await
        .unwrap()
        .into_body();
    assert!(next_event(&mut body).await.contains("event: resync"));
    let mut tx = board.app.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(board.org.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE business_units SET archived_at = now() WHERE organization_id = $1 AND id = $2",
    )
    .bind(board.org.as_uuid())
    .bind(board.unit.as_uuid())
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_stream_ended(&mut body).await;
    assert_eq!(subscriber.oneshot(request()).await.unwrap().status(), 404);
}

#[tokio::test]
async fn live_board_resyncs_over_the_replay_limit_and_discards_buffered_data_on_revocation() {
    use ats_core::pipeline::events::{LiveSettings, Poll, Position};
    use tower::ServiceExt;
    let board = Board::new().await;
    let (subscriber, hub) = stream_router(
        &board,
        LiveSettings {
            check_interval: ACCESS_WINDOW,
            ..Default::default()
        },
    );
    let job = JobId::from_uuid(board.job.parse().unwrap());
    let mut tx = board.app.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(board.org.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    let rows: Vec<(i64, i64)> = sqlx::query_as(
        "INSERT INTO pipeline_events (organization_id,business_unit_id,job_id,kind)
      SELECT $1,$2,$3,'stages_changed' FROM generate_series(1,1001) RETURNING tx_id,id",
    )
    .bind(board.org.as_uuid())
    .bind(board.unit.as_uuid())
    .bind(job.as_uuid())
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let (tx_id, id) = *rows.iter().min().unwrap();
    hub.record_poll(Poll {
        horizon: tx_id + 1,
        ..Default::default()
    });
    let request = |position| {
        let cursor = hub.seal(board.org, job, position);
        let uri = format!(
            "{}{}/pipeline/events?after={cursor}",
            board.scope,
            board.job_path()
        );
        common::session_request("GET", &uri, Some(&board.session), None)
    };
    let mut excess = subscriber
        .clone()
        .oneshot(request(Position::at_horizon(tx_id)))
        .await
        .unwrap()
        .into_body();
    assert!(next_event(&mut excess).await.contains("event: resync"));
    drop(excess);
    let mut full = subscriber
        .oneshot(request(Position { tx_id, id }))
        .await
        .unwrap()
        .into_body();
    assert!(
        next_event(&mut full)
            .await
            .contains("event: stages_changed")
    );
    let response = common::sign_out(
        &board.app.router,
        Some(&board.session),
        Some(common::ORIGIN),
    )
    .await;
    assert!(response.status.is_success());
    // No receiver progress until the guard has ended the full replay.
    tokio::time::timeout(ACCESS_WINDOW, async {
        while hub.open_streams() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_stream_ended(&mut full).await;
}

#[tokio::test]
async fn live_board_http_limits_count_distinct_sessions_and_users() {
    use ats_core::pipeline::events::LiveSettings;
    use tower::ServiceExt;
    let board = Board::new().await;
    let (router, _hub) = stream_router(
        &board,
        LiveSettings {
            max_per_user: 1,
            max_per_organization: 2,
            ..Default::default()
        },
    );
    let uri = format!("{}{}/pipeline/events", board.scope, board.job_path());
    let mut streams = Vec::new();
    for (index, expected) in [(1, 200), (2, 200), (3, 429)] {
        let user = testing::insert_user(
            &board.app.pool,
            board.org,
            &format!("owner-{index}@example.test"),
            OrgRole::Owner,
            None,
        )
        .await;
        for status in [expected, 429] {
            let token = common::session_for(&board.app.pool, board.org, user).await;
            let request = common::session_request("GET", &uri, Some(&token), None);
            let response = router.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), status);
            streams.push(response);
        }
    }
}

#[tokio::test]
async fn live_board_counts_open_bodies_and_returns_retry_after_on_the_sixth() {
    use tower::ServiceExt;
    let board = Board::new().await;
    let uri = format!("{}{}/pipeline/events", board.scope, board.job_path());
    let mut streams = Vec::new();
    for _ in 0..5 {
        let request = common::session_request("GET", &uri, Some(&board.session), None);
        let response = board.app.router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), 200);
        let mut body = response.into_body();
        let control = next_event(&mut body).await;
        assert!(control.contains("event: resync") && control.contains("data: {}"));
        streams.push(body);
    }
    let sixth = board
        .call(
            "GET",
            &format!("{}/pipeline/events", board.job_path()),
            None,
        )
        .await;
    assert_eq!(sixth.status, 429);
    assert_eq!(sixth.headers["retry-after"], "10");
    assert_eq!(sixth.json()["type"], "urn:talvoro:problem:too-many-streams");
    drop(streams);
    board.app.background.idle().await;
}

#[tokio::test]
async fn live_board_background_marker_only_suppresses_idle_extension_on_get() {
    use ats_core::auth::SessionSettings;
    use std::time::Duration;
    const NEW: Option<&str> = Some("x-veytor-background");
    const OLD: Option<&str> = Some("x-talvoro-background");
    for (method, background, survives, members) in [
        ("GET", NEW, false, false),
        ("GET", NEW, false, true),
        ("GET", OLD, false, false),
        ("GET", None, true, true),
        ("GET", None, true, false),
        ("POST", NEW, true, false),
    ] {
        let board = Board::new().await;
        board.app.clock.advance(Duration::from_secs(120));
        let mut request = if method == "POST" {
            common::session_request(
                method,
                &format!("{}/candidates", board.scope),
                Some(&board.session),
                Some(&json!({"full_name":"Activity Example","email":"activity@example.test"})),
            )
        } else if members {
            common::session_request(
                method,
                &format!("{}/members", board.scope),
                Some(&board.session),
                None,
            )
        } else {
            common::session_request(
                method,
                &format!("{}{}/pipeline", board.scope, board.job_path()),
                Some(&board.session),
                None,
            )
        };
        if let Some(name) = background {
            request.headers_mut().insert(name, "1".parse().unwrap());
        }
        let response = common::send(&board.app.router, request).await;
        assert!(response.status.is_success(), "{}", response.text);
        board
            .app
            .clock
            .advance(SessionSettings::DEFAULT_IDLE_TIMEOUT - Duration::from_secs(120));
        let me = common::me(&board.app.router, &board.session).await;
        assert_eq!(
            me.status,
            if survives { 200 } else { 401 },
            "{method} background={background:?}"
        );
    }
}

#[tokio::test]
async fn live_board_cancelled_poll_releases_the_only_connection_under_a_table_lock() {
    use ats_core::pipeline::events::{Position, poll_after};
    use std::time::Duration;
    let board = Board::new().await;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with(board.app.test_db.connect_options())
        .await
        .unwrap();
    let mut blocker = board.app.pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE pipeline_events IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *blocker)
        .await
        .unwrap();
    let worker = pool.clone();
    let task = tokio::spawn(async move { poll_after(&worker, Position::at_horizon(0)).await });
    tokio::time::timeout(Duration::from_secs(4),async {
        loop {
            let waiting: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_locks WHERE database = (SELECT oid FROM pg_database WHERE datname = current_database()) AND relation = 'pipeline_events'::regclass AND NOT granted)").fetch_one(&mut *blocker).await.unwrap();
            if waiting { break; }
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    // Keep the lock until the same one-slot pool becomes usable again.
    let value: i32 = tokio::time::timeout(
        Duration::from_secs(8),
        sqlx::query_scalar("SELECT 1").fetch_one(&pool),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(value, 1);
    blocker.rollback().await.unwrap();
    poll_after(&pool, Position::at_horizon(0)).await.unwrap();
    pool.close().await;
}

#[tokio::test]
async fn live_board_held_horizon_recovers_and_mid_batch_reconnect_replays_both_kinds() {
    use std::time::Duration;
    use tower::ServiceExt;
    let board = Board::new().await;
    let (router, hub) = stream_router(&board, Default::default());
    let job = JobId::from_uuid(board.job.parse().unwrap());
    let mut hold = board.app.pool.begin().await.unwrap();
    sqlx::query("SELECT pg_current_xact_id()")
        .execute(&mut *hold)
        .await
        .unwrap();
    hub.poll_once().await.unwrap();
    let cursor = hub.seal(board.org, job, hub.delivered());
    let uri = format!(
        "{}{}/pipeline/events?after={cursor}",
        board.scope,
        board.job_path()
    );
    let request = || common::session_request("GET", &uri, Some(&board.session), None);
    let mut body = router.clone().oneshot(request()).await.unwrap().into_body();
    let mut tx = board.app.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(board.org.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO pipeline_events (organization_id,business_unit_id,job_id,kind,created_at)
        VALUES ($1,$2,$3,'stages_changed',now()-interval '10 seconds'),
               ($1,$2,$3,'candidates_changed',now()-interval '10 seconds')",
    )
    .bind(board.org.as_uuid())
    .bind(board.unit.as_uuid())
    .bind(job.as_uuid())
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let held = hub.poll_once().await.unwrap();
    assert!(held.events.is_empty());
    assert!(next_event(&mut body).await.contains("event: delayed"));
    hold.rollback().await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        let mut tick = tokio::time::interval(Duration::from_millis(50));
        loop {
            tick.tick().await;
            if !hub.poll_once().await.unwrap().events.is_empty() {
                break;
            }
        }
    })
    .await
    .unwrap();
    let first = next_event(&mut body).await;
    assert!(first.contains("event: stages_changed"));
    assert!(!first.lines().any(|line| line.starts_with("id:")));
    let mut resumed = router.oneshot(request()).await.unwrap().into_body();
    assert!(
        next_event(&mut body)
            .await
            .contains("event: candidates_changed")
    );
    assert!(next_event(&mut body).await.contains("event: live"));
    // A commit while the new stream drains replay belongs to its live queue.
    let application = board.add(97).await;
    assert!(
        next_event(&mut resumed)
            .await
            .contains("event: stages_changed")
    );
    tokio::time::timeout(Duration::from_secs(10), async {
        let mut tick = tokio::time::interval(Duration::from_millis(50));
        loop {
            tick.tick().await;
            if !hub.poll_once().await.unwrap().events.is_empty() {
                break;
            }
        }
    })
    .await
    .unwrap();
    assert!(
        next_event(&mut resumed)
            .await
            .contains("event: candidates_changed")
    );
    assert!(
        next_event(&mut resumed)
            .await
            .contains(application["id"].as_str().unwrap())
    );
}

#[tokio::test]
async fn live_board_mid_read_commit_is_after_the_snapshot_cursor() {
    use ats_core::pipeline::events::{CursorKeys, Position, replay};
    let board = Board::new().await;
    let card = board.add(43).await;
    let job = JobId::from_uuid(board.job.parse().unwrap());
    let mut writer = board.app.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(board.org.to_string())
        .execute(&mut *writer)
        .await
        .unwrap();
    sqlx::query("LOCK TABLE applications IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *writer)
        .await
        .unwrap();
    let uri = format!("{}{}/pipeline", board.scope, board.job_path());
    let router = board.app.router.clone();
    let session = board.session.clone();
    let reader = tokio::spawn(async move { call(&router, "GET", &uri, &session, None).await });
    tokio::time::timeout(std::time::Duration::from_secs(5),async {
        loop {
            let waiting: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_locks WHERE database = (SELECT oid FROM pg_database WHERE datname = current_database()) AND relation = 'applications'::regclass AND NOT granted)").fetch_one(&mut *writer).await.unwrap();
            if waiting {break;}
            tokio::task::yield_now().await;
        }
    }).await.unwrap();
    let candidate: Uuid = serde_json::from_value(card["candidate"]["id"].clone()).unwrap();
    let application: Uuid = serde_json::from_value(card["id"].clone()).unwrap();
    sqlx::query("UPDATE candidates SET full_name = 'Mid-read Canary' WHERE organization_id = $1 AND business_unit_id = $2 AND id = $3")
        .bind(board.org.as_uuid()).bind(board.unit.as_uuid()).bind(candidate).execute(&mut *writer).await.unwrap();
    sqlx::query("INSERT INTO pipeline_events (organization_id,business_unit_id,job_id,kind,application_ids) VALUES ($1,$2,$3,'candidates_changed',ARRAY[$4]::uuid[])")
        .bind(board.org.as_uuid()).bind(board.unit.as_uuid()).bind(job.as_uuid()).bind(application).execute(&mut *writer).await.unwrap();
    writer.commit().await.unwrap();
    let read = reader.await.unwrap().json();
    assert_eq!(
        read["stages"][0]["items"][0]["candidate"]["full_name"],
        "Candidate 43"
    );
    let cursor = CursorKeys::for_tests(0x42)
        .open(board.org, job, read["events_position"].as_str().unwrap())
        .unwrap();
    let rows = replay(
        &board.app.pool,
        board.org,
        job,
        cursor,
        Position::at_horizon(i64::MAX),
        1001,
    )
    .await
    .unwrap();
    let change = rows.events.last().unwrap();
    assert_eq!(change.kind.as_str(), "candidates_changed");
    assert_eq!(change.application_ids, [application]);
}

#[tokio::test]
async fn live_board_two_authorized_tenants_receive_only_their_own_writes() {
    use ats_core::pipeline::events::{Poll, Position, replay};
    use tower::ServiceExt;
    let board = Board::new().await;
    let card = board.add(19).await;
    let (org, unit) = testing::create_organization(&board.app.pool, "other-live").await;
    let owner = testing::insert_user(
        &board.app.pool,
        org,
        "peer-owner@example.test",
        OrgRole::Owner,
        None,
    )
    .await;
    let session = common::session_for(&board.app.pool, org, owner).await;
    let jobs = format!("/v1/business-units/{unit}/jobs");
    let created = call(
        &board.app.router,
        "POST",
        &jobs,
        &session,
        Some(json!({"title":"Other tenant"})),
    )
    .await
    .json();
    let other_job: Uuid = serde_json::from_value(created["id"].clone()).unwrap();
    let (router, hub) = stream_router(&board, Default::default());
    let mut bodies = Vec::new();
    for (path, token) in [
        (
            format!("{}{}/pipeline/events", board.scope, board.job_path()),
            &board.session,
        ),
        (format!("{jobs}/{other_job}/pipeline/events"), &session),
    ] {
        let request = common::session_request("GET", &path, Some(token), None);
        let response = router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), 200);
        let mut body = response.into_body();
        assert!(next_event(&mut body).await.contains("event: resync"));
        bodies.push(body);
    }
    let stages = board
        .call("GET", &format!("{}/stages", board.job_path()), None)
        .await
        .json();
    let moved = board
        .call(
            "POST",
            &format!("/applications/{}/move-stage", card["id"].as_str().unwrap()),
            Some(json!({
                "from_stage_id":card["stage_id"],"to_stage_id":stages["items"][1]["id"],
                "expected_revision":0
            })),
        )
        .await;
    assert_eq!(moved.status, 200);
    let changed = call(
        &board.app.router,
        "POST",
        &format!("{jobs}/{other_job}/stages"),
        &session,
        Some(json!({"name":"Other Canary","after_stage_id":null})),
    )
    .await;
    assert_eq!(changed.status, 201, "{}", changed.text);
    let mut events = Vec::new();
    for (tenant, job) in [(board.org, board.job.parse().unwrap()), (org, other_job)] {
        let mut rows = replay(
            &board.app.pool,
            tenant,
            JobId::from_uuid(job),
            Position::at_horizon(0),
            Position::at_horizon(i64::MAX),
            1001,
        )
        .await
        .unwrap();
        events.push(rows.events.pop().unwrap());
    }
    let horizon = events.last().unwrap().position.tx_id + 1;
    hub.record_poll(Poll {
        events,
        horizon,
        ..Default::default()
    });
    let first = next_event(&mut bodies[0]).await;
    let second = next_event(&mut bodies[1]).await;
    assert!(
        first.contains("event: applications_moved") && first.contains(card["id"].as_str().unwrap())
    );
    assert!(second.contains("event: stages_changed") && second.contains(&other_job.to_string()));
    assert!(!second.contains(card["id"].as_str().unwrap()));
    assert!(first.lines().any(|line| line.starts_with("id:")));
    assert!(second.lines().any(|line| line.starts_with("id:")));
}

// PostgreSQL's snapshot horizon is cluster-wide. A concurrent transaction
// in another database can hold back an already committed fixture. Observe
// readability through the writer pool without advancing the supervisor.
async fn wait_for_readable_event(
    pool: &sqlx::PgPool,
    after: ats_core::pipeline::events::Position,
    kind: ats_core::pipeline::events::EventKind,
) {
    use std::time::Duration;
    tokio::time::timeout(Duration::from_secs(10), async {
        let mut tick = tokio::time::interval(Duration::from_millis(25));
        loop {
            tick.tick().await;
            let poll = ats_core::pipeline::events::poll_after(pool, after)
                .await
                .unwrap();
            if poll.events.iter().any(|event| event.kind == kind) {
                return;
            }
        }
    })
    .await
    .expect("committed event below the snapshot horizon");
}

#[tokio::test]
async fn live_board_supervisor_recovers_from_a_blocked_connection() {
    supervisor_recovery(false).await;
}

#[tokio::test]
async fn live_board_supervisor_recovers_from_a_panicked_child() {
    supervisor_recovery(true).await;
}

async fn supervisor_recovery(crash: bool) {
    use std::time::Duration;
    use tower::ServiceExt;
    let board = Board::new().await;
    use ats_core::pipeline::events::{EventKind, Position};
    let card = board.add(79).await;
    wait_for_readable_event(
        &board.app.pool,
        Position::at_horizon(0),
        EventKind::ApplicationCreated,
    )
    .await;
    let read = board
        .call("GET", &format!("{}/pipeline", board.job_path()), None)
        .await
        .json();
    use ats_api::{
        app::{LayerConfig, router},
        live::LiveHub,
    };
    use ats_core::pipeline::events::CursorKeys;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };
    let armed = Arc::new(AtomicBool::new(false));
    let (entered, mut attempts) = tokio::sync::mpsc::unbounded_channel();
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let poll_pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .after_connect({
            let armed = armed.clone();
            let gate = gate.clone();
            let entered = entered.clone();
            move |_, _| {
                let armed = armed.clone();
                let gate = gate.clone();
                let entered = entered.clone();
                Box::pin(async move {
                    if armed.load(Ordering::SeqCst) {
                        entered.send(false).unwrap();
                        let _permit = gate.acquire().await.unwrap();
                    }
                    Ok(())
                })
            }
        })
        .before_acquire({
            let armed = armed.clone();
            let gate = gate.clone();
            let mut_crash = AtomicBool::new(crash);
            move |_, _| {
                let active = armed.load(Ordering::SeqCst);
                let terminate = active && mut_crash.swap(false, Ordering::SeqCst);
                let gate = gate.clone();
                let entered = entered.clone();
                Box::pin(async move {
                    if active {
                        entered.send(terminate).unwrap();
                        assert!(!terminate, "injected failure of the poll child");
                        let _permit = gate.acquire().await.unwrap();
                    }
                    Ok(true)
                })
            }
        })
        .connect_with(board.app.test_db.connect_options())
        .await
        .unwrap();
    let hub = LiveHub::new(
        ats_core::pipeline::events::LiveSettings {
            delayed_threshold: Duration::from_millis(500),
            poll_interval: Duration::from_millis(50),
            ..Default::default()
        },
        Arc::new(CursorKeys::for_tests(0x42)),
        board.app.clock.clone(),
        poll_pool,
    );
    let router = router(
        common::state(board.app.pool.clone())
            .with_clock(board.app.clock.clone())
            .with_live(hub.clone()),
        LayerConfig::default(),
    );
    hub.poll_once().await.unwrap();
    let before = hub.delivered();
    let job = JobId::from_uuid(board.job.parse().unwrap());
    let cursor = hub.seal(board.org, job, before);
    let uri = format!(
        "{}{}/pipeline/events?after={cursor}",
        board.scope,
        board.job_path()
    );
    let mut body = router
        .oneshot(common::session_request(
            "GET",
            &uri,
            Some(&board.session),
            None,
        ))
        .await
        .unwrap()
        .into_body();
    armed.store(true, Ordering::SeqCst);
    hub.spawn();
    let limit = Duration::from_secs(5);
    if crash {
        assert_eq!(
            tokio::time::timeout(limit, attempts.recv()).await.unwrap(),
            Some(true)
        );
    }
    assert_eq!(
        tokio::time::timeout(limit, attempts.recv()).await.unwrap(),
        Some(false)
    );
    assert!(next_event(&mut body).await.contains("event: delayed"));
    let moved = board
        .call(
            "POST",
            &format!("/applications/{}/move-stage", card["id"].as_str().unwrap()),
            Some(json!({
                "from_stage_id":read["stages"][0]["stage"]["id"],
                "to_stage_id":read["stages"][1]["stage"]["id"],
                "expected_revision":0
            })),
        )
        .await;
    assert_eq!(moved.status, 200, "{}", moved.text);
    wait_for_readable_event(&board.app.pool, before, EventKind::ApplicationsMoved).await;
    assert_eq!(hub.delivered(), before);
    armed.store(false, Ordering::SeqCst);
    gate.add_permits(1);
    let change = next_event(&mut body).await;
    assert!(
        change.contains("event: applications_moved")
            && change.contains(card["id"].as_str().unwrap()),
        "{change}"
    );
    assert!(next_event(&mut body).await.contains("event: live"));
    let later = board.add(80).await;
    let event = next_event(&mut body).await;
    assert!(
        event.contains("event: application_created")
            && event.contains(later["id"].as_str().unwrap()),
        "{event}"
    );
    hub.shutdown();
}

#[tokio::test]
async fn live_board_supervisor_restarts_a_cancelled_poll_without_losing_a_move() {
    use std::time::Duration;
    use tower::ServiceExt;
    let board = Board::new().await;
    use ats_core::pipeline::events::{EventKind, Position};
    let card = board.add(79).await;
    wait_for_readable_event(
        &board.app.pool,
        Position::at_horizon(0),
        EventKind::ApplicationCreated,
    )
    .await;
    let read = board
        .call("GET", &format!("{}/pipeline", board.job_path()), None)
        .await
        .json();
    let (router, hub) = stream_router(
        &board,
        ats_core::pipeline::events::LiveSettings {
            delayed_threshold: Duration::from_millis(500),
            poll_interval: Duration::from_millis(50),
            ..Default::default()
        },
    );
    hub.poll_once().await.unwrap();
    let before = hub.delivered();
    let job = JobId::from_uuid(board.job.parse().unwrap());
    let cursor = hub.seal(board.org, job, before);
    let uri = format!(
        "{}{}/pipeline/events?after={cursor}",
        board.scope,
        board.job_path()
    );
    let mut body = router
        .oneshot(common::session_request(
            "GET",
            &uri,
            Some(&board.session),
            None,
        ))
        .await
        .unwrap()
        .into_body();
    let moved = board
        .call(
            "POST",
            &format!("/applications/{}/move-stage", card["id"].as_str().unwrap()),
            Some(json!({
                "from_stage_id":read["stages"][0]["stage"]["id"],
                "to_stage_id":read["stages"][1]["stage"]["id"],
                "expected_revision":0
            })),
        )
        .await;
    assert_eq!(moved.status, 200, "{}", moved.text);
    wait_for_readable_event(&board.app.pool, before, EventKind::ApplicationsMoved).await;
    let mut blocker = board.app.pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE pipeline_events IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *blocker)
        .await
        .unwrap();
    hub.spawn();
    assert!(next_event(&mut body).await.contains("event: delayed"));
    assert_eq!(hub.delivered(), before);
    // Cancel only the query waiting for our exclusive lock in this test database.
    let waiting = "SELECT pid, waitstart::text FROM pg_locks
        WHERE database = (SELECT oid FROM pg_database WHERE datname = current_database())
        AND relation = 'pipeline_events'::regclass AND NOT granted
        AND pg_backend_pid() = ANY(pg_blocking_pids(pid)) AND waitstart IS NOT NULL";
    // `delayed` can arrive before the poll query reaches the lock, so wait for it.
    let first: (i32, String) = tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            let poll = sqlx::query_as(waiting)
                .fetch_optional(&mut *blocker)
                .await
                .unwrap();
            if let Some(poll) = poll {
                break poll;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let cancelled: bool = sqlx::query_scalar("SELECT pg_cancel_backend($1)")
        .bind(first.0)
        .fetch_one(&mut *blocker)
        .await
        .unwrap();
    assert!(cancelled);
    // Keep the lock until a replacement poll reaches it. Otherwise the first
    // statement could complete before PostgreSQL processes the cancellation.
    tokio::time::timeout(Duration::from_secs(4), async {
        loop {
            let next: Option<(i32, String)> = sqlx::query_as(waiting)
                .fetch_optional(&mut *blocker)
                .await
                .unwrap();
            if next.is_some_and(|attempt| attempt != first) {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(hub.delivered(), before);
    blocker.rollback().await.unwrap();
    let change = next_event(&mut body).await;
    assert!(change.contains("event: applications_moved"), "{change}");
    assert!(change.contains(card["id"].as_str().unwrap()));
    assert!(next_event(&mut body).await.contains("event: live"));
    hub.shutdown();
}

#[tokio::test]
async fn live_board_quiet_cursor_survives_retention_but_outage_gap_resyncs_without_rows() {
    use ats_core::pipeline::events;
    use std::time::Duration;
    use tower::ServiceExt;
    let board = Board::new().await;
    let (router, hub) = stream_router(
        &board,
        events::LiveSettings {
            keep_alive: Duration::from_millis(200),
            ..Default::default()
        },
    );
    let job = JobId::from_uuid(board.job.parse().unwrap());
    hub.poll_once().await.unwrap();
    let old = hub.delivered();
    let open = |position| {
        let cursor = hub.seal(board.org, job, position);
        let uri = format!(
            "{}{}/pipeline/events?after={cursor}",
            board.scope,
            board.job_path()
        );
        router.clone().oneshot(common::session_request(
            "GET",
            &uri,
            Some(&board.session),
            None,
        ))
    };
    board.add(80).await;
    wait_for_readable_event(&board.app.pool, old, events::EventKind::ApplicationCreated).await;
    let poll = hub.poll_once().await.unwrap();
    assert!(poll.horizon > old.tx_id);
    let current = hub.delivered();
    let mut quiet = open(current).await.unwrap().into_body();
    // The stream is past its replay once it sends a frame: a sweep before that would resync it.
    let connected = next_frame(&mut quiet).await;
    assert!(connected.starts_with("id: "), "{connected}");
    // The sweep must pass the position the stream opened at, so that the keep-alive of the
    // connect cannot stand for one sent after it: let the horizon move on first.
    let later: i64 = sqlx::query_scalar("SELECT pg_current_xact_id()::text::bigint")
        .fetch_one(&board.app.pool)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        while hub.delivered().tx_id <= later {
            hub.poll_once().await.unwrap();
        }
    })
    .await
    .expect("a horizon past the transaction");
    sqlx::query("INSERT INTO pipeline_event_horizons VALUES (now() - interval '16 minutes', $1)")
        .bind(hub.delivered().tx_id)
        .execute(&board.app.pool)
        .await
        .unwrap();
    assert!(events::sweep(&board.app.pool).await.unwrap() > 0);
    hub.poll_once().await.unwrap();
    sqlx::query("UPDATE pipeline_event_horizons SET sampled_at = sampled_at - interval '2 hours'")
        .execute(&board.app.pool)
        .await
        .unwrap();
    events::sweep(&board.app.pool).await.unwrap();
    let replay = events::replay(&board.app.pool, board.org, job, old, hub.delivered(), 1001)
        .await
        .unwrap();
    assert!(replay.events.is_empty());
    assert!(replay.frontier > old.tx_id);
    assert!(replay.frontier > current.tx_id);
    // Keep-alives sent before the sweep may still wait: read on to one whose position the
    // sweep has not passed.
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let keep = next_frame(&mut quiet).await;
            assert!(keep.contains("id: ") && !keep.contains("resync"), "{keep}");
            let cursor = keep.strip_prefix("id: ").unwrap().trim_end();
            let position = hub.open(board.org, job, cursor).expect("a cursor");
            if position.tx_id >= replay.frontier {
                break;
            }
        }
    })
    .await
    .expect("a keep-alive at or above the sweep frontier");
    let mut stale = open(old).await.unwrap().into_body();
    assert!(next_event(&mut stale).await.contains("event: resync"));
    hub.shutdown();
}

#[tokio::test]
async fn live_board_quiet_stream_sends_its_position_at_once_without_passing_an_unsent_event() {
    use ats_core::pipeline::events::{EventKind, LiveSettings};
    use std::time::Duration;
    use tower::ServiceExt;
    let board = Board::new().await;
    // No later keep-alive falls within the frame deadline: only the first can.
    let (router, hub) = stream_router(
        &board,
        LiveSettings {
            keep_alive: Duration::from_secs(3600),
            ..Default::default()
        },
    );
    let job = JobId::from_uuid(board.job.parse().unwrap());
    hub.poll_once().await.unwrap();
    let start = hub.delivered();
    let card = board.add(98).await;
    wait_for_readable_event(&board.app.pool, start, EventKind::ApplicationCreated).await;
    hub.poll_once().await.unwrap();
    let delivered = hub.delivered();
    let read = board
        .call("GET", &format!("{}/pipeline", board.job_path()), None)
        .await
        .json();
    let moved = board
        .call(
            "POST",
            &format!("/applications/{}/move-stage", card["id"].as_str().unwrap()),
            Some(json!({
                "from_stage_id": read["stages"][0]["stage"]["id"],
                "to_stage_id": read["stages"][1]["stage"]["id"],
                "expected_revision": 0
            })),
        )
        .await;
    assert_eq!(moved.status, 200, "{}", moved.text);
    // Committed, but not yet delivered by the hub.
    wait_for_readable_event(&board.app.pool, delivered, EventKind::ApplicationsMoved).await;
    let open = |cursor: String| {
        let uri = format!(
            "{}{}/pipeline/events?after={cursor}",
            board.scope,
            board.job_path()
        );
        router.clone().oneshot(common::session_request(
            "GET",
            &uri,
            Some(&board.session),
            None,
        ))
    };
    let mut quiet = open(hub.seal(board.org, job, delivered))
        .await
        .unwrap()
        .into_body();
    let first = next_frame(&mut quiet).await;
    let cursor = first
        .strip_prefix("id: ")
        .and_then(|rest| rest.strip_suffix("\n\n"))
        .unwrap_or_else(|| panic!("not an id-only keep-alive: {first:?}"));
    assert_eq!(hub.open(board.org, job, cursor), Some(delivered));
    drop(quiet);
    hub.poll_once().await.unwrap();
    let mut resumed = open(cursor.to_owned()).await.unwrap().into_body();
    let change = next_event(&mut resumed).await;
    assert!(
        change.contains("event: applications_moved")
            && change.contains(card["id"].as_str().unwrap()),
        "{change}"
    );
    hub.shutdown();
}

#[tokio::test]
async fn live_board_guard_expires_even_when_the_only_connection_is_held() {
    use ats_api::app::{LayerConfig, router};
    use std::time::Duration;
    use tower::ServiceExt;
    let board = Board::new().await;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with(board.app.test_db.connect_options())
        .await
        .unwrap();
    let (_, hub) = stream_router(
        &board,
        ats_core::pipeline::events::LiveSettings {
            check_interval: Duration::from_millis(500),
            ..Default::default()
        },
    );
    let subscriber = router(
        common::state(pool.clone())
            .with_clock(board.app.clock.clone())
            .with_live(hub.clone()),
        LayerConfig::default(),
    );
    let uri = format!("{}{}/pipeline/events", board.scope, board.job_path());
    let mut body = subscriber
        .oneshot(common::session_request(
            "GET",
            &uri,
            Some(&board.session),
            None,
        ))
        .await
        .unwrap()
        .into_body();
    assert!(next_event(&mut body).await.contains("event: resync"));
    let held = pool.acquire().await.unwrap();
    hub.evaluate_delay(Some(60.0), true);
    tokio::time::timeout(Duration::from_secs(2), async {
        while hub.open_streams() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("guard must expire before pool acquisition");
    assert_stream_ended(&mut body).await;
    drop(held);
    pool.close().await;
}

#[tokio::test]
async fn live_board_automatic_session_drawer_and_column_reads_preserve_idle_expiry() {
    use ats_core::auth::SessionSettings;
    use std::time::Duration;
    let board = Board::new().await;
    let card = board.add(81).await;
    let job = format!("{}{}", board.scope, board.job_path());
    let detail = format!(
        "{}/applications/{}",
        board.scope,
        card["id"].as_str().unwrap()
    );
    board.app.clock.advance(Duration::from_secs(120));
    for path in [
        "/v1/me".to_owned(),
        format!("{}/members", board.scope),
        format!("{job}/pipeline"),
        format!("{job}/stages?include_archived=true"),
        format!(
            "{job}/applications?stage_id={}",
            card["stage_id"].as_str().unwrap()
        ),
        format!("{detail}/scorecards"),
        detail,
    ] {
        let mut request = common::session_request("GET", &path, Some(&board.session), None);
        request
            .headers_mut()
            .insert("x-veytor-background", "1".parse().unwrap());
        let response = common::send(&board.app.router, request).await;
        assert_eq!(response.status, 200, "{path}: {}", response.text);
    }
    board
        .app
        .clock
        .advance(SessionSettings::DEFAULT_IDLE_TIMEOUT - Duration::from_secs(120));
    assert_eq!(
        common::me(&board.app.router, &board.session).await.status,
        401
    );
}

#[tokio::test]
async fn live_board_explicit_drawer_stages_read_extends_idle_expiry() {
    use ats_core::auth::SessionSettings;
    use std::time::Duration;

    let board = Board::new().await;
    board.app.clock.advance(Duration::from_secs(120));
    let stages = format!("{}/stages?include_archived=true", board.job_path());
    assert_eq!(board.call("GET", &stages, None).await.status, 200);
    board
        .app
        .clock
        .advance(SessionSettings::DEFAULT_IDLE_TIMEOUT - Duration::from_secs(120));
    assert_eq!(
        common::me(&board.app.router, &board.session).await.status,
        200
    );
}

#[tokio::test]
async fn live_board_cancelled_start_poll() {
    cancelled_start(false).await;
}

#[tokio::test]
async fn live_board_cancelled_start_guard() {
    cancelled_start(true).await;
}

async fn cancelled_start(guard_check: bool) {
    use ats_api::{
        app::{LayerConfig, router},
        auth::StreamGuard,
        live::LiveHub,
    };
    use ats_core::{auth::sessions::SessionToken, pipeline::events::CursorKeys};
    use std::{sync::Arc, time::Duration};

    let board = Board::new().await;
    // Disable the checkout ping to isolate BEGIN, then repeat with the production default.
    for ping in [false, true] {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .test_before_acquire(ping)
            .connect_with(board.app.test_db.connect_options())
            .await
            .unwrap();
        let hub = LiveHub::for_tests(
            Default::default(),
            Arc::new(CursorKeys::for_tests(42)),
            board.app.clock.clone(),
            pool.clone(),
        );
        let guard = StreamGuard::new(
            pool.clone(),
            SessionToken::from_cookie_value(&board.session).unwrap(),
            board.unit,
            JobId::from_uuid(Uuid::parse_str(&board.job).unwrap()),
            board.app.clock.clone(),
            ats_core::extensions::Extensions::community().license,
        );
        let app = router(
            common::state(pool.clone()).with_clock(board.app.clock.clone()),
            LayerConfig::default(),
        );
        for queued in [true, false] {
            let held = if queued {
                Some(pool.acquire().await.unwrap())
            } else {
                None
            };
            if !queued {
                tokio::time::timeout(Duration::from_secs(2), async {
                    while pool.num_idle() == 0 {
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .unwrap();
            }
            {
                let mut operation = Box::pin(async {
                    if guard_check {
                        assert!(guard.still_authorized().await);
                    } else {
                        hub.poll_once().await.unwrap();
                    }
                });
                std::future::poll_fn(|cx| {
                    assert!(operation.as_mut().poll(cx).is_pending());
                    std::task::Poll::Ready(())
                })
                .await;
                assert_eq!(pool.num_idle(), 0);
            }
            drop(held);
            let mut conn = tokio::time::timeout(Duration::from_secs(4), pool.acquire())
                .await
                .unwrap()
                .unwrap();
            let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
                .fetch_one(&mut *conn)
                .await
                .unwrap();
            let idle: bool = sqlx::query_scalar(
                "SELECT state = 'idle' AND xact_start IS NULL FROM pg_stat_activity WHERE pid = $1",
            )
            .bind(pid)
            .fetch_one(&board.app.pool)
            .await
            .unwrap();
            assert!(idle, "queued={queued}, ping={ping}");
            let clean: bool = sqlx::query_scalar(
                "SELECT nullif(current_setting('talvoro.organization_id', true), '') IS NULL
                AND nullif(current_setting('talvoro.system_access', true), '') IS NULL",
            )
            .fetch_one(&mut *conn)
            .await
            .unwrap();
            assert!(clean, "queued={queued}, ping={ping}");
            drop(conn);
            let mut tx = pool.begin().await.unwrap();
            sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
                .execute(&mut *tx)
                .await
                .unwrap();
            tx.rollback().await.unwrap();
            let response = call(
                &app,
                "GET",
                &format!("{}{}/pipeline", board.scope, board.job_path()),
                &board.session,
                None,
            )
            .await;
            assert_eq!(response.status, 200, "{}", response.text);
        }
        pool.close().await;
    }
}

/// Stores what a dump of an older, busier server leaves behind: positions above this server's.
async fn restore_foreign_positions(board: &Board) -> i64 {
    let pool = &board.app.pool;
    let foreign = testing::system_scalar(
        pool,
        "SELECT (pg_snapshot_xmax(pg_current_snapshot())::text::bigint + 1000000)::text",
    )
    .await
    .unwrap();
    board.add(1).await;
    for sql in [
        format!("UPDATE pipeline_event_frontier SET frontier = {foreign}"),
        format!(
            "INSERT INTO pipeline_event_horizons (sampled_at, horizon)
             VALUES (clock_timestamp() - interval '20 minutes', {foreign})"
        ),
        format!(
            "UPDATE pipeline_events
             SET tx_id = {foreign}, created_at = created_at - interval '1 day'"
        ),
    ] {
        testing::system_execute(pool, &sql).await;
    }
    assert_eq!(stored(pool).await.1, 1, "one foreign event");
    foreign.parse().unwrap()
}

/// The frontier, the number of events, and the number of samples above this server.
async fn stored(pool: &sqlx::PgPool) -> (i64, i64, i64) {
    let row = testing::system_scalar(
        pool,
        "SELECT concat_ws(' ',
                (SELECT frontier FROM pipeline_event_frontier),
                (SELECT count(*) FROM pipeline_events),
                (SELECT count(*) FROM pipeline_event_horizons
                  WHERE horizon >= pg_snapshot_xmax(pg_current_snapshot())::text::bigint))",
    )
    .await
    .unwrap();
    let mut values = row.split(' ').map(|value| value.parse().unwrap());
    let mut next = || values.next().unwrap();
    (next(), next(), next())
}

fn test_hub(board: &Board) -> std::sync::Arc<ats_api::live::LiveHub> {
    ats_api::live::LiveHub::for_tests(
        ats_core::pipeline::events::LiveSettings::default(),
        std::sync::Arc::new(ats_core::pipeline::events::CursorKeys::for_tests(7)),
        std::sync::Arc::new(ats_core::ai::clock::SystemClock),
        board.app.pool.clone(),
    )
}

#[tokio::test]
async fn live_board_recovers_from_positions_of_another_server() {
    use ats_core::pipeline::events;
    let board = Board::new().await;
    let foreign = restore_foreign_positions(&board).await;
    let hub = test_hub(&board);
    let subscription = hub
        .subscribe(
            board.org,
            JobId::from_uuid(Uuid::parse_str(&board.job).unwrap()),
            ats_core::ids::SessionId::new(),
            ats_core::ids::UserId::new(),
        )
        .unwrap();

    events::sweep(&board.app.pool).await.unwrap();
    assert_eq!(stored(&board.app.pool).await, (0, 0, 0));
    let poll = hub.poll_once().await.unwrap();
    assert!(poll.frontier < foreign);
    assert_eq!(poll.oldest_pending_secs, None, "nothing is pending");

    board.add(2).await;
    wait_for_readable_event(
        &board.app.pool,
        hub.delivered(),
        events::EventKind::ApplicationCreated,
    )
    .await;
    hub.poll_once().await.unwrap();
    let frame = hub.next_frame(subscription.id).await.unwrap();
    assert_eq!(
        frame.event.as_deref(),
        Some("application_created"),
        "the first frame is the new event: no resync and no delayed"
    );
    events::sweep(&board.app.pool).await.unwrap();
    assert_eq!(stored(&board.app.pool).await.1, 1);
}

#[tokio::test]
async fn live_board_start_drops_positions_of_another_server() {
    let board = Board::new().await;
    restore_foreign_positions(&board).await;
    let hub = test_hub(&board);
    hub.start().await;
    hub.shutdown();
    assert_eq!(stored(&board.app.pool).await, (0, 0, 0));
}

#[tokio::test]
async fn live_board_reset_keeps_positions_of_this_server() {
    use ats_core::pipeline::events;
    let board = Board::new().await;
    // An older transaction holds the horizon below the event written next.
    let mut open = board.app.pool.begin().await.unwrap();
    sqlx::query("SELECT pg_current_xact_id()")
        .execute(&mut *open)
        .await
        .unwrap();
    board.add(1).await;
    testing::system_execute(
        &board.app.pool,
        "UPDATE pipeline_event_frontier
         SET frontier = pg_snapshot_xmin(pg_current_snapshot())::text::bigint",
    )
    .await;
    let before = stored(&board.app.pool).await;
    assert_eq!(before.1, 1);
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(board.org.to_string())
        .execute(&mut *open)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO pipeline_events
             (organization_id, business_unit_id, job_id, kind, stage_ids, application_ids)
         SELECT organization_id, business_unit_id, job_id, kind, stage_ids, application_ids
         FROM pipeline_events",
    )
    .execute(&mut *open)
    .await
    .unwrap();

    events::reset_foreign_positions(&board.app.pool)
        .await
        .unwrap();
    assert_eq!(stored(&board.app.pool).await, before);
    open.commit().await.unwrap();
    assert_eq!(stored(&board.app.pool).await.1, before.1 * 2);
}

#[tokio::test]
async fn live_board_cursor_of_another_server_gets_a_resync() {
    let board = Board::new().await;
    let job = JobId::from_uuid(Uuid::parse_str(&board.job).unwrap());
    let hub = test_hub(&board);
    let cursor = hub.seal(
        board.org,
        job,
        ats_core::pipeline::events::Position::at_horizon(i64::MAX / 2),
    );
    hub.poll_once().await.unwrap();
    let subscriber = ats_api::app::router(
        common::state(board.app.pool.clone())
            .with_clock(board.app.clock.clone())
            .with_live(hub.clone()),
        ats_api::app::LayerConfig::default(),
    );
    let uri = format!(
        "{}{}/pipeline/events?after={cursor}",
        board.scope,
        board.job_path()
    );
    let response = tower::ServiceExt::oneshot(
        subscriber,
        common::session_request("GET", &uri, Some(&board.session), None),
    )
    .await
    .unwrap();
    assert_eq!(response.status(), 200);
    let mut body = response.into_body();
    assert!(next_event(&mut body).await.contains("event: resync"));
}

#[tokio::test]
async fn a_refused_query_string_names_the_query() {
    let board = Board::new().await;
    for suffix in ["/applications", "/applications?stage_id=nope"] {
        let response = board
            .call("GET", &format!("{}{suffix}", board.job_path()), None)
            .await;
        assert_eq!(response.status, 400, "{}", response.text);
        let problem = response.json();
        assert_eq!(problem["type"], "urn:talvoro:problem:malformed-request");
        assert_eq!(problem["detail"], "The query string is not valid.");
    }
    let body = board.call("POST", "/candidates", Some(json!("x"))).await;
    assert_ne!(body.json()["detail"], "The query string is not valid.");
}
