//! Races between a portal link redemption and a candidate write, and the separation of the
//! credential revocation by organization and business unit (consent and privacy spec §7.3).

mod common;

use std::sync::Arc;
use std::time::Duration;

use ats_api::app::{AppState, AuthConfig, LayerConfig, router};
use ats_core::ai::Clock;
use ats_core::auth::link_token::LinkToken;
use ats_core::email::{
    BoxFuture, EmailError, EmailSender, OutboundEmail, RecordingEmailSender, SentEmail,
};
use ats_core::ids::CandidateId;
use ats_core::testing;
use common::portal::{
    change_email_while_waiting, create_candidate, open_path, portal_call, portal_request, redeem,
};
use common::team::{Org, org};
use common::{AuthApp, CapturedLogs, TestResponse};
use serde_json::json;
use tokio::sync::{Notify, Semaphore};

fn unique_email(prefix: &str) -> String {
    format!("{prefix}-{}@example.com", uuid::Uuid::new_v4().simple())
}

async fn candidate_in(
    app: &AuthApp,
    org: &Org,
    unit: ats_core::ids::BusinessUnitId,
    email: &str,
) -> CandidateId {
    let response = create_candidate(
        app,
        &org.owner_token,
        unit,
        json!({ "full_name": "Ana Souza", "email": email }),
    )
    .await;
    assert_eq!(response.status, 201, "{}", response.text);
    CandidateId::from_uuid(response.json()["id"].as_str().unwrap().parse().unwrap())
}

fn last_token(sender: &RecordingEmailSender, slug: &str) -> String {
    common::team::recorded_token(sender, &open_path(slug))
}

async fn rows_of(app: &AuthApp, table: &str, needle: &str) -> usize {
    testing::snapshot(&app.pool, table)
        .await
        .iter()
        .filter(|row| row.contains(needle))
        .count()
}

async fn change_email(app: &AuthApp, org: &Org, id: CandidateId, email: &str) {
    let changed = common::call(
        &app.router,
        "PATCH",
        &format!("/v1/business-units/{}/candidates/{id}", org.unit),
        &org.owner_token,
        Some(json!({ "email": email })),
    )
    .await;
    assert_eq!(changed.status, 200, "{}", changed.text);
}

/// The state of an API on `pool` that shares the app's clock, email sender and background work.
fn state_on(app: &AuthApp, pool: sqlx::PgPool) -> AppState {
    let mut state = AppState::new(pool, testing::digest_keys())
        .with_clock(app.clock.clone())
        .with_auth(AuthConfig {
            public_origin: Some(common::ORIGIN.to_owned()),
            ..AuthConfig::default()
        });
    state.email = app.email.clone();
    state.background = app.background.clone();
    state
}

/// A router on the app's database, with its link work capacity and the given wait for it.
fn router_with_link_work(app: &AuthApp, wait: Duration) -> (axum::Router, Arc<Semaphore>) {
    let state = state_on(app, app.pool.clone()).with_link_work_wait(wait);
    let capacity = state.link_work_admission();
    (router(state, LayerConfig::default()), capacity)
}

async fn request_link_on(router: &axum::Router, email: &str) -> TestResponse {
    let body = json!({ "organization_slug": "acme", "email": email });
    common::send(
        router,
        portal_request("POST", "/v1/portal/links", None, Some(&body), common::PEER),
    )
    .await
}

async fn link_sent_rows(app: &AuthApp, candidate: CandidateId) -> usize {
    testing::snapshot(&app.pool, "audit_logs")
        .await
        .iter()
        .filter(|row| {
            row.contains("portal.link_sent")
                && row.contains("sign_in")
                && row.contains(&candidate.to_string())
        })
        .count()
}

async fn hold_candidate(app: &AuthApp, org: &Org, id: CandidateId) -> ats_core::tenancy::TenantTx {
    let mut holder = testing::tenant_tx(&app.pool, org.id).await;
    let locked = testing::try_execute(
        &mut holder,
        "SELECT 1 FROM candidates WHERE organization_id = $1 AND id = $2 FOR UPDATE",
        org.id.as_uuid(),
        id.as_uuid(),
    )
    .await
    .expect("lock the candidate");
    assert_eq!(locked, 1);
    holder
}

