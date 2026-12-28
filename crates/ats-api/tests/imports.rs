//! Upload, inspection, values, mapping, cancel and expiry of an import (migration importer spec
//! §§7.3, 7.5, 7.8; slice S1 items 3, 9 and 11).

mod common;
#[path = "common/fast_apply.rs"]
mod support;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::Poll;

use ats_api::app::{AppState, AuthConfig, LayerConfig};
use ats_core::ai::Clock;
use ats_core::extensions::pii::{FieldView, PiiField, PiiMasker, Viewer};
use ats_core::fast_apply::upload::Admission;
use ats_core::ids::{BusinessUnitId, OrganizationId};
use ats_core::imports::jobs::{self, INSPECT_QUEUE, ImportJob};
use ats_core::storage::{
    ConfiguredStore, DEFAULT_MAX_OBJECT_BYTES, LocalFsObjectStore, ObjectStore,
};
use ats_core::testing::snapshot;
use axum::Router;
use axum::body::Body;
use axum::http::Request;
use jiff::SignedDuration;
use serde_json::{Value, json};
use std::time::Duration;

use common::{AuthApp, ORIGIN, PEER, TestResponse, call, from_peer, send, session_for};

const BOUNDARY: &str = "import-boundary";
const FILE: &str =
    "Nome;E-mail;Vaga\nCANARYNAME;canary@example.com;CANARYJOB\nBeto;b@example.com;CANARYJOB\n";

struct World {
    app: AuthApp,
    router: Router,
    store: Arc<LocalFsObjectStore>,
    _files: tempfile::TempDir,
    owner: String,
    base: String,
    organization: OrganizationId,
    uploads: Arc<Admission>,
    /// The body of every Problem Details answer to `call`.
    problems: Mutex<Vec<String>>,
}

impl World {
    async fn new() -> Self {
        let app = AuthApp::new().await;
        let ids = app
            .bootstrap("acme", "owner@acme.test", "correct horse battery staple")
            .await;
        let owner = session_for(&app.pool, ids.organization_id, ids.owner_id).await;
        let files = tempfile::tempdir().expect("temp dir");
        let store = Arc::new(LocalFsObjectStore::new(
            files.path().to_path_buf(),
            b"0123456789abcdef0123456789abcdef".to_vec().into(),
            DEFAULT_MAX_OBJECT_BYTES,
            app.clock.clone(),
        ));
        let state = AppState::new(app.pool.clone(), ats_core::testing::digest_keys())
            .with_clock(app.clock.clone())
            .with_auth(AuthConfig {
                public_origin: Some(ORIGIN.to_owned()),
                ..AuthConfig::default()
            })
            .with_storage(ConfiguredStore::Local(store.clone()));
        let uploads = state.import_upload_admission();
        let router = ats_api::app::router(state, LayerConfig::default());
        let base = format!(
            "/v1/business-units/{}/imports",
            ids.business_unit_id.as_uuid()
        );
        Self {
            app,
            router,
            store,
            _files: files,
            owner,
            base,
            organization: ids.organization_id,
            uploads,
            problems: Mutex::default(),
        }
    }

    async fn call(&self, method: &str, path: &str, body: Option<Value>) -> TestResponse {
        let uri = format!("{}{path}", self.base);
        let response = call(&self.router, method, &uri, &self.owner, body).await;
        assert_eq!(
            response.headers["cache-control"], "private, no-store",
            "{method} {uri}"
        );
        if !response.status.is_success() {
            self.problems.lock().unwrap().push(response.text.clone());
        }
        response
    }

    async fn upload(&self, file: &[u8]) -> TestResponse {
        let mut body = format!(
            "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; \
             filename=\"CANARYFILE.csv\"\r\n\r\n"
        )
        .into_bytes();
        body.extend_from_slice(file);
        body.extend_from_slice(format!("\r\n--{BOUNDARY}--\r\n").as_bytes());
        send(&self.router, self.upload_request(Body::from(body))).await
    }

    fn upload_request(&self, body: Body) -> Request<Body> {
        let request = Request::builder()
            .method("POST")
            .uri(&self.base)
            .header(
                "content-type",
                format!("multipart/form-data; boundary={BOUNDARY}"),
            )
            .header("cookie", format!("__Host-veytor_session={}", self.owner))
            .header("origin", ORIGIN)
            .body(body)
            .unwrap();
        from_peer(request, PEER)
    }

    async fn uploaded(&self, file: &[u8]) -> String {
        let response = self.upload(file).await;
        assert_eq!(response.status, 201, "{}", response.text);
        response.json()["id"].as_str().unwrap().to_owned()
    }

    async fn batch(&self, id: &str) -> Value {
        let response = self.call("GET", &format!("/{id}"), None).await;
        assert_eq!(response.status, 200, "{}", response.text);
        response.json()
    }

    async fn tasks(&self, queue: &str) -> Vec<Value> {
        sqlx::query_scalar(
            "SELECT input -> 'step_input' FROM underway.task
             WHERE task_queue_name = $1 ORDER BY created_at, id",
        )
        .bind(queue)
        .fetch_all(&self.app.pool)
        .await
        .unwrap()
    }

    /// Runs the queued inspections, as the worker does.
    async fn inspect(&self) {
        for input in self.tasks(INSPECT_QUEUE).await {
            let job: ImportJob = serde_json::from_value(input).unwrap();
            let store: Arc<dyn ObjectStore> = self.store.clone();
            jobs::inspect(&self.app.pool, store, job, self.app.clock.now())
                .await
                .unwrap();
        }
    }
}

