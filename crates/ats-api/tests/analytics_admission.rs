//! The analytics gate (ADR 0021 A1): an API process runs at most two dashboards and drill-downs
//! at once. A further request waits before it takes a pool connection, and organizations share the
//! waiting places. A statement above its time limit ends with the same retryable `503`.

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use ats_api::app::{AppState, AuthConfig, LayerConfig, router};
use ats_core::auth::OrgRole;
use ats_core::auth::permissions::BusinessUnitRole;
use ats_core::testing;
use axum::Router;
use common::{AuthApp, CapturedLogs, TestResponse, call};
use sqlx::PgPool;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinHandle;

/// The requests that run at once, and those that wait, at most.
const PERMITS: usize = 2;
const PLACES: usize = 64;
/// The places the requests of one organization take, at most.
const PLACES_PER_ORGANIZATION: usize = 32;

const REFUSED: &str = "an analytics request was refused at the gate";

const DASHBOARD: &str = "/v1/analytics/dashboards/executive";
const DRILLDOWN: &str = "/v1/analytics/drilldown?dashboard=executive&widget=funnel&bar=applied";

struct Gate {
    router: Router,
    admission: Arc<Semaphore>,
    places: Arc<Semaphore>,
}

impl Gate {
    fn on(app: &AuthApp, pool: &PgPool) -> Self {
        Self::configured(app, pool, |_| {})
    }

    fn configured(app: &AuthApp, pool: &PgPool, configure: impl FnOnce(&mut AppState)) -> Self {
        let mut state = AppState::new(pool.clone(), testing::digest_keys())
            .with_clock(app.clock.clone())
            .with_auth(AuthConfig {
                public_origin: Some(common::ORIGIN.to_owned()),
                ..AuthConfig::default()
            });
        state.email = app.email.clone();
        state.background = app.background.clone();
        configure(&mut state);
        let admission = state.analytics_admission();
        let places = state.analytics_waiting_places();
        Self {
            router: router(state, LayerConfig::default()),
            admission,
            places,
        }
    }

    /// Takes every permit of the gate.
    fn hold_all(&self) -> OwnedSemaphorePermit {
        assert_eq!(self.admission.available_permits(), PERMITS);
        self.admission
            .clone()
            .try_acquire_many_owned(PERMITS as u32)
            .expect("an idle gate")
    }

    /// Returns when `count` requests wait.
    async fn until_waiting(&self, count: usize) {
        yield_until(&format!("{count} requests never waited together"), || {
            self.places.available_permits() == PLACES - count
        })
        .await;
    }

    fn get(&self, session: &str, path: &'static str) -> JoinHandle<TestResponse> {
        let router = self.router.clone();
        let session = session.to_owned();
        tokio::spawn(async move { call(&router, "GET", path, &session, None).await })
    }
}

/// Lets the other tasks run until `done`. It never goes idle and arms no timer, so a paused
/// clock stays where it is, and its limit is in real time.
async fn yield_until(failure: &str, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < Duration::from_secs(30), "{failure}");
        tokio::task::yield_now().await;
    }
}

/// The session of the owner of a new organization with one unit.
async fn owner(app: &AuthApp) -> String {
    owner_of(app, "analytics").await
}

async fn owner_of(app: &AuthApp, slug: &str) -> String {
    let (org, _) = testing::create_organization(&app.pool, slug).await;
    let user =
        testing::insert_user(&app.pool, org, "owner@example.com", OrgRole::Owner, None).await;
    common::session_for(&app.pool, org, user).await
}

fn assert_busy(response: &TestResponse) {
    common::team::assert_problem(response, 503, "service-unavailable");
    assert_eq!(response.headers["retry-after"], "5");
}

/// The log holds exactly these refusals, each with its reason and dashboard and nothing about
/// who asked.
fn assert_refusals(logs: &CapturedLogs, expected: &[(&str, &str)]) {
    let contents = logs.contents();
    let refusals: Vec<_> = contents
        .lines()
        .filter(|line| line.contains(REFUSED))
        .collect();
    assert_eq!(refusals.len(), expected.len(), "{contents}");
    for (line, (reason, dashboard)) in refusals.iter().zip(expected) {
        assert!(line.contains(" WARN "), "{line}");
        assert!(line.contains(&format!("reason=\"{reason}\"")), "{line}");
        assert!(
            line.contains(&format!("dashboard=\"{dashboard}\"")),
            "{line}"
        );
        assert!(!line.contains("owner@example.com"), "{line}");
    }
}