#[tokio::test]
async fn an_email_correction_that_commits_while_a_redemption_waits_refuses_the_old_link() {
    let sender = Arc::new(RecordingEmailSender::new());
    let app = AuthApp::with_email(sender.clone()).await;
    let acme = org(&app, "acme").await;
    let id = candidate_in(&app, &acme, acme.unit, &unique_email("before")).await;
    let token = last_token(&sender, "acme");

    let waiting = redeem(&app.router, &token);
    let response =
        change_email_while_waiting(&app, &acme, id, &unique_email("after"), waiting).await;
    common::team::assert_problem(&response, 400, "invalid-token");
    assert!(!response.headers.contains_key("set-cookie"));
    assert_eq!(rows_of(&app, "portal_sessions", &id.to_string()).await, 0);
}

/// ADR 0010 section 6: the binding is checked again at the entry of the handler's transaction,
/// under the candidate lock. A key changed after the session was extracted and before that
/// transaction refuses the protected write, which writes nothing.
#[tokio::test]
async fn a_key_change_after_extraction_and_before_the_transaction_refuses_the_write() {
    let sender = Arc::new(RecordingEmailSender::new());
    let app = AuthApp::with_email(sender.clone()).await;
    let acme = org(&app, "acme").await;
    let id = candidate_in(&app, &acme, acme.unit, &unique_email("before")).await;
    let opened = redeem(&app.router, &last_token(&sender, "acme")).await;
    assert_eq!(opened.status, 200, "{}", opened.text);
    let cookie = opened.portal_cookie();
    let me = portal_call(&app.router, "GET", "/v1/portal/me", &cookie, None).await;
    assert_eq!(me.status, 200, "{}", me.text);
    let me = me.json();
    let notice = &me["notices"]["ai_scoring"];
    let grant = portal_call(
        &app.router,
        "PUT",
        "/v1/portal/consents/ai_scoring",
        &cookie,
        Some(json!({
            "action": "grant",
            "notice_version": notice["version"],
            "notice_sha256": notice["sha256"],
            "session_reference": me["session_reference"],
        })),
    );
    let response = change_email_while_waiting(&app, &acme, id, &unique_email("after"), grant).await;
    common::team::assert_problem(&response, 401, "unauthenticated");
    assert_eq!(rows_of(&app, "privacy_consents", &id.to_string()).await, 0);
}

#[tokio::test]
async fn an_email_correction_after_a_redemption_ends_the_new_session() {
    let sender = Arc::new(RecordingEmailSender::new());
    let app = AuthApp::with_email(sender.clone()).await;
    let acme = org(&app, "acme").await;
    let id = candidate_in(&app, &acme, acme.unit, &unique_email("before")).await;
    let opened = redeem(&app.router, &last_token(&sender, "acme")).await;
    assert_eq!(opened.status, 200, "{}", opened.text);
    let cookie = opened.portal_cookie();

    change_email(&app, &acme, id, &unique_email("after")).await;
    let me = portal_call(&app.router, "GET", "/v1/portal/me", &cookie, None).await;
    common::team::assert_problem(&me, 401, "unauthenticated");
    assert_eq!(rows_of(&app, "portal_sessions", &id.to_string()).await, 0);
}

#[tokio::test]
async fn an_erasure_racing_a_redemption_leaves_no_working_credential() {
    let sender = Arc::new(RecordingEmailSender::new());
    let app = AuthApp::with_email(sender.clone()).await;
    let acme = org(&app, "acme").await;
    let id = candidate_in(&app, &acme, acme.unit, &unique_email("erased")).await;
    let token = last_token(&sender, "acme");

    // The erasure waits behind this lock first; the redemption queues behind the erasure.
    let mut holder = testing::tenant_tx(&app.pool, acme.id).await;
    testing::try_execute(
        &mut holder,
        "SELECT 1 FROM candidates WHERE organization_id = $1 AND id = $2 FOR SHARE",
        acme.id.as_uuid(),
        id.as_uuid(),
    )
    .await
    .expect("share the candidate");
    let pid = testing::backend_pid(&mut holder).await;
    let erase_path = format!("/v1/business-units/{}/candidates/{id}/erasure", acme.unit);
    let erase = common::call(
        &app.router,
        "POST",
        &erase_path,
        &acme.owner_token,
        Some(json!({ "confirm": true })),
    );
    let redemption = redeem(&app.router, &token);
    let release = async {
        testing::until_someone_waits_on(&app.pool, pid).await;
        holder.commit().await.unwrap();
    };
    let (erased, redeemed, ()) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(erase, redemption, release)
    })
    .await
    .expect("both finish once the holder commits");
    assert_eq!(erased.status, 200, "{}", erased.text);
    // Whichever order the database chose, nothing signs the candidate in afterwards.
    if redeemed.status == 200 {
        let me = portal_call(
            &app.router,
            "GET",
            "/v1/portal/me",
            &redeemed.portal_cookie(),
            None,
        )
        .await;
        common::team::assert_problem(&me, 401, "unauthenticated");
    } else {
        assert!(!redeemed.headers.contains_key("set-cookie"));
    }
    assert_eq!(rows_of(&app, "portal_sessions", &id.to_string()).await, 0);
    assert_eq!(rows_of(&app, "portal_links", &id.to_string()).await, 0);
}