impl World {
    /// Runs the queued dry runs, as the worker does.
    async fn dry_run(&self) {
        for input in self.tasks(jobs::DRY_RUN_QUEUE).await {
            let job: ImportJob = serde_json::from_value(input).unwrap();
            let context = jobs::DryRun {
                objects: self.store.clone(),
                keys: ats_core::testing::digest_keys(),
                code_channel: None,
            };
            jobs::dry_run(&self.app.pool, context, job, self.app.clock.now())
                .await
                .unwrap();
        }
    }

    async fn previewed(&self, file: &str, fields: Value) -> String {
        let id = self.uploaded(file.as_bytes()).await;
        self.inspect().await;
        let put = format!("/{id}/mapping");
        let response = self
            .call("PUT", &put, Some(mapping(0, json!({ "fields": fields }))))
            .await;
        assert_eq!(response.status, 202, "{}", response.text);
        self.dry_run().await;
        id
    }

    async fn errors_csv(&self, id: &str, language: &str) -> String {
        let uri = format!("{}/{id}/errors.csv", self.base);
        let request = Request::builder()
            .uri(uri)
            .header("cookie", format!("__Host-veytor_session={}", self.owner))
            .header("accept-language", language)
            .body(Body::empty())
            .unwrap();
        let response = send(&self.router, from_peer(request, PEER)).await;
        assert_eq!(response.status, 200, "{}", response.text);
        assert_eq!(response.content_type(), "text/csv; charset=utf-8");
        response.text
    }
}

fn mapping(revision: i64, mapping: Value) -> Value {
    json!({ "expected_mapping_revision": revision, "mapping": mapping })
}

#[tokio::test]
async fn an_upload_is_inspected_mapped_and_cancelled() {
    let w = World::new().await;
    let logs = common::CapturedLogs::default();
    let _capture = logs.install();

    let id = w.uploaded(FILE.as_bytes()).await;
    assert_eq!(w.batch(&id).await["status"], "inspecting");
    let early = w.call("GET", &format!("/{id}/values?column=2"), None).await;
    early.assert_problem(
        "urn:talvoro:problem:import-state-conflict",
        "Import State Conflict",
        409,
        &format!("{}/{id}/values", w.base),
    );

    w.inspect().await;
    let batch = w.batch(&id).await;
    assert_eq!(batch["status"], "needs_mapping", "{batch}");
    assert_eq!(batch["format"], "csv");
    assert_eq!(batch["delimiter"], ";");
    assert_eq!(batch["row_count"], 2);
    assert_eq!(batch["columns"][0]["label"], "Nome");
    assert_eq!(
        batch["columns"][0]["samples"],
        json!(["CANARYNAME", "Beto"])
    );
    assert!(batch["columns"][0].get("path").is_none());
    assert_eq!(batch["suggested_mapping"]["email"], 1, "{batch}");

    let values = w.call("GET", &format!("/{id}/values?column=2"), None).await;
    assert_eq!(
        values.json(),
        json!({ "items": [{ "value": "CANARYJOB", "rows": 2, "first_line": 2 }], "truncated": false })
    );
    let outside = w.call("GET", &format!("/{id}/values?column=3"), None).await;
    assert_eq!(outside.status, 422, "{}", outside.text);

    let put = format!("/{id}/mapping");
    let refused = w
        .call(
            "PUT",
            &put,
            Some(mapping(0, json!({ "fields": { "full_name": 0 } }))),
        )
        .await;
    assert_eq!(refused.status, 422, "{}", refused.text);
    assert_eq!(
        refused.json()["errors"][0]["code"],
        "mapping.identity_key_required"
    );

    let good = json!({ "fields": { "full_name": 0, "email": 1 } });
    let accepted = w.call("PUT", &put, Some(mapping(0, good.clone()))).await;
    assert_eq!(accepted.status, 202, "{}", accepted.text);
    assert_eq!(accepted.json()["status"], "validating");
    assert_eq!(accepted.json()["mapping_revision"], 1);
    let stale = w.call("PUT", &put, Some(mapping(0, good))).await;
    assert_eq!(stale.status, 409, "{}", stale.text);
    assert_eq!(w.tasks(jobs::DRY_RUN_QUEUE).await.len(), 1);
    w.dry_run().await;
    assert_eq!(w.batch(&id).await["status"], "previewed");

    // The keys of the value maps are file values, so no pointer may go below the maps.
    for (member, values) in [
        ("job", json!({ "job": { "CANARYJOB": "x" } })),
        ("stage", json!({ "stage": { "CANARYJOB": 1 } })),
    ] {
        let body = json!({ "fields": {}, "values": values });
        let response = w.call("PUT", &put, Some(mapping(1, body))).await;
        assert_eq!(response.status, 422, "{}", response.text);
        assert_eq!(
            response.json()["errors"][0]["pointer"],
            format!("/mapping/values/{member}")
        );
    }

    // Another delimiter reads the file again, and maps nothing yet.
    let reread = w
        .call(
            "PUT",
            &put,
            Some(mapping(1, json!({ "delimiter": ",", "fields": {} }))),
        )
        .await;
    assert_eq!(reread.status, 202, "{}", reread.text);
    assert_eq!(reread.json()["status"], "inspecting");
    w.inspect().await;
    let batch = w.batch(&id).await;
    assert_eq!(batch["status"], "needs_mapping", "{batch}");
    assert_eq!(batch["columns"].as_array().unwrap().len(), 1);

    let cancelled = w.call("POST", &format!("/{id}/cancel"), None).await;
    assert_eq!(cancelled.status, 200, "{}", cancelled.text);
    let batch = cancelled.json();
    assert_eq!(batch["status"], "cancelled");
    for member in [
        "columns",
        "mapping",
        "suggested_mapping",
        "size_bytes",
        "format",
    ] {
        assert!(batch[member].is_null(), "{member}");
    }
    assert!(!batch["purged_at"].is_null());
    let gone = w.call("GET", &format!("/{id}/values?column=0"), None).await;
    assert_eq!(gone.status, 410, "{}", gone.text);
    let again = w.call("POST", &format!("/{id}/cancel"), None).await;
    assert_eq!(again.status, 409, "{}", again.text);
    let deletions = snapshot(&w.app.pool, "object_deletions").await;
    assert_eq!(deletions.len(), 1);
    assert!(deletions[0].contains("/imports/"));

    // No file content in Problem Details, logs, audit rows or job payloads.
    let payloads: Vec<String> = w
        .tasks(INSPECT_QUEUE)
        .await
        .into_iter()
        .chain(w.tasks(jobs::DRY_RUN_QUEUE).await)
        .map(|input| input.to_string())
        .collect();
    assert!(!payloads.is_empty());
    let audit = snapshot(&w.app.pool, "audit_logs").await;
    let problems = w.problems.lock().unwrap().clone();
    assert!(!problems.is_empty());
    let logged = logs.contents();
    for text in payloads
        .iter()
        .chain(&audit)
        .chain(&problems)
        .chain([&logged])
    {
        assert!(!text.to_lowercase().contains("canary"), "{text}");
    }
}

