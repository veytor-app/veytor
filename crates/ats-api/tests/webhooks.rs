//! ATS-014 S2: signed webhooks (MCP and webhooks spec §6.4 to §6.7, §7.5), over HTTP for the
//! routes and the gate, and through the dispatcher with the recording transport.

mod common;

use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use ats_api::app::{AppState, AuthConfig, LayerConfig};
use ats_core::ai::{Clock, ManualClock};
use ats_core::auth::{OrgRole, SessionSettings};
use ats_core::ids::{ApiKeyId, BusinessUnitId, JobId, OrganizationId};
use ats_core::jobs::workflow;
use ats_core::repo::candidates::CreatedBy;
use ats_core::testing;
use ats_core::webhooks::dispatch::{self, ATTEMPT_BUDGET, CLAIM, Dispatcher};
use ats_core::webhooks::places::{PER_ENDPOINT, PER_ORGANIZATION, Places};
use ats_core::webhooks::settings::WebhookSettings;
use ats_core::webhooks::transport::{
    Admission, Attempt, Outcome, RecordingWebhookTransport, SendError, WebhookTransport,
};
use ats_core::webhooks::{DISPATCH_QUEUE, DispatchInput};
use ats_workers::webhooks::{DispatchQueue, WebhookWorkerSettings};
use ats_workers::{WorkerSettings, Workers};
use axum::Router;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::{Semaphore, mpsc};
use tokio::task::JoinSet;
use underway::{Job, To};
use uuid::Uuid;

use common::{AuthApp, ORIGIN, TestResponse, call};

const URL: &str = "https://hooks.example.com/veytor?token=canary-url";
const LOCK: Duration = Duration::from_secs(5);

struct World {
    app: Arc<AuthApp>,
    router: Router,
    organization: OrganizationId,
    unit: BusinessUnitId,
    owner: String,
    transport: Arc<RecordingWebhookTransport>,
}

fn router(app: &AuthApp, keys: bool) -> Router {
    let mut state = AppState::new(app.pool.clone(), testing::digest_keys())
        .with_clock(app.clock.clone())
        .with_passwords(app.passwords.clone())
        .with_auth(AuthConfig {
            public_origin: Some(ORIGIN.to_owned()),
            sessions: SessionSettings::default(),
            trusted_proxies: Vec::new(),
        })
        .with_webhooks(WebhookSettings {
            own_origin: Some(ORIGIN.to_owned()),
            ..WebhookSettings::default()
        });
    if keys {
        state = state.with_secrets(common::test_secret_keys());
    }
    ats_api::app::router(state, LayerConfig::default())
}

impl World {
    async fn new() -> Self {
        let app = Arc::new(AuthApp::new().await);
        let (organization, unit) = testing::create_organization(&app.pool, "acme").await;
        let owner = testing::insert_user(
            &app.pool,
            organization,
            "owner@acme.example.com",
            OrgRole::Owner,
            None,
        )
        .await;
        let owner = common::session_for(&app.pool, organization, owner).await;
        Self {
            router: router(&app, true),
            app,
            organization,
            unit,
            owner,
            transport: Arc::default(),
        }
    }

    /// A second organization of the same deployment.
    async fn other_organization(&self) -> World {
        let (organization, unit) = testing::create_organization(&self.app.pool, "globex").await;
        let owner = testing::insert_user(
            &self.app.pool,
            organization,
            "owner@globex.example.com",
            OrgRole::Owner,
            None,
        )
        .await;
        World {
            router: self.router.clone(),
            app: self.app.clone(),
            organization,
            unit,
            owner: common::session_for(&self.app.pool, organization, owner).await,
            transport: self.transport.clone(),
        }
    }

    async fn call(&self, method: &str, uri: &str, body: Option<Value>) -> TestResponse {
        self.app.clock.advance(Duration::from_secs(1));
        call(&self.router, method, uri, &self.owner, body).await
    }

    async fn ok(&self, method: &str, uri: &str, body: Option<Value>) -> Value {
        let response = self.call(method, uri, body).await;
        assert!(
            response.status.is_success(),
            "{method} {uri}: {}",
            response.text
        );
        if response.text.is_empty() {
            Value::Null
        } else {
            response.json()
        }
    }

    async fn endpoint(&self, url: &str) -> Value {
        let body = json!({ "url": url, "events": ["job.approval_requested"] });
        self.ok("POST", "/v1/webhook-endpoints", Some(body)).await
    }

    /// A draft job, ready to submit.
    async fn draft_job(&self) -> JobId {
        let job = self.create_job().await;
        JobId::from_uuid(Uuid::parse_str(job["id"].as_str().unwrap()).unwrap())
    }

    /// What `workflow::submit` needs, for a test that drives it on its own transaction.
    fn submit_context(&self) -> workflow::Context {
        workflow::Context {
            unit: self.unit,
            by: CreatedBy::ApiKey(ApiKeyId::new()),
            trace_id: None,
            now: Clock::now(self.app.clock.as_ref()),
            confirmed: None,
            indexing: Default::default(),
        }
    }

    async fn create_job(&self) -> Value {
        let jobs = format!("/v1/business-units/{}/jobs", self.unit);
        let content = json!({
            "title": "Engineer",
            "description": "Build and run the services.",
            "contract_type": "full_time",
            "location_subdivision_code": "US-TX",
            "requirements_json": { "criteria": [
                { "name": "Rust", "description": "Services.", "weight": 100, "must_have": true },
            ] },
        });
        self.ok("POST", &jobs, Some(content)).await
    }

    async fn submit_job(&self) -> (Value, Value) {
        let job = self.create_job().await;
        let jobs = format!("/v1/business-units/{}/jobs", self.unit);
        let uri = format!("{jobs}/{}/submit", job["id"].as_str().unwrap());
        let submitted = self.ok("POST", &uri, None).await;
        (job, submitted)
    }

    async fn dispatcher(&self) -> Dispatcher {
        Dispatcher {
            pool: self.app.pool.clone(),
            keys: Some(common::test_secret_keys()),
            settings: Arc::new(WebhookSettings::default()),
            clock: self.app.clock.clone(),
            transport: self.transport.clone(),
            queue: Arc::new(DispatchQueue::build(self.app.pool.clone()).await.unwrap()),
            lock_timeout: LOCK,
            monotonic: Arc::new(Instant::now),
            jitter: Arc::new(|| 0),
            places: Places::default(),
        }
    }

    fn input(&self, delivery: &str) -> DispatchInput {
        DispatchInput {
            organization_id: self.organization.as_uuid(),
            delivery_id: Uuid::parse_str(delivery).unwrap(),
        }
    }

