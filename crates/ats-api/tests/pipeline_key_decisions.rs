//! An API key never moves an application into or out of a `rejected` or `hired` stage on REST
//! (pipeline spec §7.4). A person with a session does, on both routes.

mod common;

use ats_core::ids::JobId;
use ats_core::jobs::{JobStatus, testing as jobs_testing};
use ats_core::testing;
use axum::body::Body;
use axum::http::Request;
use serde_json::{Value, json};

use common::team::{Org, org};
use common::{AuthApp, TestResponse, call};

struct Board {
    app: AuthApp,
    org: Org,
    job: String,
}

#[derive(Clone, Copy)]
enum Caller<'a> {
    Session,
    Key(&'a str),
}

impl Board {
    async fn new() -> Self {
        let app = AuthApp::new().await;
        let org = org(&app, "acme").await;
        let mut board = Self {
            app,
            org,
            job: String::new(),
        };
        let job = board
            .ok("POST", "/jobs", Some(json!({"title": "Engineer"})))
            .await;
        board.job = job["id"].as_str().unwrap().to_owned();
        jobs_testing::set_job_status(
            &board.app.pool,
            JobId::from_uuid(board.job.parse().unwrap()),
            JobStatus::Open,
            common::start_time(),
        )
        .await;
        board
    }

    fn uri(&self, suffix: &str) -> String {
        format!("/v1/business-units/{}{suffix}", self.org.unit)
    }

    async fn ok(&self, method: &str, suffix: &str, body: Option<Value>) -> Value {
        let response = self
            .request(Caller::Session, method, &self.uri(suffix), body)
            .await;
        assert!(
            matches!(response.status.as_u16(), 200 | 201),
            "{method} {suffix}: {}",
            response.text
        );
        response.json()
    }

    async fn request(
        &self,
        caller: Caller<'_>,
        method: &str,
        uri: &str,
        body: Option<Value>,
    ) -> TestResponse {
        match caller {
            Caller::Session => {
                call(&self.app.router, method, uri, &self.org.owner_token, body).await
            }
            Caller::Key(key) => {
                let request = Request::builder()
                    .method(method)
                    .uri(uri)
                    .header("authorization", format!("Bearer {key}"))
                    .header("content-type", "application/json")
                    .body(Body::from(body.map(|b| b.to_string()).unwrap_or_default()))
                    .unwrap();
                common::send(&self.app.router, request).await
            }
        }
    }

    /// An organization key and a key of the unit, both with `applications.manage`.
    async fn keys(&self) -> [String; 2] {
        let mut keys = Vec::new();
        for grant in [
            json!({"role": "admin"}),
            json!({"role": "recruiter", "business_unit_id": self.org.unit}),
        ] {
            let body = json!({"name": format!("Integration {}", keys.len()), "grant": grant});
            let response = call(
                &self.app.router,
                "POST",
                "/v1/api-keys",
                &self.org.owner_token,
                Some(body),
            )
            .await;
            assert_eq!(response.status, 201, "{}", response.text);
            keys.push(response.json()["key"].as_str().unwrap().to_owned());
        }
        keys.try_into().unwrap()
    }

    /// An application in the first stage of the job.
    async fn application(&self, name: &str) -> String {
        let candidate = self
            .ok(
                "POST",
                "/candidates",
                Some(json!({"full_name": name, "email": format!("{name}@example.com")})),
            )
            .await;
        let path = format!("/jobs/{}/applications", self.job);
        let body = json!({"candidate_id": candidate["id"]});
        let application = self.ok("POST", &path, Some(body)).await;
        application["id"].as_str().unwrap().to_owned()
    }

    async fn read(&self, application: &str) -> Value {
        self.ok("GET", &format!("/applications/{application}"), None)
            .await
    }