#[tokio::test]
async fn a_refused_file_leaves_no_batch_and_a_unit_holds_ten() {
    let w = World::new().await;
    for (file, code) in [
        (&b""[..], "file.no_header"),
        (b"[{\"a\":1,\"a\":2}]", "file.duplicate_member"),
        (b"a,b\n\0", "file.unreadable"),
    ] {
        let response = w.upload(file).await;
        assert_eq!(response.status, 422, "{}", response.text);
        assert_eq!(response.json()["code"], code, "{}", response.text);
    }
    let big = vec![b'a'; 25 * 1024 * 1024 + 1];
    assert_eq!(w.upload(&big).await.status, 413);

    for _ in 0..10 {
        w.uploaded(FILE.as_bytes()).await;
    }
    let eleventh = w.upload(FILE.as_bytes()).await;
    assert_eq!(eleventh.status, 409, "{}", eleventh.text);
    assert_eq!(eleventh.json()["type"], "urn:talvoro:problem:import-limit");

    let first = w.call("GET", "?limit=6", None).await.json();
    assert_eq!(first["items"].as_array().unwrap().len(), 6);
    let cursor = first["next_cursor"].as_str().unwrap();
    let rest = w
        .call("GET", &format!("?limit=6&cursor={cursor}"), None)
        .await
        .json();
    assert_eq!(rest["items"].as_array().unwrap().len(), 4);
    assert!(rest["next_cursor"].is_null());
}

#[tokio::test]
async fn the_sweep_fails_a_lost_job_and_expires_a_due_batch() {
    let w = World::new().await;
    let waiting = w.uploaded(FILE.as_bytes()).await;
    w.inspect().await;
    let lost = w.uploaded(FILE.as_bytes()).await;
    let now = w.app.clock.now();
    let later = |time: SignedDuration| now.checked_add(time).unwrap();

    // Its task is still queued.
    assert_eq!(
        jobs::sweep(&w.app.pool, later(SignedDuration::from_hours(1)))
            .await
            .unwrap(),
        0
    );
    sqlx::query("DELETE FROM underway.task")
        .execute(&w.app.pool)
        .await
        .unwrap();
    assert_eq!(
        jobs::sweep(&w.app.pool, later(SignedDuration::from_mins(14)))
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        jobs::sweep(&w.app.pool, later(SignedDuration::from_mins(15)))
            .await
            .unwrap(),
        1
    );
    let batch = w.batch(&lost).await;
    assert_eq!(batch["status"], "failed");
    assert_eq!(batch["failure_code"], "job_failed");
    assert_eq!(w.batch(&waiting).await["status"], "needs_mapping");

    assert_eq!(
        jobs::sweep(&w.app.pool, later(SignedDuration::from_hours(14 * 24)))
            .await
            .unwrap(),
        1
    );
    let batch = w.batch(&waiting).await;
    assert_eq!(batch["status"], "expired");
    assert!(batch["columns"].is_null());
}

#[tokio::test]
async fn the_sweep_keeps_a_batch_that_was_mapped_again_after_it_was_listed() {
    let w = World::new().await;
    let id = w.uploaded(FILE.as_bytes()).await;
    w.inspect().await;
    let put = format!("/{id}/mapping");
    let fields = json!({ "fields": { "full_name": 0, "email": 1 } });
    w.call("PUT", &put, Some(mapping(0, fields.clone()))).await;
    sqlx::query("DELETE FROM underway.task")
        .execute(&w.app.pool)
        .await
        .unwrap();

    // The sweep lists the batch as lost, and the user saves the mapping before its turn.
    w.app.clock.advance(Duration::from_secs(20 * 60));
    let again = w.call("PUT", &put, Some(mapping(1, fields))).await;
    assert_eq!(again.status, 202, "{}", again.text);
    let job: ImportJob =
        serde_json::from_value(w.tasks(jobs::DRY_RUN_QUEUE).await.remove(0)).unwrap();
    let ended = jobs::end_if_due(
        &w.app.pool,
        job.organization_id,
        job.batch_id,
        w.app.clock.now(),
    )
    .await
    .unwrap();

    assert!(!ended);
    assert_eq!(w.batch(&id).await["status"], "validating");
    assert!(snapshot(&w.app.pool, "object_deletions").await.is_empty());
}

