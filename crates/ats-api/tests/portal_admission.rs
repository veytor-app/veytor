//! The public portal gate under load: a request with no free permit waits a short, bounded time
//! for one, before it takes a pool connection, and only a bounded number of requests wait.

mod common;

use std::sync::Arc;
use std::time::Duration;

use ats_api::app::{AppState, AuthConfig, LayerConfig, router};
use ats_core::ai::Clock;
use ats_core::email::RecordingEmailSender;
use ats_core::identity::{CodeMessage, RecordingCodeChannel};
use ats_core::testing;
use axum::Router;
use common::portal::{create_candidate, open_path, portal_call, portal_request, redeem};
use common::team::{Org, org};
use common::{AuthApp, TestResponse};
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinHandle;

/// The requests that wait at once, at most.
const PLACES: usize = 64;

/// A wait that no test reaches.
const LONG_WAIT: Duration = Duration::from_secs(60);

struct Gate {
    router: Router,
    admission: Arc<Semaphore>,
    places: Arc<Semaphore>,
}

impl Gate {
    fn on(
        app: &AuthApp,
        pool: &PgPool,
        wait: Duration,
        channel: Option<Arc<RecordingCodeChannel>>,
    ) -> Self {
        let mut extensions = ats_core::extensions::Extensions::community();
        if let Some(channel) = channel {
            extensions.code_channel = channel;
        }
        let mut state = AppState::new(pool.clone(), testing::digest_keys())
            .with_clock(app.clock.clone())
            .with_auth(AuthConfig {
                public_origin: Some(common::ORIGIN.to_owned()),
                ..AuthConfig::default()
            })
            .with_extensions(extensions)
            .with_portal_wait(wait);
        state.email = app.email.clone();
        state.background = app.background.clone();
        let admission = state.portal_admission();
        let places = state.portal_waiting_places();
        Self {
            router: router(state, LayerConfig::default()),
            admission,
            places,
        }
    }

    /// Takes every permit of the gate.
    fn hold_all(&self) -> OwnedSemaphorePermit {
        let all = u32::try_from(self.admission.available_permits()).unwrap();
        self.admission
            .clone()
            .try_acquire_many_owned(all)
            .expect("an idle gate")
    }

    /// Returns when `count` requests wait.
    async fn until_waiting(&self, count: usize) {
        tokio::time::timeout(Duration::from_secs(30), async {
            while self.places.available_permits() != PLACES - count {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{count} requests never waited together"));
    }

    fn me(&self, cookie: &str) -> JoinHandle<TestResponse> {
        let router = self.router.clone();
        let cookie = cookie.to_owned();
        tokio::spawn(
            async move { portal_call(&router, "GET", "/v1/portal/me", &cookie, None).await },
        )
    }

    fn post(&self, uri: &'static str, body: Value) -> JoinHandle<TestResponse> {
        let router = self.router.clone();
        tokio::spawn(async move {
            common::send(
                &router,
                portal_request("POST", uri, None, Some(&body), common::PEER),
            )
            .await
        })
    }
}

/// A signed-in candidate's portal cookie.
async fn session(app: &AuthApp, org: &Org) -> String {
    let response = create_candidate(
        app,
        &org.owner_token,
        org.unit,
        json!({ "full_name": "Ana Souza", "email": "ana@example.com" }),
    )
    .await;
    assert_eq!(response.status, 201, "{}", response.text);
    let id = response.json()["id"].as_str().unwrap().parse().unwrap();
    let (_, token) = common::portal::insert_portal_session(
        &app.pool,
        org.id,
        org.unit,
        ats_core::ids::CandidateId::from_uuid(id),
        "ana@example.com",
        app.clock.now(),
    )
    .await;
    token.cookie_value().to_owned()
}

#[tokio::test]
async fn more_requests_than_permits_all_answer_when_the_permits_come_back() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let cookie = session(&app, &acme).await;
    let gate = Gate::on(&app, &app.pool, LONG_WAIT, None);
    let permits = gate.admission.available_permits();

    let held = gate.hold_all();
    let requests: Vec<_> = (0..permits + 3).map(|_| gate.me(&cookie)).collect();
    gate.until_waiting(permits + 3).await;
    drop(held);

    for request in requests {
        let response = request.await.unwrap();
        assert_eq!(response.status, 200, "{}", response.text);
    }
    assert_eq!(gate.places.available_permits(), PLACES);
}

#[tokio::test]
async fn a_request_whose_wait_ends_is_refused_without_a_pool_connection() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let cookie = session(&app, &acme).await;
    let mut settings = app.test_db.settings();
    settings.max_connections = 2;
    let pool = ats_core::db::connect(&settings).await.unwrap();
    let gate = Gate::on(&app, &pool, Duration::from_millis(50), None);

    let _permits = gate.hold_all();
    let _first = pool.acquire().await.unwrap();
    let _second = pool.acquire().await.unwrap();
    // A request that asked for a connection would now wait for one of these two.
    let response = tokio::time::timeout(Duration::from_secs(2), gate.me(&cookie))
        .await
        .expect("the refusal waits for no pool connection")
        .unwrap();
    common::team::assert_problem(&response, 503, "service-unavailable");
    assert_eq!(gate.places.available_permits(), PLACES);
}

#[tokio::test]
async fn one_request_above_the_waiting_limit_is_refused_at_once() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let cookie = session(&app, &acme).await;
    let gate = Gate::on(&app, &app.pool, LONG_WAIT, None);