/// Holds the candidate's link rows `FOR UPDATE` in an open transaction and returns it with its
/// backend pid: whoever needs those rows next queues behind it.
async fn hold_links(
    app: &AuthApp,
    org: &Org,
    id: CandidateId,
) -> (ats_core::tenancy::TenantTx, i32) {
    let mut holder = testing::tenant_tx(&app.pool, org.id).await;
    let locked = testing::try_execute(
        &mut holder,
        "SELECT 1 FROM portal_links WHERE organization_id = $1 AND candidate_id = $2 FOR UPDATE",
        org.id.as_uuid(),
        id.as_uuid(),
    )
    .await
    .expect("lock the links");
    assert_eq!(locked, 1);
    let pid = testing::backend_pid(&mut holder).await;
    (holder, pid)
}

/// Blocks every insert into `portal_sessions` while the transaction is open: a redemption that
/// reaches its session step, after it holds the candidate and the link, waits here.
async fn hold_session_inserts(app: &AuthApp, org: &Org) -> (ats_core::tenancy::TenantTx, i32) {
    let mut holder = testing::tenant_tx(&app.pool, org.id).await;
    testing::execute_plain(
        &mut holder,
        "LOCK TABLE portal_sessions IN SHARE ROW EXCLUSIVE MODE",
    )
    .await;
    let pid = testing::backend_pid(&mut holder).await;
    (holder, pid)
}

async fn erase(app: &AuthApp, org: &Org, id: CandidateId) -> TestResponse {
    let path = format!("/v1/business-units/{}/candidates/{id}/erasure", org.unit);
    common::call(
        &app.router,
        "POST",
        &path,
        &org.owner_token,
        Some(json!({ "confirm": true })),
    )
    .await
}

#[tokio::test]
async fn an_erasure_that_holds_the_candidate_first_makes_a_later_redemption_wait_without_deadlock()
{
    let sender = Arc::new(RecordingEmailSender::new());
    let app = AuthApp::with_email(sender.clone()).await;
    let acme = org(&app, "acme").await;
    let id = candidate_in(&app, &acme, acme.unit, &unique_email("erased")).await;
    let token = last_token(&sender, "acme");

    // The erasure locks the candidate, then waits to delete the link that this holder has.
    let (holder, pid) = hold_links(&app, &acme, id).await;
    let erasing = erase(&app, &acme, id);
    let waiting = async {
        // Wait for the erasure alone, so the redemption is sent after it holds the candidate.
        testing::until_someone_waits_on(&app.pool, pid).await;
        let redemption = redeem(&app.router, &token);
        let release = async {
            testing::until_waiters_on(&app.pool, pid, 2).await;
            holder.commit().await.unwrap();
        };
        let (redeemed, ()) = tokio::join!(redemption, release);
        redeemed
    };
    let (erased, redeemed) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(erasing, waiting)
    })
    .await
    .expect("both finish once the holder commits");
    assert_eq!(erased.status, 200, "{}", erased.text);
    common::team::assert_problem(&redeemed, 400, "invalid-token");
    assert!(!redeemed.headers.contains_key("set-cookie"));
    assert_eq!(rows_of(&app, "portal_sessions", &id.to_string()).await, 0);
    assert_eq!(rows_of(&app, "portal_links", &id.to_string()).await, 0);
}