#[tokio::test]
async fn a_file_the_chosen_parser_refuses_fails_the_batch_and_drops_its_content() {
    let w = World::new().await;
    let fields = json!({ "full_name": 0, "email": 1 });
    let id = w.previewed(FILE, fields).await;
    let put = format!("/{id}/mapping");
    let as_json = json!({ "format": "json", "fields": {} });
    let response = w.call("PUT", &put, Some(mapping(1, as_json))).await;
    assert_eq!(response.status, 202, "{}", response.text);
    w.inspect().await;

    let batch = w.batch(&id).await;
    assert_eq!(batch["status"], "failed", "{batch}");
    assert!(
        batch["failure_code"].as_str().unwrap().starts_with("file."),
        "{batch}"
    );
    assert!(batch["columns"].is_null(), "{batch}");
    assert!(!batch["purged_at"].is_null(), "{batch}");
    let rows = snapshot(&w.app.pool, "import_rows").await;
    assert_eq!(rows.len(), 2);
    assert!(!rows.concat().to_lowercase().contains("canary"), "{rows:?}");
    let deletions = snapshot(&w.app.pool, "object_deletions").await;
    assert_eq!(deletions.len(), 1);
    assert!(deletions[0].contains("/imports/"));
}

#[derive(Debug)]
struct HidesPhone;

impl PiiMasker for HidesPhone {
    fn mask(
        &self,
        _viewer: Viewer<'_>,
        _business_unit: BusinessUnitId,
        field: PiiField,
        value: &str,
    ) -> FieldView {
        match field {
            PiiField::Phone => FieldView::Masked,
            _ => FieldView::Visible(value.to_owned()),
        }
    }
}

#[tokio::test]
async fn a_holder_is_named_only_by_a_key_the_viewer_sees() {
    let w = World::new().await;
    let candidates = w.base.replace("/imports", "/candidates");
    let mut held = Vec::new();
    for body in [
        json!({ "full_name": "Email Holder", "email": "a@example.com" }),
        json!({ "full_name": "Phone Holder", "phone": "+5511912345678" }),
    ] {
        let response = call(&w.router, "POST", &candidates, &w.owner, Some(body)).await;
        assert_eq!(response.status, 201, "{}", response.text);
        held.push(response.json()["id"].as_str().unwrap().to_owned());
    }
    // Lines 2 and 3 collide with candidates, and lines 6 and 7 with earlier lines.
    let file = "name,email,phone\n\
        Both,a@example.com,+5511912345678\n\
        Only Phone,new@example.com,+5511912345678\n\
        Mail,line@example.com,\n\
        Call,,+5511987654321\n\
        Both Lines,line@example.com,+5511987654321\n\
        Phone Line,other@example.com,+5511987654321\n";
    let fields = json!({ "full_name": 0, "email": 1, "phone": 2 });
    let id = w.previewed(file, fields).await;
    let router = w.app.router_with_masker(Arc::new(HidesPhone));
    let uri = format!("{}/{id}/rows?action=error", w.base);

    let rows = call(&router, "GET", &uri, &w.owner, None).await;
    assert_eq!(rows.status, 200, "{}", rows.text);
    assert!(!rows.text.contains(&held[1]), "{}", rows.text);
    let items = rows.json()["items"].clone();
    let errors: Vec<&Value> = items
        .as_array()
        .unwrap()
        .iter()
        .map(|item| &item["errors"][0])
        .collect();
    assert_eq!(errors.len(), 4, "{items}");
    assert_eq!(errors[0]["code"], "candidate.key_held");
    assert_eq!(errors[0]["conflicts"].as_array().unwrap().len(), 1);
    assert_eq!(errors[0]["conflicts"][0]["candidate_id"], held[0].as_str());
    assert_eq!(errors[1]["code"], "candidate.phone_match_unconfirmed");
    assert!(errors[1]["candidate_id"].is_null(), "{items}");
    assert_eq!(errors[2]["code"], "candidate.key_held");
    assert_eq!(errors[2]["conflicts"].as_array().unwrap().len(), 2);
    assert_eq!(errors[3]["code"], "candidate.phone_match_unconfirmed");
    assert_eq!(errors[3]["holder_line"], 5, "{items}");
}