    let held = gate.hold_all();
    let waiting: Vec<_> = (0..PLACES).map(|_| gate.me(&cookie)).collect();
    gate.until_waiting(PLACES).await;
    let above = tokio::time::timeout(Duration::from_secs(5), gate.me(&cookie))
        .await
        .expect("the refusal does not wait")
        .unwrap();
    common::team::assert_problem(&above, 503, "service-unavailable");
    assert!(waiting.iter().all(|request| !request.is_finished()));
    drop(held);
    for request in waiting {
        let response = request.await.unwrap();
        assert_eq!(response.status, 200, "{}", response.text);
    }
}

#[tokio::test]
async fn an_aborted_waiting_request_gives_its_place_back() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let cookie = session(&app, &acme).await;
    let gate = Gate::on(&app, &app.pool, LONG_WAIT, None);

    let _held = gate.hold_all();
    let request = gate.me(&cookie);
    gate.until_waiting(1).await;
    request.abort();
    assert!(
        request
            .await
            .err()
            .is_some_and(|error| error.is_cancelled())
    );
    assert_eq!(gate.places.available_permits(), PLACES);
}

/// The link's lifetime starts when the request is admitted, not when it arrived.
#[tokio::test]
async fn a_link_request_reads_the_clock_after_its_wait() {
    let sender = Arc::new(RecordingEmailSender::new());
    let app = AuthApp::with_email(sender.clone()).await;
    let acme = org(&app, "acme").await;
    session(&app, &acme).await;
    let gate = Gate::on(&app, &app.pool, LONG_WAIT, None);

    let held = gate.hold_all();
    let request = gate.post(
        "/v1/portal/links",
        json!({ "organization_slug": "acme", "email": "ana@example.com" }),
    );
    gate.until_waiting(1).await;
    app.clock.advance(Duration::from_secs(25 * 60 * 60));
    drop(held);
    let accepted = request.await.unwrap();
    assert_eq!(accepted.status, 202, "{}", accepted.text);
    app.background.idle().await;

    let token = common::team::recorded_token(&sender, &open_path("acme"));
    let opened = redeem(&gate.router, &token).await;
    assert_eq!(opened.status, 200, "{}", opened.text);
}

/// The code's lifetime starts when the request is admitted, not when it arrived.
#[tokio::test]
async fn a_code_request_reads_the_clock_after_its_wait() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let created = create_candidate(
        &app,
        &acme.owner_token,
        acme.unit,
        json!({ "full_name": "Ana", "phone": "+14155550100" }),
    )
    .await;
    assert_eq!(created.status, 201, "{}", created.text);
    let channel = Arc::new(RecordingCodeChannel::new());
    let gate = Gate::on(&app, &app.pool, LONG_WAIT, Some(channel.clone()));

    let held = gate.hold_all();
    let request = gate.post(
        "/v1/portal/codes",
        json!({ "organization_slug": "acme", "phone": "+14155550100" }),
    );
    gate.until_waiting(1).await;
    app.clock.advance(Duration::from_secs(60 * 60));
    drop(held);
    let accepted = request.await.unwrap();
    assert_eq!(accepted.status, 202, "{}", accepted.text);
    app.background.idle().await;

    let code = match &channel.sent().last().expect("a code was sent").message {
        CodeMessage::Code { code, .. } => code.clone(),
        other => panic!("unexpected message {other:?}"),
    };
    let token = accepted.json()["challenge_token"].clone();
    let verified = gate
        .post(
            "/v1/portal/codes/verify",
            json!({ "challenge_token": token, "code": code }),
        )
        .await
        .unwrap();
    assert_eq!(verified.status, 200, "{}", verified.text);
}