#[tokio::test]
async fn a_redemption_that_holds_the_candidate_first_makes_a_later_erasure_wait_without_deadlock() {
    let sender = Arc::new(RecordingEmailSender::new());
    let app = AuthApp::with_email(sender.clone()).await;
    let acme = org(&app, "acme").await;
    let id = candidate_in(&app, &acme, acme.unit, &unique_email("erased")).await;
    let token = last_token(&sender, "acme");

    // The redemption holds the candidate and the link, then waits to insert its session.
    let (holder, pid) = hold_session_inserts(&app, &acme).await;
    let redemption = redeem(&app.router, &token);
    let waiting = async {
        // Wait for the redemption alone, so the erasure is sent after it holds the candidate.
        testing::until_someone_waits_on(&app.pool, pid).await;
        let erasing = erase(&app, &acme, id);
        let release = async {
            testing::until_waiters_on(&app.pool, pid, 2).await;
            holder.commit().await.unwrap();
        };
        let (erased, ()) = tokio::join!(erasing, release);
        erased
    };
    let (redeemed, erased) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(redemption, waiting)
    })
    .await
    .expect("both finish once the holder commits");
    assert_eq!(erased.status, 200, "{}", erased.text);
    // The redemption committed first, so it signed the candidate in; the erasure then removed
    // the session before the route revalidated it, and no cookie leaves.
    let signed_in = testing::snapshot(&app.pool, "audit_logs")
        .await
        .iter()
        .filter(|row| row.contains("portal.signed_in") && row.contains(&id.to_string()))
        .count();
    assert_eq!(signed_in, 1);
    common::team::assert_problem(&redeemed, 400, "invalid-token");
    assert!(!redeemed.headers.contains_key("set-cookie"));
    assert_eq!(rows_of(&app, "portal_sessions", &id.to_string()).await, 0);
    assert_eq!(rows_of(&app, "portal_links", &id.to_string()).await, 0);
}

#[tokio::test]
async fn a_link_that_expires_while_its_redemption_waits_is_refused() {
    let sender = Arc::new(RecordingEmailSender::new());
    let app = AuthApp::with_email(sender.clone()).await;
    let acme = org(&app, "acme").await;
    let id = candidate_in(&app, &acme, acme.unit, &unique_email("expiring")).await;
    let token = last_token(&sender, "acme");

    let mut holder = hold_candidate(&app, &acme, id).await;
    let pid = testing::backend_pid(&mut holder).await;
    let waiting = redeem(&app.router, &token);
    tokio::pin!(waiting);
    tokio::select! {
        response = &mut waiting => panic!("the redemption answered before waiting: {}", response.status),
        () = testing::until_someone_waits_on(&app.pool, pid) => {}
    }
    app.clock.advance(Duration::from_secs(24 * 3600 + 1));
    holder.commit().await.unwrap();
    let response = waiting.await;
    common::team::assert_problem(&response, 400, "invalid-token");
    assert!(!response.headers.contains_key("set-cookie"));
    assert_eq!(rows_of(&app, "portal_sessions", &id.to_string()).await, 0);
}

#[tokio::test]
async fn an_email_change_revokes_only_that_candidates_credentials() {
    let sender = Arc::new(RecordingEmailSender::new());
    let app = AuthApp::with_email(sender.clone()).await;
    let acme = org(&app, "acme").await;
    let beta = org(&app, "beta").await;
    let second = common::call(
        &app.router,
        "POST",
        "/v1/business-units",
        &acme.owner_token,
        Some(json!({ "name": "Acme US", "country_code": "US", "tax_id": "12-3456789" })),
    )
    .await;
    assert_eq!(second.status, 201, "{}", second.text);
    let second_unit = ats_core::ids::BusinessUnitId::from_uuid(
        second.json()["id"].as_str().unwrap().parse().unwrap(),
    );

    // One address, three candidates: another unit of the organization, and another organization.
    let shared = unique_email("shared");
    let changed = candidate_in(&app, &acme, acme.unit, &shared).await;
    let changed_token = last_token(&sender, "acme");
    let other_unit = candidate_in(&app, &acme, second_unit, &shared).await;
    let other_unit_token = last_token(&sender, "acme");
    let other_org = candidate_in(&app, &beta, beta.unit, &shared).await;
    let other_org_token = last_token(&sender, "beta");
    assert_ne!(changed, other_unit);
    assert_ne!(changed, other_org);

    let session = redeem(&app.router, &other_org_token).await;
    assert_eq!(session.status, 200, "{}", session.text);
    let other_org_cookie = session.portal_cookie();
    let session = redeem(&app.router, &changed_token).await;
    assert_eq!(session.status, 200, "{}", session.text);
    let changed_cookie = session.portal_cookie();

    change_email(&app, &acme, changed, &unique_email("moved")).await;

    let me = portal_call(&app.router, "GET", "/v1/portal/me", &changed_cookie, None).await;
    common::team::assert_problem(&me, 401, "unauthenticated");
    let me = portal_call(&app.router, "GET", "/v1/portal/me", &other_org_cookie, None).await;
    assert_eq!(me.status, 200, "{}", me.text);
    // The unused link of the other unit's candidate still opens a session.
    let opened = redeem(&app.router, &other_unit_token).await;
    assert_eq!(opened.status, 200, "{}", opened.text);
    let me = portal_call(
        &app.router,
        "GET",
        "/v1/portal/me",
        &opened.portal_cookie(),
        None,
    )
    .await;
    assert_eq!(me.status, 200, "{}", me.text);
}