#[tokio::test]
async fn a_value_map_beyond_the_limits_is_refused_without_its_values() {
    let world = World::new().await;
    let id = world.uploaded(b"name\nAda\n").await;
    let put = async |values: Value| {
        let body = json!({"expected_mapping_revision": 0,
                          "mapping": {"fields": {}, "values": values}});
        world
            .call("PUT", &format!("/{id}/mapping"), Some(body))
            .await
    };
    let jobs = |count: usize| {
        (0..count)
            .map(|n| (format!("CANARY{n}"), Value::Null))
            .collect::<serde_json::Map<_, _>>()
    };
    let job = uuid::Uuid::new_v4().to_string();
    let stages = |count: usize| {
        (0..count)
            .map(|n| (format!("CANARY{n}"), json!(uuid::Uuid::new_v4())))
            .collect::<serde_json::Map<_, _>>()
    };
    let empty_jobs = (0..501)
        .map(|_| (uuid::Uuid::new_v4().to_string(), json!({})))
        .collect::<serde_json::Map<_, _>>();
    let long = format!("CANARY{}", "x".repeat(9_995));
    let cases = [
        (json!({ "job": jobs(501) }), "/mapping/values/job"),
        (
            json!({ "stage": { job.clone(): stages(501) } }),
            "/mapping/values/stage",
        ),
        (json!({ "stage": empty_jobs }), "/mapping/values/stage"),
        (
            json!({ "job": { long.clone(): null } }),
            "/mapping/values/job",
        ),
        (
            json!({ "stage": { job: { long: uuid::Uuid::new_v4() } } }),
            "/mapping/values/stage",
        ),
    ];
    for (values, pointer) in cases {
        let response = put(values).await;
        assert_eq!(response.status, 422, "{}", response.text);
        assert_eq!(response.json()["errors"][0]["pointer"], pointer);
        assert!(!response.text.contains("CANARY"), "{}", response.text);
    }
    // At the limits the request goes on to the batch, which is not inspected yet.
    for values in [
        json!({ "job": jobs(500) }),
        json!({ "job": { "x".repeat(10_000): null } }),
    ] {
        let response = put(values).await;
        assert_eq!(response.status, 409, "{}", response.text);
    }
}

#[tokio::test]
async fn a_value_key_with_outer_spaces_is_refused_without_its_value() {
    let world = World::new().await;
    let id = world.uploaded(b"name\nAda\n").await;
    let job = uuid::Uuid::new_v4().to_string();
    let stage = uuid::Uuid::new_v4().to_string();
    let cases = [
        (json!({ "job": { "CANARY ": null } }), "/mapping/values/job"),
        (
            json!({ "job": { "CANARY": null, "CANARY ": null } }),
            "/mapping/values/job",
        ),
        (
            json!({ "stage": { job: { "CANARY ": stage } } }),
            "/mapping/values/stage",
        ),
    ];
    for (values, pointer) in cases {
        let body = mapping(0, json!({ "fields": {}, "values": values }));
        let response = world
            .call("PUT", &format!("/{id}/mapping"), Some(body))
            .await;
        assert_eq!(response.status, 422, "{}", response.text);
        assert_eq!(response.json()["errors"][0]["pointer"], pointer);
        assert!(!response.text.contains("CANARY"), "{}", response.text);
    }
    // The empty key stands for an empty cell, so the request goes on to the batch.
    let body = mapping(
        0,
        json!({ "fields": {}, "values": { "job": { "": null } } }),
    );
    let response = world
        .call("PUT", &format!("/{id}/mapping"), Some(body))
        .await;
    assert_eq!(response.status, 409, "{}", response.text);
}

#[tokio::test]
async fn a_row_with_a_wrong_cell_count_stores_no_values() {
    let w = World::new().await;
    let id = w
        .uploaded(b"email,full_name,tax_id\na@example.com,529.982.247-25\n")
        .await;
    w.inspect().await;
    let body = mapping(
        0,
        json!({ "fields": { "email": 0, "full_name": 1, "tax_id": 2 },
                "defaults": { "country_code": "BR" } }),
    );
    let response = w.call("PUT", &format!("/{id}/mapping"), Some(body)).await;
    assert_eq!(response.status, 202, "{}", response.text);
    w.dry_run().await;

    let rows = w.call("GET", &format!("/{id}/rows"), None).await.json();
    let row = &rows["items"][0];
    assert_eq!(row["action"], "error", "{rows}");
    assert_eq!(row["errors"].as_array().unwrap().len(), 1, "{rows}");
    assert_eq!(row["errors"][0]["code"], "row.cell_count", "{rows}");
    for (name, value) in row["values"].as_object().unwrap() {
        assert!(value.is_null() || value == false, "{name}: {rows}");
    }
    let stored = format!("{:?}", snapshot(&w.app.pool, "import_rows").await);
    assert!(stored.contains("row.cell_count"), "the row is stored");
    assert!(!stored.contains("529.982"), "the tax ID is stored");
    assert!(!stored.contains("52998224725"), "the tax ID is stored");
    assert!(!stored.contains("a@example.com"), "the email is stored");
}

#[tokio::test]
async fn a_cross_site_refusal_of_an_import_route_is_private_too() {
    let world = World::new().await;
    let id = world.uploaded(b"name\nAda\n").await;
    for (method, path) in [
        ("POST", String::new()),
        ("PUT", format!("/{id}/mapping")),
        ("POST", format!("/{id}/commit")),
        ("POST", format!("/{id}/cancel")),
    ] {
        let uri = format!("{}{path}", world.base);
        let mut request = common::session_request(method, &uri, Some(&world.owner), None);
        request.headers_mut().remove("origin");
        let response = send(&world.router, request).await;
        assert_eq!(response.status, 403, "{method} {uri}: {}", response.text);
        assert!(response.text.contains("csrf-rejected"), "{}", response.text);
        assert_eq!(
            response.headers["cache-control"], "private, no-store",
            "{method} {uri}"
        );
    }

    // Other routes keep their own headers.
    let mut request = common::session_request("POST", "/v1/api-keys", Some(&world.owner), None);
    request.headers_mut().remove("origin");
    let response = send(&world.router, request).await;
    assert_eq!(response.status, 403, "{}", response.text);
    assert!(!response.headers.contains_key("cache-control"));
}

