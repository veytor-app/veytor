//! The turn of a staff resume upload or an inbound email behind public applications
//! (career-site-and-fast-apply §5.11; ADR 0014 A5).

use std::sync::Arc;
use std::time::Duration;

use ats_core::fast_apply::upload::{
    Admission, STAFF_WAITING_PLACES_PER_ORGANIZATION, UPLOAD_WAIT, WAITING_PLACES_PER_ORGANIZATION,
};
use axum::body::Body;
use axum::http::Request;
use tokio::task::{JoinHandle, JoinSet};

use super::common::{TestResponse, send};
use super::support::Fixture;

/// Longer than the test: these waiters leave their places only with a permit or when dropped.
const HELD_PLACE: Duration = Duration::from_secs(3600);

fn posted(f: &Fixture, request: Request<Body>) -> JoinHandle<TestResponse> {
    let router = f.router.clone();
    tokio::spawn(async move { send(&router, request).await })
}

/// Posts `request` and returns once it waits for its permit.
async fn waiting(
    f: &Fixture,
    admission: &Admission,
    request: Request<Body>,
) -> JoinHandle<TestResponse> {
    let before = admission.waiting_staff();
    let posted = posted(f, request);
    while admission.waiting_staff() == before {
        assert!(!posted.is_finished(), "the request did not wait");
        tokio::task::yield_now().await;
    }
    posted
}

async fn stored(f: &Fixture) -> (i64, i64) {
    (
        f.count("upload_orphans").await,
        f.count("candidate_documents").await,
    )
}

/// With the organization's permit held and its public waiting places full: a request past the
/// places of its own and one whose wait ends get `503` with nothing stored, one whose client
/// leaves gives its place back, and one that waits gets through with `success` once the permit
/// is free.
pub async fn assert_takes_its_turn(
    f: &Fixture,
    admission: &Arc<Admission>,
    request: impl Fn() -> Request<Body>,
    success: u16,
) {
    let organization = f.organization;
    let held = admission
        .try_acquire(organization)
        .expect("the permit is free");
    let mut public = JoinSet::new();
    for _ in 0..WAITING_PLACES_PER_ORGANIZATION {
        let admission = Arc::clone(admission);
        public.spawn(async move { drop(admission.acquire(organization, HELD_PLACE).await) });
    }
    while admission.waiting() < WAITING_PLACES_PER_ORGANIZATION {
        tokio::task::yield_now().await;
    }
    let before = stored(f).await;

    let mut others = JoinSet::new();
    for _ in 0..STAFF_WAITING_PLACES_PER_ORGANIZATION {
        let admission = Arc::clone(admission);
        others.spawn(async move { drop(admission.acquire_staff(organization, HELD_PLACE).await) });
    }
    while admission.waiting_staff() < STAFF_WAITING_PLACES_PER_ORGANIZATION {
        tokio::task::yield_now().await;
    }
    let refused = posted(f, request()).await.unwrap();
    assert_eq!(refused.status, 503, "{}", refused.text);
    others.shutdown().await;

    let gone = waiting(f, admission, request()).await;
    gone.abort();
    assert!(gone.await.is_err_and(|error| error.is_cancelled()));
    assert_eq!(admission.waiting_staff(), 0);

    let started = tokio::time::Instant::now();
    let late = waiting(f, admission, request()).await;
    // The paused clock runs to the end of the wait.
    tokio::time::pause();
    let refused = late.await.unwrap();
    assert!(started.elapsed() >= UPLOAD_WAIT);
    tokio::time::resume();
    assert_eq!(refused.status, 503, "{}", refused.text);
    assert_eq!(stored(f).await, before);

    let through = waiting(f, admission, request()).await;
    drop(held);
    let through = through.await.unwrap();
    assert_eq!(through.status, success, "{}", through.text);
    while let Some(application) = public.join_next().await {
        application.unwrap();
    }
}