/// Holds every email until the test lets it go, and says when a send began.
struct GatedSender {
    gate: Semaphore,
    entered: Notify,
    inner: RecordingEmailSender,
}

impl EmailSender for GatedSender {
    fn send(&self, email: OutboundEmail) -> BoxFuture<'_, Result<SentEmail, EmailError>> {
        Box::pin(async move {
            self.entered.notify_one();
            let _permit = self.gate.acquire().await.expect("the gate stays open");
            self.inner.send(email).await
        })
    }
}

#[tokio::test]
async fn the_sent_audit_row_is_written_even_when_link_work_capacity_is_full() {
    let sender = Arc::new(GatedSender {
        gate: Semaphore::new(1),
        entered: Notify::new(),
        inner: RecordingEmailSender::new(),
    });
    let app = AuthApp::with_email(sender.clone()).await;
    let acme = org(&app, "acme").await;
    let email = unique_email("admission");
    let emailed = candidate_in(&app, &acme, acme.unit, &email).await;
    sender.gate.forget_permits(1);
    assert_eq!(sender.gate.available_permits(), 0);
    // Drop the stored wake-up of the notice email; only the link email counts below.
    let _ = tokio::time::timeout(Duration::ZERO, sender.entered.notified()).await;

    // No wait at all: the record outlasts the deadline that bounds the work before the send.
    let (router, capacity) = router_with_link_work(&app, Duration::ZERO);
    assert_eq!(request_link_on(&router, &email).await.status, 202);
    sender.entered.notified().await;

    // The email goes out while the capacity is full; its audit row waits for a permit.
    let permits = capacity.available_permits() as u32;
    let mut held = capacity.clone().acquire_many_owned(permits).await.unwrap();
    let before = sender.inner.sent().len();
    sender.gate.add_permits(1);
    while sender.inner.sent().len() == before {
        tokio::task::yield_now().await;
    }
    // A released permit goes straight to a queued waiter, so one is left to take only when the
    // audit row is not waiting for it.
    drop(held.split(1));
    assert!(
        capacity.try_acquire().is_err(),
        "the audit row waits for a permit"
    );
    drop(held);
    app.background.idle().await;
    assert_eq!(
        link_sent_rows(&app, emailed).await,
        1,
        "one row for the link that was emailed"
    );
}

#[tokio::test]
async fn a_link_request_is_accepted_and_dropped_when_link_work_capacity_stays_full() {
    let logs = CapturedLogs::default();
    let _guard = logs.install();
    let sender = Arc::new(RecordingEmailSender::new());
    let app = AuthApp::with_email(sender.clone()).await;
    let acme = org(&app, "acme").await;
    let email = unique_email("overloaded");
    let id = candidate_in(&app, &acme, acme.unit, &email).await;
    let sent_before = sender.sent().len();
    let links_before = rows_of(&app, "portal_links", &id.to_string()).await;

    let (router, capacity) = router_with_link_work(&app, Duration::from_millis(1));
    let permits = capacity.available_permits() as u32;
    let _held = capacity.acquire_many_owned(permits).await.unwrap();
    assert_eq!(request_link_on(&router, &email).await.status, 202);
    app.background.idle().await;

    assert_eq!(sender.sent().len(), sent_before, "no email was sent");
    assert_eq!(
        rows_of(&app, "portal_links", &id.to_string()).await,
        links_before
    );
    let logs = logs.contents();
    let outcomes: Vec<&str> = logs
        .lines()
        .filter(|line| line.contains("portal.link.requested"))
        .collect();
    assert_eq!(outcomes.len(), 1, "{logs}");
    assert!(outcomes[0].contains("overloaded"), "{logs}");
    assert!(!logs.contains(&email), "{logs}");
}