#[tokio::test]
async fn an_api_key_is_refused_on_every_import_write() {
    let world = World::new().await;
    let id = world.uploaded(b"name\nAda\n").await;
    let created = common::call(
        &world.router,
        "POST",
        "/v1/api-keys",
        &world.owner,
        Some(json!({"name": "Sync", "grant": {"role": "admin"}})),
    )
    .await;
    assert_eq!(created.status, 201);
    let bearer = format!("Bearer {}", created.json()["key"].as_str().unwrap());
    let mapping = json!({"expected_mapping_revision": 0, "mapping": {"fields": {}}});
    for (method, path, body) in [
        ("POST", String::new(), None),
        ("PUT", format!("/{id}/mapping"), Some(mapping)),
        ("POST", format!("/{id}/cancel"), None),
    ] {
        let mut request = common::session_request(
            method,
            &format!("{}{path}", world.base),
            None,
            body.as_ref(),
        );
        request
            .headers_mut()
            .insert("authorization", bearer.parse().unwrap());
        let response = send(&world.router, request).await;
        assert_eq!(response.status, 403, "{method} {path}: {}", response.text);
    }
}

#[tokio::test]
async fn another_organization_or_unit_finds_no_import() {
    let w = World::new().await;
    let id = w.uploaded(FILE.as_bytes()).await;
    w.inspect().await;
    let other = w
        .app
        .bootstrap(
            "globex",
            "owner@globex.test",
            "correct horse battery staple",
        )
        .await;
    let theirs = session_for(&w.app.pool, other.organization_id, other.owner_id).await;
    let unit = other.business_unit_id.as_uuid();
    let units = [
        (w.base.clone(), &theirs, 404),
        (format!("/v1/business-units/{unit}/imports"), &theirs, 404),
        (format!("/v1/business-units/{unit}/imports"), &w.owner, 404),
    ];
    let put = mapping(0, json!({ "fields": { "full_name": 0, "email": 1 } }));
    for (base, token, status) in units {
        for (method, path, body) in [
            ("GET", "", None),
            ("GET", "/values?column=0", None),
            ("PUT", "/mapping", Some(put.clone())),
            ("POST", "/cancel", None),
        ] {
            let uri = format!("{base}/{id}{path}");
            let response = call(&w.router, method, &uri, token, body).await;
            assert_eq!(response.status, status, "{method} {uri}: {}", response.text);
        }
    }
    assert_eq!(w.batch(&id).await["status"], "needs_mapping");
}

#[tokio::test]
async fn a_dry_run_previews_every_row_and_writes_nothing_else() {
    let w = World::new().await;
    let candidates = w.base.replace("/imports", "/candidates");
    let body = json!({ "full_name": "Held Person", "email": "held@example.com" });
    let held = call(&w.router, "POST", &candidates, &w.owner, Some(body)).await;
    assert_eq!(held.status, 201, "{}", held.text);
    let held = held.json()["id"].as_str().unwrap().to_owned();
    let before = (
        snapshot(&w.app.pool, "candidates").await,
        snapshot(&w.app.pool, "audit_logs").await,
        w.tasks("privacy.deliver_notice").await,
    );

    let file = "name,email,phone\n\
        =cmd,new@example.com,\n\
        Held Person,held@example.com,+55 11 91234-5678\n\
        Held Person,held@example.com,\n\
        Bad Mail,not-an-email,\n";
    let fields = json!({ "full_name": 0, "email": 1, "phone": 2 });
    let id = w.previewed(file, fields).await;

    let batch = w.batch(&id).await;
    assert_eq!(batch["status"], "previewed", "{batch}");
    assert_eq!(batch["preview_revision"], 1);
    let summary = &batch["summary"]["preview"];
    for (count, expected) in [
        ("rows", 4),
        ("create", 1),
        ("merge", 1),
        ("skip", 1),
        ("error", 1),
        ("keys_to_add", 1),
        ("key_change_notices", 1),
    ] {
        assert_eq!(summary[count], expected, "{count}: {summary}");
    }
    assert_eq!(summary["notices"]["email"], 1, "{summary}");

    let page = w.call("GET", &format!("/{id}/rows?limit=2"), None).await;
    assert_eq!(page.status, 200, "{}", page.text);
    let page = page.json();
    assert_eq!(page["next_cursor"], "3");
    let merge = &page["items"][1];
    assert_eq!(merge["action"], "merge", "{merge}");
    assert_eq!(merge["candidate_id"], held.as_str());
    assert_eq!(merge["values"]["phone"], "+5511912345678");
    assert_eq!(merge["values"]["tax_id_present"], false);
    assert!(merge["job_id"].is_null());
    let errors = w
        .call("GET", &format!("/{id}/rows?action=error"), None)
        .await
        .json();
    assert_eq!(errors["items"][0]["line"], 5);
    assert_eq!(errors["items"][0]["errors"][0]["code"], "email.invalid");

    let csv = w.errors_csv(&id, "en-US").await;
    assert!(csv.starts_with('\u{feff}'), "{csv}");
    assert!(csv.contains("5,email,email,email.invalid,The email address is not valid."));
    let csv = w.errors_csv(&id, "pt-BR,pt;q=0.9").await;
    assert!(!csv.contains("The email address"), "{csv}");

    let after = (
        snapshot(&w.app.pool, "candidates").await,
        snapshot(&w.app.pool, "audit_logs").await,
        w.tasks("privacy.deliver_notice").await,
    );
    assert_eq!(before, after);

    w.call("POST", &format!("/{id}/cancel"), None).await;
    let rows = w.call("GET", &format!("/{id}/rows"), None).await.json();
    assert_eq!(rows["items"].as_array().unwrap().len(), 4);
    assert!(rows["items"][0]["values"].is_null());
}

