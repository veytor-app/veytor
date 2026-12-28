//! Career Builder v2 S8 (spec §8.3, AC 4): the Google Indexing notifications commit and roll
//! back with the state change of a job, and the worker tells Google only what is still true.

mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use ats_api::app::{AppState, AuthConfig, LayerConfig};

use ats_core::auth::{OrgRole, SessionSettings};
use ats_core::db::DbError;
use ats_core::ids::{BusinessUnitId, JobId, JobOpeningId, OrganizationId};
use ats_core::jobs::indexing::google::{IndexingClient, IndexingError, Published};
use ats_core::jobs::indexing::{
    GOOGLE_INDEXING_QUEUE, GoogleIndexingNotify, Indexing, IndexingAction, IndexingProducer,
    IndexingQueue,
};
use ats_core::jobs::{openings, workflow};
use ats_core::repo::candidates::CreatedBy;
use ats_core::testing;
use ats_workers::jobs::google_indexing::google_indexing_job;
use axum::Router;
use serde_json::{Value, json};
use sqlx::postgres::PgPoolOptions;
use uuid::Uuid;

use common::{AuthApp, ORIGIN, TestResponse, call};

const UPDATED: &str = "URL_UPDATED";
const DELETED: &str = "URL_DELETED";

struct Org {
    app: AuthApp,
    id: OrganizationId,
    unit: BusinessUnitId,
    owner: String,
    owner_id: ats_core::ids::UserId,
}

impl Org {
    async fn new() -> Self {
        let app = AuthApp::new().await;
        let (id, unit) = testing::create_organization(&app.pool, "acme").await;
        let owner_id =
            testing::insert_user(&app.pool, id, "owner@example.com", OrgRole::Owner, None).await;
        let owner = common::session_for(&app.pool, id, owner_id).await;
        Self {
            app,
            id,
            unit,
            owner,
            owner_id,
        }
    }

    async fn call(&self, method: &str, uri: &str, body: Option<Value>) -> TestResponse {
        call(&self.app.router, method, uri, &self.owner, body).await
    }

    async fn ok(&self, method: &str, uri: &str, body: Option<Value>) -> Value {
        let response = self.call(method, uri, body).await;
        assert!(response.status.is_success(), "{uri}: {}", response.text);
        response.json()
    }

    /// A router on a state that has served nothing yet, whose pool has one connection.
    async fn on_one_connection(&self) -> Router {
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .acquire_timeout(Duration::from_secs(5))
            .connect_with(self.app.test_db.connect_options())
            .await
            .expect("connect on one connection");
        let state = AppState::new(pool, testing::digest_keys())
            .with_clock(self.app.clock.clone())
            .with_auth(AuthConfig {
                public_origin: Some(ORIGIN.to_owned()),
                sessions: SessionSettings::default(),
                trusted_proxies: Vec::new(),
            });
        ats_api::app::router(state, LayerConfig::default())
    }

    async fn ok_on_one_connection(&self, method: &str, uri: &str, body: Option<Value>) {
        let router = self.on_one_connection().await;
        let response = call(&router, method, uri, &self.owner, body).await;
        assert!(response.status.is_success(), "{uri}: {}", response.text);
    }

    fn jobs(&self) -> String {
        format!("/v1/business-units/{}/jobs", self.unit)
    }

    async fn op(&self, job: &Value, operation: &str, body: Option<Value>) -> Value {
        let uri = format!("{}/{}/{operation}", self.jobs(), id(job));
        self.ok("POST", &uri, body).await
    }

    async fn pending_job(&self, openings: usize) -> Value {
        let body = json!({
            "title": "Platform Engineer",
            "description": "Build and run the services.",
            "contract_type": "full_time",
            "location_subdivision_code": "US-TX",
            "requirements_json": { "criteria": [
                { "name": "Rust", "description": "Services.", "weight": 100, "must_have": true },
            ] },
            "openings": vec![json!({}); openings],
        });
        let job = self.ok("POST", &self.jobs(), Some(body)).await;
        self.op(&job, "submit", None).await
    }