    async fn attempt(&self, delivery: &str) {
        self.dispatcher()
            .await
            .attempt(self.input(delivery))
            .await
            .unwrap();
    }

    async fn deliveries(&self, endpoint: &Value) -> Vec<Value> {
        let uri = format!("{}/deliveries", path(endpoint));
        self.ok("GET", &uri, None).await["items"]
            .as_array()
            .unwrap()
            .clone()
    }

    /// A test delivery to a fresh endpoint.
    async fn test_delivery(&self) -> (Value, String) {
        let endpoint = self.endpoint(URL).await;
        let sent = self
            .ok("POST", &format!("{}/test", path(&endpoint)), None)
            .await;
        (endpoint, sent["delivery_id"].as_str().unwrap().to_owned())
    }

    /// One column of rows of this organization, read as its tenant.
    async fn rows(&self, sql: &'static str) -> Vec<String> {
        let mut tx = self.app.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
            .bind(self.organization.to_string())
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query_scalar(sql).fetch_all(&mut *tx).await.unwrap()
    }

    async fn queued(&self) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM underway.task WHERE task_queue_name = 'webhooks.dispatch'",
        )
        .fetch_one(&self.app.pool)
        .await
        .unwrap()
    }
}

fn path(endpoint: &Value) -> String {
    format!("/v1/webhook-endpoints/{}", endpoint["id"].as_str().unwrap())
}