    /// The first stage of `category`, which runs an automation on entry.
    async fn stage(&self, category: &str) -> String {
        let path = format!("/jobs/{}/stages", self.job);
        let stages = self.ok("GET", &path, None).await;
        let stage = stages["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|stage| stage["category"] == category)
            .unwrap();
        let id = stage["id"].as_str().unwrap().to_owned();
        if stage["entry_automations"] == json!([]) {
            let body = json!({
                "entry_automations": [{"type": "notify_users", "user_ids": [self.org.owner]}],
                "expected_entry_automations": [],
            });
            self.ok("PATCH", &format!("{path}/{id}"), Some(body)).await;
        }
        id
    }

    /// The `number`th active stage: applications start in the first.
    async fn active(&self, number: usize) -> String {
        let path = format!("/jobs/{}/stages", self.job);
        let stages = self.ok("GET", &path, None).await;
        let mut active = stages["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|stage| stage["category"] == "active");
        active.nth(number).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    async fn item(&self, application: &str) -> Value {
        let card = self.read(application).await;
        json!({
            "application_id": application,
            "from_stage_id": card["stage_id"],
            "expected_revision": card["revision"],
        })
    }

    async fn single(&self, caller: Caller<'_>, item: &Value, to: &str) -> TestResponse {
        let id = item["application_id"].as_str().unwrap();
        let body = json!({
            "from_stage_id": item["from_stage_id"], "to_stage_id": to,
            "expected_revision": item["expected_revision"],
        });
        let uri = self.uri(&format!("/applications/{id}/move-stage"));
        self.request(caller, "POST", &uri, Some(body)).await
    }

    async fn bulk(&self, caller: Caller<'_>, items: &[&Value], to: &str) -> TestResponse {
        let body = json!({"to_stage_id": to, "items": items});
        let uri = self.uri(&format!("/jobs/{}/applications/move-stage", self.job));
        self.request(caller, "POST", &uri, Some(body)).await
    }

    /// Everything a move writes.
    async fn written(&self) -> Vec<String> {
        let mut rows = Vec::new();
        for table in ["applications", "stage_transitions", "stage_automation_runs"] {
            rows.extend(testing::snapshot(&self.app.pool, table).await);
        }
        rows.extend(
            testing::snapshot(&self.app.pool, "audit_logs")
                .await
                .into_iter()
                .filter(|row| row.contains("\"application.stage_moved\"")),
        );
        let tasks: Vec<String> =
            sqlx::query_scalar("SELECT row_to_json(t)::text FROM underway.task t ORDER BY 1")
                .fetch_all(&self.app.pool)
                .await
                .unwrap();
        rows.extend(tasks);
        rows
    }
}

fn assert_moved(response: &TestResponse) {
    assert_eq!(response.status, 200, "{}", response.text);
}

fn assert_gated(response: &TestResponse, pointers: &[&str]) {
    assert_eq!(response.status, 422, "{}", response.text);
    let problem = response.json();
    assert_eq!(
        problem["type"], "urn:talvoro:problem:validation-failed",
        "{problem}"
    );
    let errors: Vec<_> = problem["errors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|error| {
            assert_eq!(error["code"], "gate-required", "{problem}");
            error["pointer"].as_str().unwrap()
        })
        .collect();
    assert_eq!(errors, pointers, "{problem}");
}

#[tokio::test]
async fn a_key_never_moves_into_or_out_of_a_rejected_or_hired_stage() {
    let board = Board::new().await;
    let keys = board.keys().await;
    let (applied, screening) = (board.active(0).await, board.active(1).await);
    let mut number = 0;
    for category in ["rejected", "hired"] {
        let decision = board.stage(category).await;
        for name in [None, Some(format!("Talent pool {category}"))] {
            if let Some(name) = name {
                let path = format!("/jobs/{}/stages/{decision}", board.job);
                board.ok("PATCH", &path, Some(json!({"name": name}))).await;
            }
            for key in &keys {
                number += 1;
                let one = board.application(&format!("ada{number}")).await;
                let two = board.application(&format!("bob{number}")).await;
                let (first, second) = (board.item(&one).await, board.item(&two).await);
                let caller = Caller::Key(key);

                let before = board.written().await;
                let response = board.single(caller, &first, &decision).await;
                assert_gated(&response, &["/to_stage_id"]);
                let response = board.bulk(caller, &[&first, &second], &decision).await;
                assert_gated(&response, &["/to_stage_id"]);
                assert_eq!(board.written().await, before);

                assert_moved(&board.single(Caller::Session, &first, &decision).await);
                assert_moved(&board.bulk(Caller::Session, &[&second], &decision).await);
                let (first_in, second_in) = (board.item(&one).await, board.item(&two).await);

                let before = board.written().await;
                let response = board.single(caller, &first_in, &applied).await;
                assert_gated(&response, &["/from_stage_id"]);
                let response = board.bulk(caller, &[&first_in, &second_in], &applied).await;
                assert_gated(
                    &response,
                    &["/items/0/from_stage_id", "/items/1/from_stage_id"],
                );
                // A request that names the active stage the application left is stale.
                let response = board.single(caller, &first, &screening).await;
                common::team::assert_problem(&response, 409, "stage-conflict");
                let response = board.bulk(caller, &[&first], &screening).await;
                common::team::assert_problem(&response, 409, "stage-conflict");
                assert_eq!(board.written().await, before);

                assert_moved(&board.single(Caller::Session, &first_in, &applied).await);
                assert_moved(&board.bulk(Caller::Session, &[&second_in], &applied).await);
            }
        }
    }
}

#[tokio::test]
async fn one_decided_item_refuses_a_keys_whole_bulk_move() {
    let board = Board::new().await;
    let [key, _] = board.keys().await;
    let (screening, rejected) = (board.active(1).await, board.stage("rejected").await);
    let mut items = Vec::new();
    for name in ["ada", "bob", "cyd"] {
        let application = board.application(name).await;
        if name == "bob" {
            let item = board.item(&application).await;
            assert_moved(&board.single(Caller::Session, &item, &rejected).await);
        }
        items.push(board.item(&application).await);
    }
    let before = board.written().await;

    let items: Vec<_> = items.iter().collect();
    let response = board.bulk(Caller::Key(&key), &items, &screening).await;

    assert_gated(&response, &["/items/1/from_stage_id"]);
    assert_eq!(board.written().await, before);
}

#[tokio::test]
async fn a_key_moves_among_active_stages_on_both_routes() {
    let board = Board::new().await;
    let (applied, screening) = (board.active(0).await, board.active(1).await);
    for (number, key) in board.keys().await.iter().enumerate() {
        let application = board.application(&format!("ada{number}")).await;
        let item = board.item(&application).await;
        assert_moved(&board.single(Caller::Key(key), &item, &screening).await);
        let item = board.item(&application).await;
        assert_moved(&board.bulk(Caller::Key(key), &[&item], &applied).await);
    }
}