    async fn approve(&self, job: &Value) -> Value {
        let approval = json!({ "approval_id": job["pending_approval"]["id"] });
        self.op(job, "approve", Some(approval)).await
    }

    async fn open_job(&self, openings: usize) -> Value {
        let job = self.pending_job(openings).await;
        self.approve(&job).await
    }

    async fn opening(&self, job: &Value, index: usize, operation: &str) -> Value {
        let opening = job["openings"][index]["id"].as_str().unwrap();
        self.op(job, &format!("openings/{opening}/{operation}"), None)
            .await
    }

    /// The queued notifications, taken off the queue: `(job, action)`, sorted.
    async fn take_queued(&self) -> Vec<(String, String)> {
        let rows: Vec<Value> = sqlx::query_scalar(
            "DELETE FROM underway.task WHERE task_queue_name = $1
             RETURNING input -> 'step_input'",
        )
        .bind(GOOGLE_INDEXING_QUEUE)
        .fetch_all(&self.app.pool)
        .await
        .unwrap();
        let mut queued: Vec<_> = rows
            .iter()
            .map(|input| {
                let job = input["job_id"].as_str().unwrap().to_owned();
                assert_eq!(input["organization_id"], self.id.as_uuid().to_string());
                assert_eq!(input["url"], format!("{ORIGIN}/careers/acme/jobs/{job}"));
                (job, input["action"].as_str().unwrap().to_owned())
            })
            .collect();
        queued.sort();
        queued
    }

    async fn assert_queued(&self, job: &Value, action: &str) {
        assert_eq!(
            self.take_queued().await,
            [(id(job).to_owned(), action.to_owned())]
        );
    }

    /// Runs every queued notification through the worker's job.
    async fn work(&self, client: Option<Arc<Fake>>) {
        let client = client.map(|fake| fake as Arc<dyn IndexingClient>);
        let job = google_indexing_job(self.app.pool.clone(), client)
            .await
            .unwrap();
        let worker = job.worker();
        while worker.process_next_task().await.unwrap().is_some() {}
    }

    /// The state and attempt count of every notification still in the table.
    async fn task_states(&self) -> Vec<(String, i64)> {
        sqlx::query_as(
            "SELECT t.state::text,
                    (SELECT count(*) FROM underway.task_attempt a WHERE a.task_id = t.id)
             FROM underway.task t WHERE t.task_queue_name = $1 ORDER BY t.state::text",
        )
        .bind(GOOGLE_INDEXING_QUEUE)
        .fetch_all(&self.app.pool)
        .await
        .unwrap()
    }

    fn context(&self, indexing: Indexing) -> workflow::Context {
        workflow::Context {
            unit: self.unit,
            by: CreatedBy::User(self.owner_id),
            trace_id: None,
            now: common::start_time(),
            confirmed: None,
            indexing,
        }
    }
}

/// The real producer, counting what it is handed.
struct Spy {
    producer: IndexingProducer,
    enqueued: Mutex<usize>,
}

impl IndexingQueue for Spy {
    fn enqueue_all<'a>(
        &'a self,
        connection: &'a mut sqlx::PgConnection,
        inputs: &'a [GoogleIndexingNotify],
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), DbError>> + Send + 'a>> {
        *self.enqueued.lock().unwrap() += inputs.len();
        self.producer.enqueue_all(connection, inputs)
    }
}

fn id(job: &Value) -> &str {
    job["id"].as_str().unwrap()
}

#[derive(Default)]
struct Fake {
    sent: Mutex<Vec<(String, IndexingAction)>>,
    failure: Option<IndexingError>,
}

impl IndexingClient for Fake {
    fn publish<'a>(&'a self, url: &'a str, action: IndexingAction) -> Published<'a> {
        Box::pin(async move {
            self.sent.lock().unwrap().push((url.to_owned(), action));
            self.failure.map_or(Ok(()), Err)
        })
    }
}

fn failing(failure: IndexingError) -> Arc<Fake> {
    Arc::new(Fake {
        failure: Some(failure),
        ..Fake::default()
    })
}