/// HMAC-SHA256 written from RFC 2104, so the check shares no code with the signer.
fn hmac_sha256(key: &[u8], message: &[u8]) -> String {
    let mut block = [0u8; 64];
    if key.len() > 64 {
        block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let pad = |byte: u8| block.map(|b| b ^ byte);
    let inner = Sha256::new()
        .chain_update(pad(0x36))
        .chain_update(message)
        .finalize();
    let outer = Sha256::new()
        .chain_update(pad(0x5c))
        .chain_update(inner)
        .finalize();
    outer.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn header<'a>(headers: &'a [(&'static str, String)], name: &str) -> &'a str {
    &headers.iter().find(|(n, _)| *n == name).expect(name).1
}

/// Whether the signature of a sent attempt is the one `secret` makes; returns its `t`.
fn signed_at(attempt: &ats_core::webhooks::transport::Attempt, secret: &str) -> Option<i64> {
    let (t, v1) = header(&attempt.headers, "x-veytor-signature")
        .strip_prefix("t=")?
        .split_once(",v1=")?;
    let message = [t.as_bytes(), b".", &attempt.body].concat();
    (hmac_sha256(secret.as_bytes(), &message) == v1).then(|| t.parse().unwrap())
}

#[tokio::test]
async fn the_secret_is_shown_once_stored_encrypted_and_rotated() {
    let world = World::new().await;
    let created = world.endpoint(URL).await;
    let secret = created["secret"].as_str().unwrap();
    assert!(
        secret.starts_with("whsec_") && secret.len() == 58,
        "{secret}"
    );

    let read = world.ok("GET", &path(&created), None).await;
    assert!(read.get("secret").is_none());
    let listed = world.ok("GET", "/v1/webhook-endpoints", None).await;
    assert!(listed["items"][0].get("secret").is_none());
    let stored = world
        .rows("SELECT encode(secret_ciphertext, 'escape') FROM webhook_endpoints")
        .await;
    assert!(!stored[0].contains("whsec_"));

    let uri = format!("{}/rotate-secret", path(&created));
    let rotated = world.ok("POST", &uri, None).await;
    assert_ne!(rotated["secret"], created["secret"]);
    assert_ne!(rotated["secret_rotated_at"], created["secret_rotated_at"]);

    let disable = json!({ "enabled": false, "description": "Ops" });
    world.ok("PATCH", &path(&created), Some(disable)).await;
    world.ok("DELETE", &path(&created), None).await;

    let audit = world
        .rows(
            "SELECT action || ' ' || details::text FROM audit_logs
             WHERE action LIKE 'webhook%' ORDER BY occurred_at",
        )
        .await;
    assert_eq!(audit.len(), 4, "{audit:?}");
    assert!(
        audit
            .iter()
            .all(|row| !row.contains("canary") && !row.contains("whsec_")),
        "{audit:?}"
    );
    assert!(audit[2].contains("\"description\"") && audit[2].contains("\"enabled\""));
}

#[tokio::test]
async fn refused_requests_store_nothing() {
    let world = World::new().await;
    for (url, rule) in [
        ("http://hooks.example.com/", "scheme"),
        ("ftp://hooks.example.com/", "scheme"),
        ("hooks.example.com", "scheme"),
        ("https://user:pass@hooks.example.com/", "userinfo"),
        ("https://127.0.0.1/", "blocked_address"),
        ("https://[::1]/", "blocked_address"),
        ("https://169.254.169.254/latest", "blocked_address"),
        ("https://0x7f.1/", "blocked_address"),
        (ORIGIN, "own_origin"),
    ] {
        let body = json!({ "url": url, "events": ["job.approval_requested"] });
        let response = world
            .call("POST", "/v1/webhook-endpoints", Some(body))
            .await;
        assert_eq!(response.status, 422, "{url}: {}", response.text);
        assert_eq!(response.json()["code"], rule, "{url}");
    }
    for events in [json!([]), json!(["webhook.test"])] {
        let body = json!({ "url": URL, "events": events });
        let response = world
            .call("POST", "/v1/webhook-endpoints", Some(body))
            .await;
        assert_eq!(response.status, 422, "{}", response.text);
    }

    let without_keys = router(&world.app, false);
    let body = json!({ "url": URL, "events": ["job.approval_requested"] });
    let response = call(
        &without_keys,
        "POST",
        "/v1/webhook-endpoints",
        &world.owner,
        Some(body.clone()),
    )
    .await;
    assert_eq!(response.status, 503, "{}", response.text);
    assert!(response.text.contains("encryption-not-configured"));
    assert!(
        world
            .rows("SELECT url FROM webhook_endpoints")
            .await
            .is_empty()
    );

    for _ in 0..10 {
        world.endpoint(URL).await;
    }
    let eleventh = world
        .call("POST", "/v1/webhook-endpoints", Some(body))
        .await;
    assert_eq!(eleventh.status, 409, "{}", eleventh.text);
    assert_eq!(eleventh.json()["code"], "webhooks.limit");
}

#[tokio::test]
async fn only_an_owner_or_admin_of_the_organization_manages_endpoints() {
    let world = World::new().await;
    let endpoint = world.endpoint(URL).await;
    let member = testing::insert_user(
        &world.app.pool,
        world.organization,
        "member@acme.example.com",
        OrgRole::Member,
        None,
    )
    .await;
    let member = common::session_for(&world.app.pool, world.organization, member).await;
    let denied = call(&world.router, "GET", "/v1/webhook-endpoints", &member, None).await;
    assert_eq!(denied.status, 403, "{}", denied.text);

    let (other, _) = testing::create_organization(&world.app.pool, "other").await;
    let stranger = testing::insert_user(
        &world.app.pool,
        other,
        "owner@other.example.com",
        OrgRole::Owner,
        None,
    )
    .await;
    let stranger = common::session_for(&world.app.pool, other, stranger).await;
    for (method, uri) in [
        ("GET", path(&endpoint)),
        ("DELETE", path(&endpoint)),
        ("POST", format!("{}/test", path(&endpoint))),
        ("POST", format!("{}/rotate-secret", path(&endpoint))),
        ("GET", format!("{}/deliveries", path(&endpoint))),
    ] {
        let response = call(&world.router, method, &uri, &stranger, None).await;
        assert_eq!(response.status, 404, "{method} {uri}: {}", response.text);
    }
}

#[tokio::test]
async fn a_submission_writes_one_event_and_a_delivery_per_subscribed_endpoint() {
    let world = World::new().await;
    // Without an endpoint nothing is written.
    world.submit_job().await;
    assert!(
        world
            .rows("SELECT type FROM webhook_events")
            .await
            .is_empty()
    );

    world.endpoint(URL).await;
    world.endpoint("https://second.example.com/").await;
    let disabled = json!({ "url": URL, "events": ["job.approval_requested"], "enabled": false });
    world
        .ok("POST", "/v1/webhook-endpoints", Some(disabled))
        .await;
    let elsewhere = json!({ "url": URL, "events": ["offer.approval_requested"] });
    world
        .ok("POST", "/v1/webhook-endpoints", Some(elsewhere))
        .await;

    let (job, submitted) = world.submit_job().await;

    let events = world.rows("SELECT data::text FROM webhook_events").await;
    assert_eq!(events.len(), 1);
    let data: Value = serde_json::from_str(&events[0]).unwrap();
    assert_eq!(data["job_id"], job["id"]);
    assert_eq!(data["approval_id"], submitted["pending_approval"]["id"]);
    assert_eq!(data.as_object().unwrap().len(), 3);
    assert_eq!(
        world
            .rows("SELECT status FROM webhook_deliveries")
            .await
            .len(),
        2
    );
    assert_eq!(world.queued().await, 2);
}

#[tokio::test]
async fn a_rolled_back_submission_writes_nothing() {
    let world = World::new().await;
    world.endpoint(URL).await;
    let job = world.draft_job().await;
    let queue = DispatchQueue::build(world.app.pool.clone()).await.unwrap();
    let mut tx = testing::tenant_tx(&world.app.pool, world.organization).await;
    workflow::submit(&mut tx, &world.submit_context(), job, &queue)
        .await
        .unwrap();
    // The transaction fails after the emit.
    drop(tx);

    assert!(
        world
            .rows("SELECT type FROM webhook_events")
            .await
            .is_empty()
    );
    assert!(
        world
            .rows("SELECT status FROM webhook_deliveries")
            .await
            .is_empty()
    );
    assert_eq!(world.queued().await, 0);
}

#[tokio::test]
async fn a_disable_waits_for_a_running_emit_and_cancels_its_delivery() {
    let world = World::new().await;
    let endpoint = world.endpoint(URL).await;
    let job = world.create_job().await;
    // Stops the emit at its event insert: the subscribers are selected, and no delivery row
    // holds the endpoint yet.
    let mut holder = testing::tenant_tx(&world.app.pool, world.organization).await;
    testing::execute_plain(&mut holder, "LOCK TABLE webhook_events IN EXCLUSIVE MODE").await;
    let pid = testing::backend_pid(&mut holder).await;

    let (router, owner) = (world.router.clone(), world.owner.clone());
    let uri = format!(
        "/v1/business-units/{}/jobs/{}/submit",
        world.unit,
        job["id"].as_str().unwrap()
    );
    let submit = tokio::spawn(async move {
        let response = call(&router, "POST", &uri, &owner, None).await;
        (response.status, response.text)
    });
    testing::until_waiters_on(&world.app.pool, pid, 1).await;

    let (router, owner, uri) = (world.router.clone(), world.owner.clone(), path(&endpoint));
    let mut disable = tokio::spawn(async move {
        let body = Some(json!({ "enabled": false }));
        let response = call(&router, "PATCH", &uri, &owner, body).await;
        (response.status, response.text)
    });
    // The disable queues behind the emit, which queues behind the holder.
    testing::until_waiters_on_or_done(&world.app.pool, pid, 2, &mut disable).await;
    holder.commit().await.unwrap();
    for (status, text) in [submit.await.unwrap(), disable.await.unwrap()] {
        assert!(status.is_success(), "{text}");
    }
    let enable = json!({ "enabled": true });
    world.ok("PATCH", &path(&endpoint), Some(enable)).await;

    let row = world.deliveries(&endpoint).await[0].clone();
    assert_eq!(row["status"], "cancelled");
    world.attempt(row["id"].as_str().unwrap()).await;
    assert!(world.transport.sent().is_empty());
}

#[tokio::test]
async fn an_attempt_too_close_to_the_end_of_its_claim_writes_nothing() {
    // The claim outlasts the attempt budget by a wide margin.
    assert!(CLAIM >= ATTEMPT_BUDGET + Duration::from_secs(14 * 60));

    let world = World::new().await;
    let (endpoint, delivery) = world.test_delivery().await;
    let (base, passed) = (Instant::now(), Arc::new(AtomicU64::new(0)));
    let mut stalled = world.dispatcher().await;
    let elapsed = passed.clone();
    stalled.monotonic =
        Arc::new(move || base + Duration::from_millis(elapsed.load(Ordering::SeqCst)));
    // The worker stalls between its claim and admission, until the rest of the budget no
    // longer fits in the claim.
    world.transport.before_admission(move || {
        let stall = CLAIM - ATTEMPT_BUDGET;
        passed.store(stall.as_millis().try_into().unwrap(), Ordering::SeqCst);
        std::future::ready(())
    });
    stalled.attempt(world.input(&delivery)).await.unwrap();

    assert!(world.transport.sent().is_empty());
    let row = world.deliveries(&endpoint).await[0].clone();
    assert_eq!(row["status"], "pending");
    assert_eq!(row["attempts"], 1);

    // Once the claim expires, another attempt takes a new one and its result stands.
    world.app.clock.advance(CLAIM);
    world.attempt(&delivery).await;
    let row = world.deliveries(&endpoint).await[0].clone();
    assert_eq!(row["status"], "succeeded");
    assert_eq!(row["attempts"], 2);
    assert_eq!(world.transport.sent().len(), 1);
}

#[tokio::test]
async fn every_attempt_sends_the_same_body_signed_for_its_own_time() {
    let world = World::new().await;
    let endpoint = world.endpoint(URL).await;
    let secret = endpoint["secret"].as_str().unwrap().to_owned();
    world.submit_job().await;
    let delivery = world.deliveries(&endpoint).await[0]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    world.transport.status(500);
    world.attempt(&delivery).await;
    // Not due yet: nothing is sent.
    world.attempt(&delivery).await;
    assert_eq!(world.transport.sent().len(), 1);
    world.app.clock.advance(Duration::from_secs(60));
    world.attempt(&delivery).await;

    let done = &world.deliveries(&endpoint).await[0];
    assert_eq!(done["status"], "succeeded");
    assert_eq!(done["attempts"], 2);
    let uri = format!("{}/deliveries/{delivery}/redeliver", path(&endpoint));
    let again = world.ok("POST", &uri, None).await;
    let again = again["delivery_id"].as_str().unwrap();
    // A pending delivery cannot be redelivered again.
    let uri = format!("{}/deliveries/{again}/redeliver", path(&endpoint));
    assert_eq!(world.call("POST", &uri, None).await.status, 409);
    world.attempt(again).await;

    let sent = world.transport.sent();
    assert_eq!(sent.len(), 3);
    assert!(sent.iter().all(|attempt| attempt.body == sent[0].body));
    let times: Vec<_> = sent
        .iter()
        .map(|attempt| signed_at(attempt, &secret).expect("a valid signature"))
        .collect();
    assert!(times[0] < times[1] && times[1] < times[2], "{times:?}");
    assert_eq!(header(&sent[0].headers, "content-type"), "application/json");
    assert_eq!(header(&sent[0].headers, "user-agent"), "Veytor-Webhooks/1");
    assert_eq!(
        header(&sent[0].headers, "x-veytor-event"),
        "job.approval_requested"
    );
    assert_eq!(header(&sent[0].headers, "x-veytor-delivery"), delivery);
    assert_eq!(header(&sent[1].headers, "x-veytor-delivery"), delivery);
    let body: Value = serde_json::from_slice(&sent[0].body).unwrap();
    assert_eq!(body["type"], "job.approval_requested");
    assert_eq!(body["organization_id"], world.organization.to_string());
    assert_eq!(body["business_unit_id"], world.unit.to_string());
}

#[tokio::test]
async fn retries_follow_the_schedule_and_end_after_the_eighth_attempt() {
    let world = World::new().await;
    let (endpoint, delivery) = world.test_delivery().await;
    for minutes in [1, 4, 16, 64, 256, 360, 360] {
        world.transport.status(503);
        world.attempt(&delivery).await;
        let row = &world.deliveries(&endpoint).await[0];
        assert_eq!(row["status"], "pending");
        let waited: jiff::Timestamp = row["next_attempt_at"].as_str().unwrap().parse().unwrap();
        let attempted: jiff::Timestamp = row["last_attempt_at"].as_str().unwrap().parse().unwrap();
        // The listing advanced the clock after the attempt, so measure from the row.
        assert_eq!(waited.as_second() - attempted.as_second(), minutes * 60);
        world
            .app
            .clock
            .advance(Duration::from_secs(minutes as u64 * 60));
    }
    world.transport.status(503);
    world.attempt(&delivery).await;
    let row = &world.deliveries(&endpoint).await[0];
    assert_eq!(row["status"], "failed");
    assert_eq!(row["attempts"], 8);
    assert_eq!(row["last_error"], "http_status");
    assert_eq!(world.transport.sent().len(), 8);
}

#[tokio::test]
async fn each_outcome_retries_or_fails_as_specified() {
    let world = World::new().await;
    let response = |status, retry_after: Option<&str>| Outcome::Response {
        status,
        retry_after: retry_after.map(str::to_owned),
    };
    let endpoint = world.endpoint(URL).await;
    for (outcome, status, error, wait) in [
        (response(204, None), "succeeded", Value::Null, None),
        (
            response(408, None),
            "pending",
            json!("http_status"),
            Some(60),
        ),
        (
            response(429, Some("3600")),
            "pending",
            json!("http_status"),
            Some(3600),
        ),
        (
            response(429, Some("999999")),
            "pending",
            json!("http_status"),
            Some(21600),
        ),
        (response(400, None), "failed", json!("http_status"), None),
        (response(302, None), "failed", json!("redirect"), None),
        (
            Outcome::Failed(SendError::Timeout),
            "pending",
            json!("timeout"),
            Some(60),
        ),
        (
            Outcome::Failed(SendError::Connect),
            "pending",
            json!("connect"),
            Some(60),
        ),
        (
            Outcome::Failed(SendError::Dns),
            "pending",
            json!("dns"),
            Some(60),
        ),
        (
            Outcome::Failed(SendError::Tls),
            "pending",
            json!("tls"),
            Some(60),
        ),
        (
            Outcome::Failed(SendError::BlockedAddress),
            "failed",
            json!("blocked_address"),
            None,
        ),
    ] {
        let sent = world
            .ok("POST", &format!("{}/test", path(&endpoint)), None)
            .await;
        let delivery = sent["delivery_id"].as_str().unwrap();
        world.transport.script(outcome.clone());
        world.attempt(delivery).await;
        let row = world.deliveries(&endpoint).await[0].clone();
        assert_eq!(row["status"], status, "{outcome:?}");
        assert_eq!(row["last_error"], error, "{outcome:?}");
        let waited = row["next_attempt_at"].as_str().map(|next| {
            let next: jiff::Timestamp = next.parse().unwrap();
            let attempted: jiff::Timestamp =
                row["last_attempt_at"].as_str().unwrap().parse().unwrap();
            next.as_second() - attempted.as_second()
        });
        assert_eq!(waited, wait, "{outcome:?}");
    }
}

#[tokio::test]
async fn a_claim_fences_other_workers_and_a_lost_one_is_retried() {
    let world = World::new().await;
    let (endpoint, delivery) = world.test_delivery().await;
    let dispatcher = world.dispatcher().await;
    let (second, input) = (dispatcher.clone(), world.input(&delivery));
    // While the first worker holds the claim, a second one does nothing.
    world.transport.before_admission(move || {
        let (second, input) = (second.clone(), input);
        async move { second.attempt(input).await.unwrap() }
    });
    dispatcher.attempt(world.input(&delivery)).await.unwrap();
    assert_eq!(world.transport.sent().len(), 1);
    assert_eq!(world.deliveries(&endpoint).await[0]["attempts"], 1);

    // A worker that dies holding a claim: its attempt is counted and the sweep enqueues again.
    let (lost_endpoint, lost) = world.test_delivery().await;
    let dead = world.dispatcher().await;
    let input = world.input(&lost);
    let (held, holds) = tokio::sync::oneshot::channel::<()>();
    let held = Arc::new(std::sync::Mutex::new(Some(held)));
    world.transport.before_admission(move || {
        if let Some(held) = held.lock().unwrap().take() {
            let _ = held.send(());
        }
        std::future::pending::<()>()
    });
    let task = tokio::spawn(async move { dead.attempt(input).await });
    holds.await.unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    let queued = world.queued().await;
    let queue = DispatchQueue::build(world.app.pool.clone()).await.unwrap();
    let recover = async || {
        dispatch::recover(&world.app.pool, world.app.clock.as_ref(), &queue, LOCK)
            .await
            .unwrap()
    };
    assert_eq!(recover().await, 0);
    world.app.clock.advance(Duration::from_secs(16 * 60));
    assert_eq!(recover().await, 1);
    assert_eq!(world.queued().await, queued + 1);
    world.attempt(&lost).await;
    let row = &world.deliveries(&lost_endpoint).await[0];
    assert_eq!(row["status"], "succeeded");
    assert_eq!(row["attempts"], 2);
}

#[tokio::test]
async fn nothing_is_written_after_a_disable_a_delete_or_a_url_change() {
    for change in ["disable", "delete", "url"] {
        let world = World::new().await;
        let endpoint = world.endpoint(URL).await;
        world.submit_job().await;
        let delivery = world.deliveries(&endpoint).await[0]["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let (router, owner, uri) = (world.router.clone(), world.owner.clone(), path(&endpoint));
        world.transport.before_admission(move || {
            let (router, owner, uri) = (router.clone(), owner.clone(), uri.clone());
            async move {
                let (method, body) = match change {
                    "disable" => ("PATCH", Some(json!({ "enabled": false }))),
                    "delete" => ("DELETE", None),
                    _ => ("PATCH", Some(json!({ "url": "https://new.example.com/" }))),
                };
                let response = call(&router, method, &uri, &owner, body).await;
                assert!(response.status.is_success(), "{}", response.text);
            }
        });
        world.attempt(&delivery).await;
        let sent = world.transport.sent();
        match change {
            "url" => {
                // Validation restarted: only the new URL is written to.
                assert_eq!(sent.len(), 1);
                assert_eq!(sent[0].target.as_str(), "https://new.example.com/");
            }
            _ => assert!(sent.is_empty(), "{change}"),
        }
        if change == "disable" {
            let row = &world.deliveries(&endpoint).await[0];
            assert_eq!(row["status"], "cancelled");
            // Enabling again resumes nothing.
            let enable = json!({ "enabled": true });
            world.ok("PATCH", &path(&endpoint), Some(enable)).await;
            world.attempt(&delivery).await;
            assert!(world.transport.sent().is_empty());
        }
    }
}

#[tokio::test]
async fn a_request_admitted_before_a_disable_completes_and_its_result_is_discarded() {
    let world = World::new().await;
    let (endpoint, delivery) = world.test_delivery().await;
    let (router, owner, uri) = (world.router.clone(), world.owner.clone(), path(&endpoint));
    world.transport.after_admission(move || {
        let (router, owner, uri) = (router.clone(), owner.clone(), uri.clone());
        async move {
            let body = Some(json!({ "enabled": false }));
            call(&router, "PATCH", &uri, &owner, body).await;
        }
    });
    world.attempt(&delivery).await;
    assert_eq!(world.transport.sent().len(), 1);
    assert_eq!(world.deliveries(&endpoint).await[0]["status"], "cancelled");

    // A test event still reaches a disabled endpoint.
    let sent = world
        .ok("POST", &format!("{}/test", path(&endpoint)), None)
        .await;
    world.attempt(sent["delivery_id"].as_str().unwrap()).await;
    assert_eq!(world.transport.sent().len(), 2);
}

#[tokio::test]
async fn rotation_signs_the_next_attempt_and_the_sweep_drops_month_old_events() {
    let world = World::new().await;
    let (endpoint, delivery) = world.test_delivery().await;
    let rotated = world
        .ok("POST", &format!("{}/rotate-secret", path(&endpoint)), None)
        .await;
    world.attempt(&delivery).await;
    let sent = world.transport.sent();
    assert!(signed_at(&sent[0], rotated["secret"].as_str().unwrap()).is_some());
    assert!(signed_at(&sent[0], endpoint["secret"].as_str().unwrap()).is_none());

    let purge = async || {
        dispatch::purge(&world.app.pool, world.app.clock.as_ref())
            .await
            .unwrap()
    };
    assert_eq!(purge().await, 0);
    world
        .app
        .clock
        .advance(Duration::from_secs(31 * 24 * 60 * 60));
    assert_eq!(purge().await, 1);
    assert!(
        world
            .rows("SELECT status FROM webhook_deliveries")
            .await
            .is_empty()
    );
}

/// The delay of the newest queued attempt, in milliseconds.
async fn last_delay(world: &World) -> i64 {
    sqlx::query_scalar(
        "SELECT (extract(epoch FROM delay) * 1000)::bigint FROM underway.task
         WHERE task_queue_name = 'webhooks.dispatch' ORDER BY created_at DESC LIMIT 1",
    )
    .fetch_one(&world.app.pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_task_that_comes_before_its_delivery_is_due_is_queued_again_for_the_rest() {
    let world = World::new().await;
    let (endpoint, delivery) = world.test_delivery().await;
    world.transport.status(503);
    world.attempt(&delivery).await;
    // Due 60 seconds after the attempt; the listing takes one of them.
    assert_eq!(world.deliveries(&endpoint).await[0]["status"], "pending");
    world
        .app
        .clock
        .advance(Duration::from_secs(59) - Duration::from_micros(1500));
    let queued = world.queued().await;

    world.attempt(&delivery).await;
    assert_eq!(world.transport.sent().len(), 1);
    assert_eq!(world.queued().await, queued + 1);
    // Rounded up, so that the task does not come early again.
    assert_eq!(last_delay(&world).await, 2);

    world.app.clock.advance(Duration::from_micros(1500));
    world.attempt(&delivery).await;
    assert_eq!(world.transport.sent().len(), 2);
    assert_eq!(world.queued().await, queued + 1);
    let row = &world.deliveries(&endpoint).await[0];
    assert_eq!(row["status"], "succeeded");
    assert_eq!(row["attempts"], 2);
}

#[tokio::test]
async fn an_early_task_queues_nothing_under_a_live_claim_or_after_the_end() {
    let world = World::new().await;
    let (_, delivery) = world.test_delivery().await;
    let dispatcher = world.dispatcher().await;
    // A worker whose clock is behind finds the delivery not due yet.
    let mut behind = dispatcher.clone();
    behind.clock = Arc::new(ManualClock::new(
        Clock::now(world.app.clock.as_ref()) - jiff::SignedDuration::from_secs(60),
    ));
    let (second, input, pool) = (
        behind.clone(),
        world.input(&delivery),
        world.app.pool.clone(),
    );
    let queued = world.queued().await;
    world.transport.before_admission(move || {
        let (second, pool) = (second.clone(), pool.clone());
        async move {
            second.attempt(input).await.unwrap();
            let now_queued: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM underway.task WHERE task_queue_name = 'webhooks.dispatch'",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(now_queued, queued);
        }
    });
    dispatcher.attempt(world.input(&delivery)).await.unwrap();
    assert_eq!(world.transport.sent().len(), 1);

    behind.attempt(world.input(&delivery)).await.unwrap();
    assert_eq!(world.queued().await, queued);
    assert_eq!(world.transport.sent().len(), 1);
}

#[tokio::test]
async fn an_edit_of_a_disabled_endpoint_keeps_its_test_delivery() {
    let world = World::new().await;
    let endpoint = world.endpoint(URL).await;
    let disable = json!({ "enabled": false });
    world.ok("PATCH", &path(&endpoint), Some(disable)).await;
    let sent = world
        .ok("POST", &format!("{}/test", path(&endpoint)), None)
        .await;

    // It stays disabled, whether the change says so or not.
    for change in [
        json!({ "description": "Staging." }),
        json!({ "enabled": false, "url": "https://new.example.com/" }),
    ] {
        world.ok("PATCH", &path(&endpoint), Some(change)).await;
    }

    assert_eq!(world.deliveries(&endpoint).await[0]["status"], "pending");
    world.attempt(sent["delivery_id"].as_str().unwrap()).await;
    assert_eq!(world.transport.sent().len(), 1);
    assert_eq!(world.deliveries(&endpoint).await[0]["status"], "succeeded");
}

#[tokio::test]
async fn a_disabled_endpoint_refuses_a_redelivery_and_writes_nothing() {
    let world = World::new().await;
    let endpoint = world.endpoint(URL).await;
    world.submit_job().await;
    let delivery = world.deliveries(&endpoint).await[0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    world.attempt(&delivery).await;
    let disable = json!({ "enabled": false });
    world.ok("PATCH", &path(&endpoint), Some(disable)).await;

    let redeliver = |id: &str| format!("{}/deliveries/{id}/redeliver", path(&endpoint));
    let written = async || {
        (
            world.deliveries(&endpoint).await.len(),
            world.queued().await,
            world.rows("SELECT id::text FROM audit_logs").await.len(),
        )
    };
    let before = written().await;
    let refused = world.call("POST", &redeliver(&delivery), None).await;
    assert_eq!(refused.status, 409, "{}", refused.text);
    assert_eq!(refused.json()["code"], "webhooks.endpoint_disabled");
    assert_eq!(written().await, before);

    // A test delivery is still sent again (ADR 0020).
    let sent = world
        .ok("POST", &format!("{}/test", path(&endpoint)), None)
        .await;
    let test = sent["delivery_id"].as_str().unwrap();
    world.attempt(test).await;
    let again = world.ok("POST", &redeliver(test), None).await;
    world.attempt(again["delivery_id"].as_str().unwrap()).await;
    assert_eq!(world.transport.sent().len(), 3);

    // Enabled again, the refused delivery can be sent.
    let enable = json!({ "enabled": true });
    world.ok("PATCH", &path(&endpoint), Some(enable)).await;
    world.ok("POST", &redeliver(&delivery), None).await;
}

/// Every page of the delivery log for `query`, following the cursor.
async fn pages(world: &World, endpoint: &Value, query: &str) -> Vec<Vec<Value>> {
    let mut pages = Vec::new();
    let mut cursor = String::new();
    loop {
        let uri = format!("{}/deliveries?{query}{cursor}", path(endpoint));
        let page = world.ok("GET", &uri, None).await;
        pages.push(page["items"].as_array().unwrap().clone());
        let Some(next) = page["next_cursor"].as_str() else {
            return pages;
        };
        cursor = format!("&cursor={next}");
        assert!(pages.len() < 10, "the cursor does not end");
    }
}

#[tokio::test]
async fn the_delivery_log_pages_newest_first_and_keeps_its_status_filter() {
    let world = World::new().await;
    let endpoint = world.endpoint(URL).await;
    let test = format!("{}/test", path(&endpoint));
    let mut cancelled = Vec::new();
    // Sent without advancing the clock, so that pages also break between equal times.
    for n in 0..60 {
        if n % 20 == 0 {
            world.app.clock.advance(Duration::from_secs(1));
        }
        let response = call(&world.router, "POST", &test, &world.owner, None).await;
        assert!(response.status.is_success(), "{n}: {}", response.text);
        cancelled.push(response.json()["delivery_id"].as_str().unwrap().to_owned());
    }
    for enabled in [false, true] {
        let change = json!({ "enabled": enabled });
        world.ok("PATCH", &path(&endpoint), Some(change)).await;
    }
    let mut pending = Vec::new();
    for _ in 0..10 {
        let sent = world.ok("POST", &test, None).await;
        pending.push(sent["delivery_id"].as_str().unwrap().to_owned());
    }
    // The order of the table itself; the response carries no creation time.
    let newest_first = world
        .rows("SELECT id::text FROM webhook_deliveries ORDER BY created_at DESC, id DESC")
        .await;
    assert_eq!(newest_first.len(), 70);
    let cancelled_rows: Vec<String> = newest_first
        .iter()
        .filter(|id| cancelled.contains(id))
        .cloned()
        .collect();
    assert_eq!(cancelled_rows.len(), 60);
    // The pending ones were sent last.
    assert!(newest_first[..10].iter().all(|id| pending.contains(id)));

    for (query, expected, sizes) in [
        ("", &newest_first, [50, 20]),
        ("status=cancelled", &cancelled_rows, [50, 10]),
    ] {
        let pages = pages(&world, &endpoint, query).await;
        assert_eq!(
            pages.iter().map(Vec::len).collect::<Vec<_>>(),
            sizes,
            "{query}"
        );
        let listed: Vec<String> = pages
            .concat()
            .iter()
            .map(|row| row["id"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(&listed, expected, "{query}");
    }
    assert_eq!(
        pages(&world, &endpoint, "status=pending")
            .await
            .concat()
            .len(),
        10
    );
}

/// Holds a URL that names `hang` until released, panics on one that names `panic`, and answers `200` to
/// any other.
struct StuckTransport {
    hanging: mpsc::UnboundedSender<()>,
    /// Opened, it lets every hanging attempt, and each later one, answer.
    release: Arc<Semaphore>,
}

impl WebhookTransport for StuckTransport {
    fn send<'a>(
        &'a self,
        attempt: &'a Attempt,
        admission: &'a dyn Admission,
    ) -> Pin<Box<dyn Future<Output = Outcome> + Send + 'a>> {
        Box::pin(async move {
            assert!(admission.admit().await);
            let url = attempt.target.as_str();
            assert!(!url.contains("panic"), "the transport panics");
            if url.contains("hang") {
                self.hanging.send(()).unwrap();
                // A closed semaphore lets every waiter through.
                let _ = self.release.acquire().await;
            }
            Outcome::Response {
                status: 200,
                retry_after: None,
            }
        })
    }
}

/// One process's dispatcher over a [`StuckTransport`], and the attempts it has left hanging.
struct Stuck {
    dispatcher: Dispatcher,
    hanging: mpsc::UnboundedReceiver<()>,
    attempts: JoinSet<()>,
}

impl Stuck {
    async fn new(world: &World) -> Self {
        let (sender, hanging) = mpsc::unbounded_channel();
        let mut dispatcher = world.dispatcher().await;
        dispatcher.transport = Arc::new(StuckTransport {
            hanging: sender,
            release: Arc::new(Semaphore::new(0)),
        });
        Self {
            dispatcher,
            hanging,
            attempts: JoinSet::new(),
        }
    }

    /// Starts `count` attempts to a new endpoint at `url` and waits until each one hangs.
    async fn hang(&mut self, world: &World, url: &str, count: usize) -> Value {
        let endpoint = world.endpoint(url).await;
        for _ in 0..count {
            let delivery = world.another_test(&endpoint).await;
            let (dispatcher, input) = (self.dispatcher.clone(), world.input(&delivery));
            self.attempts
                .spawn(async move { dispatcher.attempt(input).await.unwrap() });
            tokio::select! {
                Some(()) = self.hanging.recv() => {}
                ended = self.attempts.join_next() => panic!("an attempt ended: {ended:?}"),
            }
        }
        endpoint
    }

    /// Makes one attempt that must end without a hanging endpoint.
    async fn attempt(&mut self, world: &World, delivery: &str) {
        let attempt = self.dispatcher.attempt(world.input(delivery));
        tokio::select! {
            result = attempt => result.unwrap(),
            Some(()) = self.hanging.recv() => panic!("the delivery was sent to a hanging endpoint"),
        }
    }
}

impl World {
    async fn another_test(&self, endpoint: &Value) -> String {
        let sent = self
            .ok("POST", &format!("{}/test", path(endpoint)), None)
            .await;
        sent["delivery_id"].as_str().unwrap().to_owned()
    }

    async fn delivery(&self, endpoint: &Value, id: &str) -> Value {
        let deliveries = self.deliveries(endpoint).await;
        deliveries
            .into_iter()
            .find(|delivery| delivery["id"] == id)
            .expect("the delivery")
    }

    /// The delivery was put back: it is as it was, and a task for it waits five seconds.
    async fn assert_put_back(&self, endpoint: &Value, id: &str, queued_before: i64) {
        let delivery = self.delivery(endpoint, id).await;
        assert_eq!(delivery["status"], "pending", "{delivery}");
        assert_eq!(delivery["attempts"], 0, "{delivery}");
        let due: jiff::Timestamp = delivery["next_attempt_at"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        let now = Clock::now(self.app.clock.as_ref());
        assert!(due > now && due <= now + dispatch::PUT_BACK, "{delivery}");
        assert_eq!(self.queued().await, queued_before + 1);
        let delayed: bool = sqlx::query_scalar(
            "SELECT delay = interval '5 seconds' FROM underway.task
             WHERE task_queue_name = 'webhooks.dispatch' ORDER BY created_at DESC LIMIT 1",
        )
        .fetch_one(&self.app.pool)
        .await
        .unwrap();
        assert!(delayed);
    }
}

#[tokio::test]
async fn a_hanging_endpoint_holds_a_bounded_number_of_places() {
    let world = World::new().await;
    let mut stuck = Stuck::new(&world).await;
    let endpoint = stuck
        .hang(&world, "https://hang.example.com/a", PER_ENDPOINT)
        .await;

    let waiting = world.another_test(&endpoint).await;
    let queued = world.queued().await;
    stuck.attempt(&world, &waiting).await;
    world.assert_put_back(&endpoint, &waiting, queued).await;

    let (healthy, sent) = world.test_delivery().await;
    stuck.attempt(&world, &sent).await;
    assert_eq!(world.delivery(&healthy, &sent).await["status"], "succeeded");

    // The places come back when the attempts are cancelled, and the delivery is then sent.
    stuck.attempts.shutdown().await;
    world.app.clock.advance(dispatch::PUT_BACK);
    let attempt = stuck.dispatcher.attempt(world.input(&waiting));
    tokio::select! {
        result = attempt => panic!("the attempt ended: {result:?}"),
        Some(()) = stuck.hanging.recv() => {}
    }
}

#[tokio::test]
async fn one_organizations_hanging_endpoints_do_not_delay_another_organization() {
    let world = World::new().await;
    let mut stuck = Stuck::new(&world).await;
    for name in ["a", "b"] {
        let url = format!("https://hang.example.com/{name}");
        stuck.hang(&world, &url, PER_ORGANIZATION / 2).await;
    }
    let third = world.endpoint(URL).await;
    let waiting = world.another_test(&third).await;
    let queued = world.queued().await;
    stuck.attempt(&world, &waiting).await;
    world.assert_put_back(&third, &waiting, queued).await;

    let other = world.other_organization().await;
    let (endpoint, sent) = other.test_delivery().await;
    stuck.attempt(&other, &sent).await;
    assert_eq!(
        other.delivery(&endpoint, &sent).await["status"],
        "succeeded"
    );
}

#[tokio::test]
async fn a_place_comes_back_after_an_error_and_after_a_panic() {
    let world = World::new().await;
    let mut stuck = Stuck::new(&world).await;
    let endpoint = world.endpoint("https://panic.example.com/").await;
    let uri = path(&endpoint);
    for _ in 0..=PER_ENDPOINT {
        // Without the keys the attempt fails after its claim.
        let delivery = world.another_test(&endpoint).await;
        let mut keyless = stuck.dispatcher.clone();
        keyless.keys = None;
        assert!(keyless.attempt(world.input(&delivery)).await.is_err());
    }
    for _ in 0..=PER_ENDPOINT {
        let delivery = world.another_test(&endpoint).await;
        let (dispatcher, input) = (stuck.dispatcher.clone(), world.input(&delivery));
        let ended = tokio::spawn(async move { dispatcher.attempt(input).await }).await;
        assert!(ended.is_err_and(|err| err.is_panic()));
    }
    let change = json!({ "url": "https://hang.example.com/" });
    world.ok("PATCH", &uri, Some(change)).await;
    let delivery = world.another_test(&endpoint).await;
    let attempt = stuck.dispatcher.attempt(world.input(&delivery));
    tokio::select! {
        result = attempt => panic!("the attempt ended: {result:?}"),
        Some(()) = stuck.hanging.recv() => {}
    }
}

impl World {
    /// The queued dispatch tasks of one delivery.
    async fn tasks_of(&self, delivery: &str) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM underway.task
             WHERE task_queue_name = 'webhooks.dispatch' AND strpos(input::text, $1) > 0",
        )
        .bind(delivery)
        .fetch_one(&self.app.pool)
        .await
        .unwrap()
    }
}

#[tokio::test]
async fn a_worker_takes_a_new_delivery_before_an_older_put_back_one() {
    let world = World::new().await;
    let mut stuck = Stuck::new(&world).await;
    let endpoint = stuck
        .hang(&world, "https://hang.example.com/a", PER_ENDPOINT)
        .await;
    let waiting = world.another_test(&endpoint).await;
    stuck.attempt(&world, &waiting).await;
    // Only the put-back task stays. It is made due, and stays the oldest.
    for sql in [
        "DELETE FROM underway.task WHERE delay = interval '0'",
        "UPDATE underway.task SET created_at = created_at - interval '1 minute'",
    ] {
        sqlx::query(sql).execute(&world.app.pool).await.unwrap();
    }
    let other = world.other_organization().await;
    let (_, sent) = other.test_delivery().await;

    let (taken, mut inputs) = mpsc::unbounded_channel();
    let job = Job::builder()
        .step(move |_, input: DispatchInput| {
            let taken = taken.clone();
            async move {
                taken.send(input.delivery_id).unwrap();
                To::done()
            }
        })
        .name(DISPATCH_QUEUE)
        .pool(world.app.pool.clone())
        .build()
        .await
        .unwrap();
    let worker = job.worker();
    for expected in [&sent, &waiting] {
        worker.process_next_task().await.unwrap().expect("a task");
        assert_eq!(inputs.recv().await.unwrap().to_string(), *expected);
    }
}

#[tokio::test]
async fn the_running_worker_sends_a_put_back_delivery_once_it_is_due() {
    let world = World::new().await;
    let (hanging, mut hung) = mpsc::unbounded_channel();
    let release = Arc::new(Semaphore::new(0));
    let workers = Workers::start_with(
        world.app.pool.clone(),
        WorkerSettings {
            clock: world.app.clock.clone(),
            webhooks: Some(WebhookWorkerSettings {
                keys: Some(common::test_secret_keys()),
                settings: Arc::new(WebhookSettings::default()),
                lock_timeout: LOCK,
                transport: Arc::new(StuckTransport {
                    hanging,
                    release: release.clone(),
                }),
            }),
            ..WorkerSettings::new(testing::digest_keys())
        },
    )
    .await
    .unwrap();
    let endpoint = world.endpoint("https://hang.example.com/a").await;
    for _ in 0..PER_ENDPOINT {
        world.another_test(&endpoint).await;
        hung.recv().await.unwrap();
    }
    let waiting = world.another_test(&endpoint).await;
    tokio::time::timeout(Duration::from_secs(30), async {
        // Its second task is the put-back one.
        while world.tasks_of(&waiting).await < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the delivery is put back");
    world.app.clock.advance(dispatch::PUT_BACK * 2);
    release.close();

    // The task is due after 5 seconds. A worker that looks only every minute is too late.
    tokio::time::timeout(Duration::from_secs(30), hung.recv())
        .await
        .expect("the put-back delivery is sent");
    workers.shutdown().await.unwrap();
}

#[tokio::test]
async fn recovery_leaves_a_put_back_delivery_until_its_task_is_lost() {
    let world = World::new().await;
    let mut stuck = Stuck::new(&world).await;
    let endpoint = world.endpoint("https://hang.example.com/a").await;
    let waiting = world.another_test(&endpoint).await;
    // Overdue by more than 15 minutes, and then put back.
    world.app.clock.advance(Duration::from_secs(16 * 60));
    for _ in 0..PER_ENDPOINT {
        let delivery = world.another_test(&endpoint).await;
        let (dispatcher, input) = (stuck.dispatcher.clone(), world.input(&delivery));
        stuck
            .attempts
            .spawn(async move { dispatcher.attempt(input).await.unwrap() });
        stuck.hanging.recv().await.unwrap();
    }
    stuck.attempt(&world, &waiting).await;
    let queued = world.tasks_of(&waiting).await;

    let recover = || {
        dispatch::recover(
            &world.app.pool,
            world.app.clock.as_ref(),
            stuck.dispatcher.queue.as_ref(),
            LOCK,
        )
    };
    recover().await.unwrap();
    assert_eq!(world.tasks_of(&waiting).await, queued);

    // Nothing ran its task for 15 minutes after its new time: it is lost.
    world
        .app
        .clock
        .advance(dispatch::PUT_BACK + Duration::from_secs(15 * 60 + 1));
    recover().await.unwrap();
    assert_eq!(world.tasks_of(&waiting).await, queued + 1);
}