#[tokio::test]
async fn requests_above_the_permits_all_answer_when_the_permits_come_back() {
    let app = AuthApp::new().await;
    let owner = owner(&app).await;
    let gate = Gate::on(&app, &app.pool);

    let held = gate.hold_all();
    let requests: Vec<_> = [DASHBOARD, DRILLDOWN, DASHBOARD, DRILLDOWN, DASHBOARD]
        .into_iter()
        .map(|path| gate.get(&owner, path))
        .collect();
    gate.until_waiting(requests.len()).await;
    drop(held);

    for request in requests {
        let response = request.await.unwrap();
        assert_eq!(response.status, 200, "{}", response.text);
    }
    assert_eq!(gate.places.available_permits(), PLACES);
    assert_eq!(gate.admission.available_permits(), PERMITS);
}

#[tokio::test]
async fn a_waiting_request_holds_no_pool_connection_and_is_refused_after_five_seconds() {
    let logs = CapturedLogs::default();
    let _guard = logs.install();
    let app = AuthApp::new().await;
    let owner = owner(&app).await;
    let mut settings = app.test_db.settings();
    settings.max_connections = 1;
    let pool = ats_core::db::connect(&settings).await.unwrap();
    let gate = Gate::on(&app, &pool);
    let _held = gate.hold_all();

    // Paused before the request starts its wait, so no real time counts against it. An idle
    // paused clock jumps to the next timer: until the wait has ended, only `yield_until`.
    tokio::time::pause();
    let request = gate.get(&owner, DASHBOARD);
    gate.until_waiting(1).await;
    // A loop, because a dropped connection goes back to the pool in a task of its own.
    yield_until("the only connection is free", || {
        pool.try_acquire().is_some()
    })
    .await;
    tokio::time::advance(Duration::from_millis(4_999)).await;
    // A wait that ended by now woke the request: let it run, so that it shows.
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    assert_eq!(gate.places.available_permits(), PLACES - 1, "still waiting");
    assert!(!request.is_finished());
    tokio::time::advance(Duration::from_millis(2)).await;
    // Seen before the request is awaited, which would let the clock jump to a later end.
    yield_until("the wait never ended", || {
        gate.places.available_permits() == PLACES
    })
    .await;
    tokio::time::resume();
    let response = request.await.unwrap();

    assert_busy(&response);
    assert_eq!(gate.places.available_permits(), PLACES);
    assert_refusals(&logs, &[("wait_ended", "executive")]);
}

#[tokio::test]
async fn a_request_above_the_waiting_limit_is_refused_at_once() {
    let logs = CapturedLogs::default();
    let _guard = logs.install();
    let app = AuthApp::new().await;
    let owner = owner(&app).await;
    let gate = Gate::on(&app, &app.pool);
    let _held = gate.hold_all();
    let _places = gate
        .places
        .clone()
        .try_acquire_many_owned(PLACES as u32)
        .unwrap();

    for path in [DASHBOARD, DRILLDOWN] {
        assert_busy(&gate.get(&owner, path).await.unwrap());
    }
    assert_refusals(
        &logs,
        &[
            ("no_waiting_place", "executive"),
            ("no_waiting_place", "executive"),
        ],
    );
}

#[tokio::test]
async fn one_organization_cannot_take_every_waiting_place() {
    let app = AuthApp::new().await;
    let busy = owner_of(&app, "busy").await;
    let quiet = owner_of(&app, "quiet").await;
    let gate = Gate::on(&app, &app.pool);
    let held = gate.hold_all();

    let mut requests: Vec<_> = (0..PLACES_PER_ORGANIZATION)
        .map(|_| gate.get(&busy, DASHBOARD))
        .collect();
    gate.until_waiting(PLACES_PER_ORGANIZATION).await;
    assert_busy(&gate.get(&busy, DASHBOARD).await.unwrap());
    requests.push(gate.get(&quiet, DASHBOARD));
    gate.until_waiting(PLACES_PER_ORGANIZATION + 1).await;
    // Only the quiet request runs: thirty-two dashboards could outlast the wait each began.
    let quiet = requests.pop().unwrap();
    for request in requests {
        request.abort();
        assert!(request.await.unwrap_err().is_cancelled());
    }
    gate.until_waiting(1).await;
    drop(held);

    let response = quiet.await.unwrap();
    assert_eq!(response.status, 200, "{}", response.text);
    assert_eq!(gate.places.available_permits(), PLACES);
    assert_eq!(gate.admission.available_permits(), PERMITS);
}