/// The status codes of two public portal requests that name no candidate.
async fn public_answers(router: &axum::Router) -> [u16; 2] {
    let body = json!({ "organization_slug": "acme", "email": unique_email("unknown") });
    let link = common::send(
        router,
        portal_request(
            "POST",
            "/v1/portal/links",
            None,
            Some(&body),
            "203.0.113.20",
        ),
    )
    .await;
    let session = redeem(router, LinkToken::generate().expose()).await;
    [link.status.as_u16(), session.status.as_u16()]
}

#[tokio::test]
async fn link_requests_for_a_locked_candidate_do_not_change_other_public_answers() {
    let sender = Arc::new(RecordingEmailSender::new());
    let app = AuthApp::with_email(sender.clone()).await;
    let acme = org(&app, "acme").await;
    let email = unique_email("locked");
    let id = candidate_in(&app, &acme, acme.unit, &email).await;

    // Four connections: the public gate and the detached link work share two.
    let mut settings = app.test_db.settings();
    settings.max_connections = 4;
    let pool = ats_core::db::connect(&settings).await.unwrap();
    // A public wait shorter than the 1 s that link work waits for the candidate lock: a public
    // request that needed a permit of that work is refused, not served once the work gives up.
    let state = state_on(&app, pool).with_portal_wait(Duration::from_millis(50));
    let router = router(state, LayerConfig::default());
    let unlocked = public_answers(&router).await;
    app.background.idle().await;

    let mut holder = hold_candidate(&app, &acme, id).await;
    let pid = testing::backend_pid(&mut holder).await;
    // As many as the two permits that one shared gate of this pool has.
    for _ in 0..2 {
        let accepted = request_link_on(&router, &email).await;
        assert_eq!(accepted.status, 202, "{}", accepted.text);
    }
    testing::until_someone_waits_on(&app.pool, pid).await;
    assert_eq!(public_answers(&router).await, unlocked);
    holder.commit().await.unwrap();
    app.background.idle().await;
}

/// A request body that has sent nothing and never will: the client is slow.
struct StalledBody {
    polled: Arc<Notify>,
}

impl http_body::Body for StalledBody {
    type Data = axum::body::Bytes;
    type Error = std::convert::Infallible;

    fn poll_frame(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<http_body::Frame<Self::Data>, Self::Error>>> {
        self.polled.notify_one();
        std::task::Poll::Pending
    }
}

async fn session_in(app: &AuthApp, org: &Org, email: &str) -> String {
    let id = candidate_in(app, org, org.unit, email).await;
    let (_, token) = common::portal::insert_portal_session(
        &app.pool,
        org.id,
        org.unit,
        id,
        "stalled-body@ats.veytor.test",
        app.clock.now(),
    )
    .await;
    token.cookie_value().to_owned()
}

/// The admission permit covers authentication and the guarded transaction, not the wait for a
/// request body: one session that opens a request and never sends its body holds no capacity, so
/// another organization's portal request is still served when the gate has a single permit.
#[tokio::test]
async fn a_stalled_request_body_holds_no_portal_admission() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let globex = org(&app, "globex").await;
    let stalled_cookie = session_in(&app, &acme, &unique_email("stalled")).await;
    let other_cookie = session_in(&app, &globex, &unique_email("other")).await;

    // A pool of two connections admits one portal request at a time.
    let mut settings = app.test_db.settings();
    settings.max_connections = 2;
    let pool = ats_core::db::connect(&settings).await.unwrap();
    let router = app.router_on(&pool);

    let polled = Arc::new(Notify::new());
    let request = axum::http::Request::builder()
        .method("POST")
        .uri("/v1/portal/requests")
        .header("origin", common::ORIGIN)
        .header(
            "cookie",
            format!("{}={stalled_cookie}", common::portal::PORTAL_COOKIE),
        )
        .header("content-type", "application/json")
        .header("idempotency-key", uuid::Uuid::new_v4().to_string())
        .body(axum::body::Body::new(StalledBody {
            polled: polled.clone(),
        }))
        .unwrap();
    let stalled = tokio::spawn({
        let router = router.clone();
        async move { common::send(&router, common::from_peer(request, common::PEER)).await }
    });
    // The handler's extractors have run when the body is first polled.
    polled.notified().await;