#[tokio::test]
async fn a_committed_row_names_the_job_of_its_application_after_the_purge() {
    let w = World::new().await;
    let unit_path = w.base.trim_end_matches("/imports").to_owned();
    let post = |uri: String, body: Value| {
        let (router, owner) = (w.router.clone(), w.owner.clone());
        async move {
            let response = call(&router, "POST", &uri, &owner, Some(body)).await;
            assert!(response.status.is_success(), "{}", response.text);
            response.json()["id"].as_str().unwrap().to_owned()
        }
    };
    let candidate = post(
        format!("{unit_path}/candidates"),
        json!({ "full_name": "Ana", "email": "ana@example.com" }),
    )
    .await;
    let unit = unit_path.rsplit('/').next().unwrap().parse().unwrap();
    let unit = BusinessUnitId::from_uuid(unit);
    // The helper's job is one of the United States.
    ats_core::testing::system_execute(
        &w.app.pool,
        "UPDATE business_units SET country_code = 'US', currency_code = 'USD'",
    )
    .await;
    let job = support::publish_job(&w.app, unit, &w.owner).await;
    let application = post(
        format!("{unit_path}/jobs/{job}/applications"),
        json!({ "candidate_id": candidate }),
    )
    .await;
    let file = "name,email\nAna,ana@example.com\nBo,bo@example.com\n";
    let id = w
        .previewed(file, json!({ "full_name": 0, "email": 1 }))
        .await;
    ats_core::testing::system_execute(
        &w.app.pool,
        &format!(
            "UPDATE import_rows SET committed_action = 'merged', application_id = '{application}'
             WHERE line = 2"
        ),
    )
    .await;
    w.call("POST", &format!("/{id}/cancel"), None).await;

    let rows = w.call("GET", &format!("/{id}/rows"), None).await.json();
    assert!(rows["items"][0]["values"].is_null());
    assert_eq!(rows["items"][0]["job_id"], job.as_str(), "{rows}");
    assert!(rows["items"][1]["job_id"].is_null(), "{rows}");
}

#[tokio::test]
async fn two_mapping_writes_of_one_revision_leave_one_winner() {
    let w = World::new().await;
    let id = w.uploaded(FILE.as_bytes()).await;
    w.inspect().await;
    let put = format!("/{id}/mapping");
    let body = mapping(0, json!({ "fields": { "full_name": 0, "email": 1 } }));
    let (first, second) = tokio::join!(
        w.call("PUT", &put, Some(body.clone())),
        w.call("PUT", &put, Some(body)),
    );
    let mut statuses = [first.status.as_u16(), second.status.as_u16()];
    statuses.sort_unstable();
    assert_eq!(statuses, [202, 409], "{} {}", first.text, second.text);
    assert_eq!(w.tasks(jobs::DRY_RUN_QUEUE).await.len(), 1);
}

#[tokio::test]
async fn a_json_batch_is_never_inspected_again_for_csv_members() {
    let w = World::new().await;
    // One string on each line, so the file can be read as CSV too.
    let file = b"[{\n\"name\"\n:\n\"Ada\"\n,\n\"email\"\n:\n\"ada@example.com\"\n}]\n";
    let fields = json!({ "full_name": 0, "email": 1 });
    let digest = async |id: &str| -> String {
        let batch = snapshot(&w.app.pool, "import_batches")
            .await
            .iter()
            .map(|row| serde_json::from_str::<Value>(row).unwrap())
            .find(|row| row["id"] == id)
            .unwrap();
        batch["mapping_digest"].as_str().unwrap().to_owned()
    };
    let id = w.uploaded(file).await;
    w.inspect().await;
    let put = format!("/{id}/mapping");
    let as_csv = json!({ "format": "csv", "fields": {} });
    let response = w.call("PUT", &put, Some(mapping(0, as_csv))).await;
    assert_eq!(response.status, 202, "{}", response.text);
    w.inspect().await;
    let batch = w.batch(&id).await;
    assert_eq!(batch["format"], "csv", "{batch}");

    let with_members = json!({
        "format": "json", "delimiter": ";", "encoding": "utf-8", "fields": fields,
    });
    let response = w
        .call("PUT", &put, Some(mapping(1, with_members.clone())))
        .await;
    assert_eq!(response.status, 202, "{}", response.text);
    assert_eq!(response.json()["status"], "inspecting");
    let switched = digest(&id).await;
    w.inspect().await;

    let response = w.call("PUT", &put, Some(mapping(2, with_members))).await;
    assert_eq!(response.status, 202, "{}", response.text);
    assert_eq!(response.json()["status"], "validating", "{}", response.text);
    assert_eq!(digest(&id).await, switched);
    w.dry_run().await;
    let batch = w.batch(&id).await;
    assert_eq!(batch["status"], "previewed", "{batch}");
    assert!(batch["mapping"].get("delimiter").is_none(), "{batch}");
    assert!(batch["mapping"].get("encoding").is_none(), "{batch}");

    // The same mapping without the two members has the same digest.
    let without = json!({ "format": "json", "fields": fields });
    let response = w.call("PUT", &put, Some(mapping(3, without))).await;
    assert_eq!(response.status, 202, "{}", response.text);
    assert_eq!(digest(&id).await, switched);
}