/// A statement that passes `ANALYTICS_STATEMENT_TIMEOUT_MS` (ADR 0021 A1). A lock on a table the
/// dashboard reads holds its statement, and the lock timeout is far enough to end nothing.
#[tokio::test]
async fn a_statement_above_its_time_limit_answers_a_retryable_503() {
    let logs = CapturedLogs::default();
    let _guard = logs.install();
    let app = AuthApp::new().await;
    let owner = owner(&app).await;
    let gate = Gate::configured(&app, &app.pool, |state| {
        state.analytics_statement_timeout = Duration::from_secs(1);
        state.lock_timeout = Duration::from_secs(60);
    });
    let mut held = app.pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE stage_transitions IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *held)
        .await
        .unwrap();

    let response = gate.get(&owner, DASHBOARD).await.unwrap();
    held.rollback().await.unwrap();

    assert_busy(&response);
    assert!(
        logs.contents()
            .contains("an analytics statement passed its time limit"),
        "{}",
        logs.contents()
    );
}

#[tokio::test]
async fn an_aborted_waiting_request_gives_its_place_back() {
    let app = AuthApp::new().await;
    let owner = owner(&app).await;
    let gate = Gate::on(&app, &app.pool);
    let _held = gate.hold_all();

    let request = gate.get(&owner, DASHBOARD);
    gate.until_waiting(1).await;
    request.abort();
    assert!(request.await.unwrap_err().is_cancelled());
    assert_eq!(gate.places.available_permits(), PLACES);
}

#[tokio::test]
async fn a_refusal_that_needs_no_database_does_not_wait() {
    let app = AuthApp::new().await;
    let (org, unit) = testing::create_organization(&app.pool, "analytics").await;
    let user =
        testing::insert_user(&app.pool, org, "member@example.com", OrgRole::Member, None).await;
    testing::insert_membership(&app.pool, org, user, unit, BusinessUnitRole::Recruiter).await;
    let member = common::session_for(&app.pool, org, user).await;
    let gate = Gate::on(&app, &app.pool);
    let _held = gate.hold_all();
    let _places = gate
        .places
        .clone()
        .try_acquire_many_owned(PLACES as u32)
        .unwrap();

    for (session, path, status) in [
        ("unknown", DASHBOARD, 401),
        ("unknown", DRILLDOWN, 401),
        (
            member.as_str(),
            "/v1/analytics/dashboards/talent_privacy",
            403,
        ),
        (member.as_str(), "/v1/analytics/dashboards/nothing", 404),
        (
            member.as_str(),
            "/v1/analytics/dashboards/executive?from=yesterday",
            400,
        ),
        (
            member.as_str(),
            "/v1/analytics/drilldown?dashboard=executive",
            400,
        ),
        // An unknown widget, then a bar or a measure that does not fit its widget.
        (
            member.as_str(),
            "/v1/analytics/drilldown?dashboard=executive&widget=nothing&bar=applied",
            400,
        ),
        (
            member.as_str(),
            "/v1/analytics/drilldown?dashboard=executive&widget=funnel&bar=nothing",
            400,
        ),
        (
            member.as_str(),
            "/v1/analytics/drilldown?dashboard=executive&widget=funnel&bar=hired&measure=moved_on",
            400,
        ),
        (
            member.as_str(),
            "/v1/analytics/drilldown?dashboard=executive&widget=funnel&bar=applied&measure=hires",
            400,
        ),
        (
            member.as_str(),
            "/v1/analytics/drilldown?dashboard=sourcing&widget=sources&bar=nothing&measure=hires",
            400,
        ),
        (
            member.as_str(),
            "/v1/analytics/drilldown?dashboard=jobs_funnel&widget=jobs&bar=nothing&measure=hires",
            400,
        ),
    ] {
        let response = gate.get(session, path).await.unwrap();
        assert_eq!(response.status, status, "{path}: {}", response.text);
    }
}