    let served = portal_call(&router, "GET", "/v1/portal/me", &other_cookie, None).await;
    assert_eq!(served.status, 200, "{}", served.text);
    stalled.abort();
}

/// A portal session opened now for a fresh candidate, with the candidate lock held by another
/// connection and a privacy request already waiting on it. `before_release` moves the clock while
/// the request waits; the answer comes after the lock is released.
async fn request_waiting_across(
    app: &AuthApp,
    org: &Org,
    cookie: &str,
    id: CandidateId,
    before_release: impl FnOnce(&AuthApp),
) -> TestResponse {
    let mut holder = hold_candidate(app, org, id).await;
    let pid = testing::backend_pid(&mut holder).await;
    let body = json!({ "kind": "dispute", "message": "Please check my record." });
    let mut request = portal_request(
        "POST",
        "/v1/portal/requests",
        Some(cookie),
        Some(&body),
        common::PEER,
    );
    request.headers_mut().insert(
        "idempotency-key",
        uuid::Uuid::new_v4().to_string().parse().unwrap(),
    );
    let waiting = common::send(&app.router, request);
    tokio::pin!(waiting);
    tokio::select! {
        response = &mut waiting => panic!("the request answered before waiting: {}", response.status),
        () = testing::until_someone_waits_on(&app.pool, pid) => {}
    }
    before_release(app);
    holder.commit().await.unwrap();
    waiting.await
}

async fn session_for(app: &AuthApp, org: &Org) -> (String, CandidateId) {
    let id = candidate_in(app, org, org.unit, &unique_email("expiry")).await;
    let (_, token) = common::portal::insert_portal_session(
        &app.pool,
        org.id,
        org.unit,
        id,
        "expiry@ats.veytor.test",
        app.clock.now(),
    )
    .await;
    (token.cookie_value().to_owned(), id)
}

async fn assert_refused_without_effect(app: &AuthApp, response: &TestResponse, id: CandidateId) {
    assert_eq!(response.status, 401, "{}", response.text);
    assert!(!response.text.contains("Please check my record."));
    assert_eq!(rows_of(app, "privacy_requests", &id.to_string()).await, 0);
}

#[tokio::test]
async fn a_session_that_passes_its_idle_deadline_while_waiting_for_the_candidate_lock_is_refused() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let (cookie, id) = session_for(&app, &acme).await;
    let response = request_waiting_across(&app, &acme, &cookie, id, |app| {
        app.clock
            .advance(ats_core::portal::SESSION_IDLE_TIMEOUT + Duration::from_secs(1));
    })
    .await;
    assert_refused_without_effect(&app, &response, id).await;
}

#[tokio::test]
async fn a_session_that_passes_its_absolute_deadline_while_waiting_for_the_candidate_lock_is_refused()
 {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let (cookie, id) = session_for(&app, &acme).await;
    // Activity keeps the idle deadline sliding, so only the absolute deadline is left to pass.
    let step = ats_core::portal::SESSION_IDLE_TIMEOUT - Duration::from_secs(60);
    let mut elapsed = Duration::ZERO;
    while elapsed + step < ats_core::portal::SESSION_ABSOLUTE_TIMEOUT - Duration::from_secs(60) {
        app.clock.advance(step);
        elapsed += step;
        let seen = portal_call(&app.router, "GET", "/v1/portal/me", &cookie, None).await;
        assert_eq!(seen.status, 200, "{}", seen.text);
    }
    let response = request_waiting_across(&app, &acme, &cookie, id, |app| {
        app.clock
            .advance(ats_core::portal::SESSION_ABSOLUTE_TIMEOUT - elapsed + Duration::from_secs(1));
    })
    .await;
    assert_refused_without_effect(&app, &response, id).await;
}

#[tokio::test]
async fn a_session_with_time_left_after_the_candidate_lock_is_served() {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let (cookie, id) = session_for(&app, &acme).await;
    let response = request_waiting_across(&app, &acme, &cookie, id, |app| {
        app.clock
            .advance(ats_core::portal::SESSION_IDLE_TIMEOUT - Duration::from_secs(60));
    })
    .await;
    assert!(response.status.is_success(), "{}", response.text);
    assert_eq!(rows_of(&app, "privacy_requests", &id.to_string()).await, 1);
}