#[tokio::test]
async fn an_upload_without_a_place_is_refused_before_its_body_is_read() {
    let w = World::new().await;
    let other = || OrganizationId::from_uuid(uuid::Uuid::new_v4());
    let place = |organization| w.uploads.try_acquire(organization).expect("a place");

    // Another organization at its cap does not stop this one.
    let first = other();
    let _held = [place(first), place(first)];
    assert!(w.uploads.try_acquire(first).is_none());
    w.uploaded(FILE.as_bytes()).await;

    let second = other();
    let _rest = [place(second), place(second)];
    let polled = Arc::new(AtomicBool::new(false));
    let seen = polled.clone();
    let body = Body::from_stream(futures_util::stream::poll_fn(move |_| {
        seen.store(true, Ordering::SeqCst);
        Poll::Ready(None::<Result<Vec<u8>, std::io::Error>>)
    }));
    let response = send(&w.router, w.upload_request(body)).await;
    assert_eq!(response.status, 503, "{}", response.text);
    assert!(!polled.load(Ordering::SeqCst));
}

#[tokio::test]
async fn a_client_that_leaves_during_the_write_keeps_the_upload_place() {
    let w = World::new().await;
    let _held = w.uploads.try_acquire(w.organization).expect("a place");
    // Holds the store task at its first write.
    let mut lock = w.app.pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE upload_orphans IN EXCLUSIVE MODE")
        .execute(&mut *lock)
        .await
        .unwrap();
    let body = format!(
        "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; \
         filename=\"a.csv\"\r\n\r\n{FILE}\r\n--{BOUNDARY}--\r\n"
    );
    let request = w.upload_request(Body::from(body));
    let router = w.router.clone();
    let posted = tokio::spawn(async move { send(&router, request).await });
    loop {
        let waits: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_locks
             WHERE NOT granted AND relation = 'upload_orphans'::regclass)",
        )
        .fetch_one(&mut *lock)
        .await
        .unwrap();
        if waits {
            break;
        }
        assert!(!posted.is_finished(), "the upload did not reach the write");
        tokio::task::yield_now().await;
    }
    posted.abort();
    assert!(posted.await.is_err_and(|error| error.is_cancelled()));
    assert!(w.uploads.try_acquire(w.organization).is_none());

    lock.commit().await.unwrap();
    while w.uploads.try_acquire(w.organization).is_none() {
        tokio::task::yield_now().await;
    }
}

#[tokio::test]
async fn a_nul_in_a_mapping_string_is_refused_without_its_value() {
    let w = World::new().await;
    let id = w.uploaded(FILE.as_bytes()).await;
    w.inspect().await;
    let job = uuid::Uuid::new_v4().to_string();
    let stage = uuid::Uuid::new_v4().to_string();
    let cases = [
        (
            json!({ "values": { "job": { "CANARY\u{0}": null } } }),
            "/mapping/values/job",
        ),
        (
            json!({ "values": { "stage": { job: { "CANARY\u{0}": stage } } } }),
            "/mapping/values/stage",
        ),
        (
            json!({ "defaults": { "country_code": "CANARY\u{0}" } }),
            "/mapping/defaults/country_code",
        ),
        (
            json!({ "defaults": { "locale": "CANARY\u{0}" } }),
            "/mapping/defaults/locale",
        ),
    ];
    for (mut sent, pointer) in cases {
        // A parser override is stored before the mapping rules are checked.
        sent["delimiter"] = json!(",");
        sent["fields"] = json!({});
        let response = w
            .call("PUT", &format!("/{id}/mapping"), Some(mapping(0, sent)))
            .await;
        assert_eq!(response.status, 422, "{}", response.text);
        assert_eq!(response.json()["errors"][0]["pointer"], pointer);
        assert!(!response.text.contains("CANARY"), "{}", response.text);
    }
}

#[tokio::test]
async fn a_batch_that_cannot_be_ended_does_not_stop_the_sweep() {
    let w = World::new().await;
    let one = w.uploaded(FILE.as_bytes()).await;
    let two = w.uploaded(FILE.as_bytes()).await;
    // The sweep takes the batches by ID.
    let (first, second) = if one < two { (one, two) } else { (two, one) };
    sqlx::query("DELETE FROM underway.task")
        .execute(&w.app.pool)
        .await
        .unwrap();
    sqlx::raw_sql(&format!(
        "CREATE FUNCTION refuse_batch() RETURNS trigger LANGUAGE plpgsql
         AS $$ BEGIN RAISE EXCEPTION 'refused'; END $$;
         CREATE TRIGGER refuse_batch BEFORE UPDATE ON import_batches
         FOR EACH ROW WHEN (OLD.id = '{first}') EXECUTE FUNCTION refuse_batch();"
    ))
    .execute(&w.app.pool)
    .await
    .unwrap();

    let later = w
        .app
        .clock
        .now()
        .checked_add(SignedDuration::from_mins(15))
        .unwrap();
    assert!(jobs::sweep(&w.app.pool, later).await.is_err());
    assert_eq!(w.batch(&first).await["status"], "inspecting");
    assert_eq!(w.batch(&second).await["status"], "failed");
}