#[tokio::test]
async fn each_change_of_the_public_state_enqueues_one_notification() {
    let org = Org::new().await;
    let pending = org.pending_job(1).await;
    assert_eq!(org.take_queued().await, []);
    let job = org.approve(&pending).await;
    org.assert_queued(&job, UPDATED).await;

    org.op(&job, "unpublish", None).await;
    org.assert_queued(&job, DELETED).await;
    // The draft has no page to remove.
    org.op(&job, "close", None).await;
    assert_eq!(org.take_queued().await, []);

    let job = org.open_job(1).await;
    org.take_queued().await;
    org.op(&job, "close", None).await;
    org.assert_queued(&job, DELETED).await;

    let job = org.open_job(2).await;
    org.take_queued().await;
    org.opening(&job, 0, "fill").await;
    assert_eq!(org.take_queued().await, [], "one opening is still open");
    org.opening(&job, 1, "fill").await;
    org.assert_queued(&job, DELETED).await;
    org.opening(&job, 0, "reopen").await;
    org.assert_queued(&job, UPDATED).await;
    org.opening(&job, 0, "cancel").await;
    org.assert_queued(&job, DELETED).await;
}

#[tokio::test]
async fn valid_through_enqueues_only_when_the_date_changes() {
    let org = Org::new().await;
    let job = org.open_job(1).await;
    org.take_queued().await;
    let uri = format!("{}/{}/valid-through", org.jobs(), id(&job));
    let date = json!({ "valid_through": "2030-01-01T00:00:00Z" });

    org.ok("PUT", &uri, Some(date.clone())).await;
    org.assert_queued(&job, UPDATED).await;
    org.ok("PUT", &uri, Some(date)).await;
    assert_eq!(org.take_queued().await, []);
    org.ok("PUT", &uri, Some(json!({ "valid_through": null })))
        .await;
    org.assert_queued(&job, UPDATED).await;
}

#[tokio::test]
async fn archiving_a_unit_and_bringing_it_back_notify_each_open_job() {
    let org = Org::new().await;
    testing::create_business_unit(&org.app.pool, org.id, "Second").await;
    let first = org.open_job(1).await;
    let second = org.open_job(1).await;
    org.pending_job(1).await;
    org.take_queued().await;
    let both = |action: &str| {
        let mut jobs = [&first, &second].map(|job| (id(job).to_owned(), action.to_owned()));
        jobs.sort();
        jobs
    };
    let unit = format!("/v1/business-units/{}", org.unit);

    org.ok("POST", &format!("{unit}/archive"), None).await;
    assert_eq!(org.take_queued().await, both(DELETED));
    org.ok("POST", &format!("{unit}/archive"), None).await;
    assert_eq!(org.take_queued().await, []);
    org.ok("POST", &format!("{unit}/unarchive"), None).await;
    assert_eq!(org.take_queued().await, both(UPDATED));
    org.ok("POST", &format!("{unit}/unarchive"), None).await;
    assert_eq!(org.take_queued().await, []);
}

/// The producer's first use takes a connection from the pool, so a route must not reach it while
/// its transaction holds the only one.
#[tokio::test]
async fn the_first_notification_of_a_process_needs_no_second_connection() {
    let org = Org::new().await;
    testing::create_business_unit(&org.app.pool, org.id, "Second").await;
    let job = org.pending_job(1).await;
    let unit = format!("/v1/business-units/{}", org.unit);
    let approval = json!({ "approval_id": job["pending_approval"]["id"] });

    let approve = format!("{}/{}/approve", org.jobs(), id(&job));
    org.ok_on_one_connection("POST", &approve, Some(approval))
        .await;
    org.assert_queued(&job, UPDATED).await;

    let valid_through = format!("{}/{}/valid-through", org.jobs(), id(&job));
    let date = json!({ "valid_through": "2030-01-01T00:00:00Z" });
    org.ok_on_one_connection("PUT", &valid_through, Some(date))
        .await;
    org.assert_queued(&job, UPDATED).await;

    org.ok_on_one_connection("POST", &format!("{unit}/archive"), None)
        .await;
    org.assert_queued(&job, DELETED).await;
    org.ok_on_one_connection("POST", &format!("{unit}/unarchive"), None)
        .await;
    org.assert_queued(&job, UPDATED).await;
}

#[tokio::test]
async fn a_notification_rolls_back_with_its_state_change() {
    let org = Org::new().await;
    let producer = IndexingProducer::build(org.app.pool.clone()).await.unwrap();
    let spy = Arc::new(Spy {
        producer,
        enqueued: Mutex::new(0),
    });
    let indexing = Indexing::new(ORIGIN.to_owned(), spy.clone());
    let ctx = org.context(indexing);
    let job = org.open_job(1).await;
    let job_id = JobId::from_uuid(Uuid::parse_str(id(&job)).unwrap());
    let opening = job["openings"][0]["id"].as_str().unwrap();
    let opening = JobOpeningId::from_uuid(Uuid::parse_str(opening).unwrap());
    org.take_queued().await;

    for operation in ["unpublish", "close", "fill"] {
        let mut tx = testing::tenant_tx(&org.app.pool, org.id).await;
        let done = match operation {
            "unpublish" => workflow::unpublish(&mut tx, &ctx, job_id).await,
            "close" => workflow::close(&mut tx, &ctx, job_id).await,
            _ => openings::fill(&mut tx, &ctx, job_id, opening).await,
        };
        done.unwrap();
        assert_eq!(*spy.enqueued.lock().unwrap(), 1, "{operation}");
        *spy.enqueued.lock().unwrap() = 0;
        tx.rollback().await.unwrap();
        assert_eq!(org.take_queued().await, [], "{operation}");
    }

    // Without a public origin there is no address to give, so nothing is enqueued.
    let ctx = org.context(Indexing::default());
    let mut tx = testing::tenant_tx(&org.app.pool, org.id).await;
    workflow::close(&mut tx, &ctx, job_id).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(org.take_queued().await, []);
}

#[tokio::test]
async fn a_late_notification_never_publishes_a_closed_job_or_removes_an_open_one() {
    let org = Org::new().await;
    let closed = org.open_job(1).await;
    org.op(&closed, "close", None).await;
    let reopened = org.open_job(1).await;
    org.opening(&reopened, 0, "fill").await;
    org.opening(&reopened, 0, "reopen").await;

    let fake = Arc::new(Fake::default());
    org.work(Some(fake.clone())).await;

    let mut sent = fake.sent.lock().unwrap().clone();
    sent.sort_by(|a, b| a.0.cmp(&b.0));
    let url = |job: &Value| format!("{ORIGIN}/careers/acme/jobs/{}", id(job));
    let mut expected = vec![
        (url(&closed), IndexingAction::Deleted),
        (url(&reopened), IndexingAction::Updated),
        (url(&reopened), IndexingAction::Updated),
    ];
    expected.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(sent, expected);
}

#[tokio::test]
async fn with_the_setting_off_the_worker_consumes_and_calls_nothing() {
    let org = Org::new().await;
    org.open_job(1).await;
    org.work(None).await;
    assert_eq!(org.task_states().await, [("succeeded".to_owned(), 1)]);
}

#[tokio::test]
async fn a_quota_error_waits_for_a_retry_and_a_refusal_ends_the_message() {
    let org = Org::new().await;
    org.open_job(1).await;
    let quota = failing(IndexingError::Retry);
    org.work(Some(quota.clone())).await;
    // Back in the queue, but not due: the worker did not spin on it.
    assert_eq!(quota.sent.lock().unwrap().len(), 1);
    assert_eq!(org.task_states().await, [("pending".to_owned(), 1)]);

    org.take_queued().await;
    org.open_job(1).await;
    let refused = failing(IndexingError::Refused);
    org.work(Some(refused.clone())).await;
    assert_eq!(refused.sent.lock().unwrap().len(), 1);
    assert_eq!(org.task_states().await, [("succeeded".to_owned(), 1)]);
}
