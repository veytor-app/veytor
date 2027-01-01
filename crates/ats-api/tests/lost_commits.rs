//! A write whose `COMMIT` was applied but not acknowledged never answers as one that did
//! nothing, and never loses what it owed.

mod common;

use std::sync::Arc;
use std::time::Duration;

use ats_api::app::{AppState, AuthConfig, LayerConfig};
use ats_api::live::LiveHub;
use ats_core::ai::clock::{Clock, ManualClock};
use ats_core::email::{EmailError, EmailSender, OutboundEmail, RecordingEmailSender, SentEmail};
use ats_core::ids::CandidateId;
use ats_core::portal::email_intents::{self, Confirmations, SWEEP_SENDS_FOR};
use ats_core::tenancy::TenantTx;
use ats_core::{repo, testing};
use common::portal::{
    create_candidate, insert_portal_session, portal_call, portal_request, request_link,
};
use common::team::{CommitFault, Org, assert_problem, org};
use common::{AuthApp, call};
use jiff::SignedDuration;
use serde_json::{Value, json};

struct Portal {
    app: AuthApp,
    sender: Arc<RecordingEmailSender>,
    acme: Org,
    candidate: CandidateId,
    cookie: String,
}

async fn portal() -> Portal {
    let sender = Arc::new(RecordingEmailSender::new());
    let app = AuthApp::with_email(sender.clone()).await;
    let acme = org(&app, "acme").await;
    let (candidate, cookie) =
        signed_in_candidate(&app, &acme, "Ana Souza", "ana@example.com").await;
    Portal {
        app,
        sender,
        acme,
        candidate,
        cookie,
    }
}

/// A new candidate of `acme` and the cookie of their portal session.
async fn signed_in_candidate(
    app: &AuthApp,
    acme: &Org,
    name: &str,
    email: &str,
) -> (CandidateId, String) {
    let created = create_candidate(
        app,
        &acme.owner_token,
        acme.unit,
        json!({ "full_name": name, "email": email }),
    )
    .await;
    assert_eq!(created.status, 201, "{}", created.text);
    app.background.idle().await;
    let id = created.json()["id"].as_str().unwrap().to_owned();
    let candidate = CandidateId::from_uuid(uuid::Uuid::parse_str(&id).unwrap());
    let (_, token) = insert_portal_session(
        &app.pool,
        acme.id,
        acme.unit,
        candidate,
        &format!("evidence-{id}@ats.veytor.test"),
        common::start_time(),
    )
    .await;
    (candidate, token.cookie_value().to_owned())
}

impl Portal {
    /// The candidate's rows of `table` that mention `of`.
    async fn rows(&self, table: &str, of: &str) -> usize {
        testing::snapshot(&self.app.pool, table)
            .await
            .into_iter()
            .filter(|row| row.contains(of) && row.contains(&self.candidate.to_string()))
            .count()
    }
}

#[tokio::test]
async fn a_portal_export_with_a_lost_acknowledgment_reports_an_unknown_outcome() {
    let p = portal().await;
    let fault = CommitFault::targeted(&p.app, "INSERT INTO privacy_requests", false, None).await;
    fault.arm();

    let lost = portal_call(&fault.router, "GET", "/v1/portal/export", &p.cookie, None).await;

    assert!(fault.spent());
    assert_problem(&lost, 503, "outcome-unknown");
    assert!(!lost.headers.contains_key("retry-after"));
    assert_eq!(p.rows("privacy_requests", "export").await, 1);
}

#[tokio::test]
async fn a_staff_export_with_a_lost_acknowledgment_reports_an_unknown_outcome() {
    let p = portal().await;
    let fault = CommitFault::targeted(&p.app, "INSERT INTO privacy_requests", false, None).await;
    fault.arm();
    let uri = format!(
        "/v1/business-units/{}/candidates/{}/export",
        p.acme.unit,
        p.candidate.as_uuid()
    );

    let lost = call(&fault.router, "POST", &uri, &p.acme.owner_token, None).await;

    assert!(fault.spent());
    assert_problem(&lost, 503, "outcome-unknown");
    assert_eq!(p.rows("privacy_requests", "export").await, 1);
}

const KEY: &str = "7f9c2ba4-e88f-4a2b-9f1d-0c6b5a3d2e11";

async fn request_review(router: &axum::Router, cookie: &str) -> common::TestResponse {
    let body = json!({ "kind": "human_review", "message": "Please look again." });
    let mut request = portal_request(
        "POST",
        "/v1/portal/requests",
        Some(cookie),
        Some(&body),
        common::PEER,
    );
    request
        .headers_mut()
        .insert("idempotency-key", KEY.parse().unwrap());
    common::send(router, request).await
}

impl Portal {
    /// What the worker runs every minute, `later` after now.
    async fn sweep(&self, later: SignedDuration) {
        let keys = testing::digest_keys();
        let with = Confirmations {
            keys: &keys,
            sender: self.sender.as_ref(),
            public_origin: common::ORIGIN,
        };
        let clock = ManualClock::new(common::start_time().checked_add(later).unwrap());
        email_intents::sweep(&self.app.pool, Some(&with), &clock, SWEEP_SENDS_FOR)
            .await
            .unwrap();
    }

    /// A review request whose acknowledgment is lost after it committed.
    async fn lose_a_review_request(&self) {
        let fault =
            CommitFault::targeted(&self.app, "INSERT INTO privacy_requests", false, None).await;
        fault.arm();
        let lost = request_review(&fault.router, &self.cookie).await;
        assert!(fault.spent());
        assert_problem(&lost, 503, "outcome-unknown");
        self.app.background.idle().await;
    }
}

#[tokio::test]
async fn the_retry_of_a_request_with_a_lost_acknowledgment_confirms_it_once() {
    let p = portal().await;
    let before = p.sender.sent().len();
    p.lose_a_review_request().await;
    assert_eq!(p.sender.sent().len(), before);

    for _ in 0..2 {
        let retried = request_review(&p.app.router, &p.cookie).await;
        assert_eq!(retried.status, 200, "{}", retried.text);
        p.app.background.idle().await;
    }
    p.sweep(SignedDuration::from_hours(2)).await;

    assert_eq!(p.sender.sent().len(), before + 1);
    assert_eq!(p.rows("privacy_requests", "human_review").await, 1);
    assert_eq!(p.rows("audit_logs", "privacy_request.created").await, 1);
}

#[tokio::test]
async fn a_request_nobody_retries_is_confirmed_by_the_sweep() {
    let p = portal().await;
    let before = p.sender.sent().len();
    p.lose_a_review_request().await;

    p.sweep(SignedDuration::from_mins(1)).await;
    p.sweep(SignedDuration::from_mins(2)).await;

    assert_eq!(p.sender.sent().len(), before + 1);
}

impl Portal {
    async fn link_rows(&self) -> [usize; 2] {
        [
            self.rows("audit_logs", "\"portal.link_sent\"").await,
            self.rows("audit_logs", "\"portal.link_send_unknown\"")
                .await,
        ]
    }
}

#[tokio::test]
async fn a_link_whose_provider_reply_was_lost_is_recorded_as_unknown_never_as_sent() {
    let p = portal().await;
    let before = p.link_rows().await;
    p.sender.fail_next(EmailError::Unavailable);
    request_link(&p.app, "acme", "ana@example.com", common::PEER).await;

    p.sweep(SignedDuration::from_mins(59)).await;
    assert_eq!(p.link_rows().await, before);
    p.sweep(SignedDuration::from_hours(1)).await;
    p.sweep(SignedDuration::from_hours(2)).await;

    assert_eq!(p.link_rows().await, [before[0], before[1] + 1]);
}

#[tokio::test]
async fn a_link_the_provider_refused_is_not_recorded() {
    let p = portal().await;
    let before = p.link_rows().await;
    p.sender.fail_next(EmailError::Rejected {
        permanent: true,
        cause: ats_core::email::RejectionCause::Other,
    });
    request_link(&p.app, "acme", "ana@example.com", common::PEER).await;

    p.sweep(SignedDuration::from_hours(2)).await;

    assert_eq!(p.link_rows().await, before);
}

#[tokio::test]
async fn a_sent_record_with_a_lost_acknowledgment_is_written_once() {
    let p = portal().await;
    let before = p.link_rows().await;
    let fault =
        CommitFault::targeted(&p.app, "DELETE FROM portal_email_intents", false, None).await;
    fault.arm();
    let body: Value = json!({ "organization_slug": "acme", "email": "ana@example.com" });
    let request = portal_request("POST", "/v1/portal/links", None, Some(&body), common::PEER);
    assert_eq!(common::send(&fault.router, request).await.status, 202);
    p.app.background.idle().await;

    assert!(fault.spent());
    assert_eq!(p.link_rows().await, [before[0] + 1, before[1]]);
}

impl Portal {
    async fn owed_request(&self) -> uuid::Uuid {
        let rows = testing::snapshot(&self.app.pool, "portal_email_intents").await;
        assert_eq!(rows.len(), 1);
        let row: Value = serde_json::from_str(&rows[0]).unwrap();
        row["id"].as_str().unwrap().parse().unwrap()
    }

    /// Holds the candidate's row lock until the returned transaction ends.
    async fn lock_candidate(&self) -> TenantTx {
        let mut tx = testing::tenant_tx(&self.app.pool, self.acme.id).await;
        repo::candidates::get_for_update(&mut tx, self.acme.unit, self.candidate)
            .await
            .unwrap()
            .unwrap();
        tx
    }

    async fn owed(&self) -> usize {
        self.rows("portal_email_intents", "request_confirmation")
            .await
    }
}

#[tokio::test]
async fn a_confirmation_gives_up_on_a_locked_candidate_and_stays_owed() {
    let p = portal().await;
    let before = p.sender.sent().len();
    p.lose_a_review_request().await;
    let request = p.owed_request().await;
    let holder = p.lock_candidate().await;

    let keys = testing::digest_keys();
    let with = Confirmations {
        keys: &keys,
        sender: p.sender.as_ref(),
        public_origin: common::ORIGIN,
    };
    let outcome = tokio::time::timeout(
        Duration::from_secs(30),
        email_intents::deliver_confirmation(
            &p.app.pool,
            &with,
            p.acme.id,
            request,
            common::start_time(),
        ),
    )
    .await
    .expect("the confirmation waited for the lock without a bound");

    assert!(outcome.is_err());
    assert_eq!(p.sender.sent().len(), before);
    assert_eq!(p.owed().await, 1);
    holder.commit().await.unwrap();
    p.sweep(SignedDuration::from_mins(2)).await;
    assert_eq!(p.sender.sent().len(), before + 1);
}

#[tokio::test]
async fn an_intent_that_fails_does_not_hold_back_the_ones_after_it() {
    let mut p = portal().await;
    let (other, other_cookie) =
        signed_in_candidate(&p.app, &p.acme, "Bia Lima", "bia@example.com").await;
    let before = p.sender.sent().len();
    p.lose_a_review_request().await;
    let holder = p.lock_candidate().await;
    p.app.clock.advance(Duration::from_secs(1));
    (p.candidate, p.cookie) = (other, other_cookie);
    p.lose_a_review_request().await;

    let keys = testing::digest_keys();
    let with = Confirmations {
        keys: &keys,
        sender: p.sender.as_ref(),
        public_origin: common::ORIGIN,
    };
    let later = ManualClock::new(
        common::start_time()
            .checked_add(SignedDuration::from_mins(5))
            .unwrap(),
    );
    let outcome = tokio::time::timeout(
        Duration::from_secs(30),
        email_intents::sweep(&p.app.pool, Some(&with), &later, SWEEP_SENDS_FOR),
    )
    .await
    .expect("the sweep waited for the lock without a bound");

    assert!(
        outcome.is_err(),
        "the failed intent is reported for a retry"
    );
    assert_eq!(p.sender.sent().len(), before + 1);
    assert_eq!(p.owed().await, 0);
    holder.commit().await.unwrap();
}

impl Portal {
    /// A review request the candidate filed and was told was received.
    async fn confirmed_request(&self) -> String {
        let created = request_review(&self.app.router, &self.cookie).await;
        assert_eq!(created.status, 201, "{}", created.text);
        self.app.background.idle().await;
        created.json()["id"].as_str().unwrap().to_owned()
    }

    async fn resolve(&self, router: &axum::Router, request: &str) -> common::TestResponse {
        let uri = format!(
            "/v1/business-units/{}/privacy-requests/{request}/resolve",
            self.acme.unit
        );
        let body = json!({ "resolution": "confirmed", "response": "We checked." });
        call(router, "POST", &uri, &self.acme.owner_token, Some(body)).await
    }

    /// A resolution whose acknowledgment is lost after it committed.
    async fn lose_a_resolution(&self, request: &str) {
        let fault =
            CommitFault::targeted(&self.app, "INSERT INTO portal_email_intents", false, None).await;
        fault.arm();
        let lost = self.resolve(&fault.router, request).await;
        assert!(fault.spent());
        assert_problem(&lost, 503, "outcome-unknown");
        self.app.background.idle().await;
    }

    async fn change_email(&self, email: &str) {
        let uri = format!(
            "/v1/business-units/{}/candidates/{}",
            self.acme.unit,
            self.candidate.as_uuid()
        );
        let body = json!({ "email": email });
        let changed = call(
            &self.app.router,
            "PATCH",
            &uri,
            &self.acme.owner_token,
            Some(body),
        )
        .await;
        assert_eq!(changed.status, 200, "{}", changed.text);
        self.app.background.idle().await;
    }

    async fn intents(&self) -> Vec<String> {
        testing::snapshot(&self.app.pool, "portal_email_intents")
            .await
            .into_iter()
            .map(|row| {
                let row: Value = serde_json::from_str(&row).unwrap();
                row["kind"].as_str().unwrap().to_owned()
            })
            .collect()
    }

    /// The addresses of the resolution emails sent so far.
    fn resolutions_sent(&self) -> Vec<String> {
        self.sender
            .sent()
            .iter()
            .filter(|sent| {
                sent.email
                    .tags()
                    .iter()
                    .any(|tag| tag.value() == "privacy_request_resolved")
            })
            .map(|sent| sent.email.to()[0].address().to_owned())
            .collect()
    }
}

#[tokio::test]
async fn a_resolution_with_a_lost_acknowledgment_is_emailed_once_by_the_sweep() {
    let p = portal().await;
    let request = p.confirmed_request().await;

    p.lose_a_resolution(&request).await;

    assert!(p.resolutions_sent().is_empty());
    assert_eq!(p.rows("privacy_requests", "\"completed\"").await, 1);
    assert_eq!(p.resolve(&p.app.router, &request).await.status, 409);
    p.sweep(SignedDuration::from_mins(1)).await;
    p.sweep(SignedDuration::from_mins(2)).await;
    assert_eq!(p.resolutions_sent(), ["ana@example.com"]);
}

#[tokio::test]
async fn the_send_after_a_resolution_and_the_sweep_send_one_email() {
    let p = portal().await;
    let request = p.confirmed_request().await;
    p.lose_a_resolution(&request).await;
    let keys = testing::digest_keys();
    let with = Confirmations {
        keys: &keys,
        sender: p.sender.as_ref(),
        public_origin: common::ORIGIN,
    };

    let (sent, ()) = tokio::join!(
        email_intents::deliver_resolution(
            &p.app.pool,
            &with,
            p.acme.id,
            request.parse().unwrap(),
            common::start_time(),
        ),
        p.sweep(SignedDuration::from_mins(1)),
    );

    sent.unwrap();
    assert_eq!(p.resolutions_sent(), ["ana@example.com"]);
}

#[tokio::test]
async fn a_rolled_back_resolution_leaves_no_intent() {
    let p = portal().await;
    let request = p.confirmed_request().await;
    let fault = CommitFault::targeted(&p.app, "INSERT INTO portal_email_intents", true, None).await;
    fault.arm();

    let lost = p.resolve(&fault.router, &request).await;

    assert!(fault.spent());
    assert_eq!(lost.status, 503, "{}", lost.text);
    p.app.background.idle().await;
    assert!(p.intents().await.is_empty());
    assert_eq!(p.rows("privacy_requests", "\"completed\"").await, 0);
}

#[tokio::test]
async fn resolving_drops_the_confirmation_still_owed() {
    let p = portal().await;
    p.lose_a_review_request().await;
    let request = p.owed_request().await.to_string();
    let before = p.sender.sent().len();

    let resolved = p.resolve(&p.app.router, &request).await;

    assert_eq!(resolved.status, 200, "{}", resolved.text);
    p.app.background.idle().await;
    assert!(p.intents().await.is_empty());
    p.sweep(SignedDuration::from_hours(2)).await;
    assert_eq!(p.sender.sent().len(), before + 1);
    assert_eq!(p.resolutions_sent(), ["ana@example.com"]);
}

#[tokio::test]
async fn a_resolution_email_goes_to_the_address_held_at_the_send() {
    let p = portal().await;
    let uri = format!(
        "/v1/business-units/{}/candidates/{}/privacy-requests",
        p.acme.unit,
        p.candidate.as_uuid()
    );
    // Staff recorded it, so the candidate reads it under any address.
    let body = json!({ "kind": "human_review", "message": "By letter.", "received_via": "letter",
        "received_on": common::start_time().to_string()[..10], "identity_checked": true });
    let recorded = call(&p.app.router, "POST", &uri, &p.acme.owner_token, Some(body)).await;
    assert_eq!(recorded.status, 201, "{}", recorded.text);
    let request = recorded.json()["id"].as_str().unwrap().to_owned();
    p.lose_a_resolution(&request).await;

    p.change_email("new@example.com").await;
    p.sweep(SignedDuration::from_mins(1)).await;

    assert_eq!(p.resolutions_sent(), ["new@example.com"]);
}

#[tokio::test]
async fn a_withheld_resolution_is_not_emailed() {
    let p = portal().await;
    let request = p.confirmed_request().await;
    p.lose_a_resolution(&request).await;

    p.change_email("new@example.com").await;
    p.sweep(SignedDuration::from_mins(1)).await;

    assert!(p.resolutions_sent().is_empty());
    assert!(p.intents().await.is_empty());
}

#[tokio::test]
async fn an_erased_candidate_is_not_emailed_about_a_resolution() {
    let p = portal().await;
    let request = p.confirmed_request().await;
    p.lose_a_resolution(&request).await;
    let uri = format!(
        "/v1/business-units/{}/candidates/{}/erasure",
        p.acme.unit,
        p.candidate.as_uuid()
    );
    let body = json!({ "confirm": true });
    let erased = call(&p.app.router, "POST", &uri, &p.acme.owner_token, Some(body)).await;
    assert_eq!(erased.status, 200, "{}", erased.text);
    p.app.background.idle().await;

    p.sweep(SignedDuration::from_mins(1)).await;

    assert!(p.resolutions_sent().is_empty());
    assert!(p.intents().await.is_empty());
}

/// Each send takes `takes` of the clock.
struct SlowSender<'a> {
    inner: &'a RecordingEmailSender,
    clock: &'a ManualClock,
    takes: Duration,
}

impl EmailSender for SlowSender<'_> {
    fn send(
        &self,
        email: OutboundEmail,
    ) -> ats_core::email::BoxFuture<'_, Result<SentEmail, EmailError>> {
        self.clock.advance(self.takes);
        self.inner.send(email)
    }
}

#[tokio::test]
async fn a_sweep_out_of_time_leaves_the_rest_unclaimed_for_the_next_run() {
    let mut p = portal().await;
    let (other, other_cookie) =
        signed_in_candidate(&p.app, &p.acme, "Bia Lima", "bia@example.com").await;
    p.lose_a_review_request().await;
    let first = p.cookie.clone();
    (p.candidate, p.cookie) = (other, other_cookie);
    p.app.clock.advance(Duration::from_secs(1));
    p.lose_a_review_request().await;
    assert_ne!(first, p.cookie);
    let before = p.sender.sent().len();
    let clock = ManualClock::new(
        common::start_time()
            .checked_add(SignedDuration::from_mins(2))
            .unwrap(),
    );
    let started = clock.now();
    let keys = testing::digest_keys();
    let slow = SlowSender {
        inner: p.sender.as_ref(),
        clock: &clock,
        takes: Duration::from_secs(20),
    };
    let with = Confirmations {
        keys: &keys,
        sender: &slow,
        public_origin: common::ORIGIN,
    };

    email_intents::sweep(&p.app.pool, Some(&with), &clock, SWEEP_SENDS_FOR)
        .await
        .unwrap();

    assert!(clock.now() > started);
    assert_eq!(p.sender.sent().len(), before + 1);
    assert_eq!(p.intents().await, ["request_confirmation"]);
    p.sweep(SignedDuration::from_mins(10)).await;
    assert_eq!(p.sender.sent().len(), before + 2);
}

impl Portal {
    /// A router of this app and the hub whose shutdown the server signals on `SIGTERM`.
    fn server(&self) -> (axum::Router, Arc<LiveHub>) {
        let mut state = AppState::new(self.app.pool.clone(), testing::digest_keys())
            .with_clock(self.app.clock.clone())
            .with_auth(AuthConfig {
                public_origin: Some(common::ORIGIN.to_owned()),
                ..AuthConfig::default()
            });
        state.email = self.app.email.clone();
        state.background = self.app.background.clone();
        let hub = state.live.clone();
        (ats_api::app::router(state, LayerConfig::default()), hub)
    }

    /// Makes the database refuse every `portal.link_sent` row, counting the refusals.
    async fn refuse_link_records(&self) {
        sqlx::raw_sql(
            "CREATE SEQUENCE refused_link_records;
             CREATE FUNCTION refuse_link_record() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN PERFORM nextval('refused_link_records'); RAISE EXCEPTION 'refused'; END $$;
             CREATE TRIGGER refuse_link_record BEFORE INSERT ON audit_logs FOR EACH ROW
             WHEN (NEW.action = 'portal.link_sent') EXECUTE FUNCTION refuse_link_record();",
        )
        .execute(&self.app.pool)
        .await
        .unwrap();
    }

    async fn refused_link_records(&self) -> i64 {
        sqlx::query_scalar(
            "SELECT CASE WHEN is_called THEN last_value ELSE 0 END FROM refused_link_records",
        )
        .fetch_one(&self.app.pool)
        .await
        .unwrap()
    }

    /// Far less than the 63 seconds the retry waits add up to.
    async fn finish_background_work(&self) {
        tokio::time::timeout(Duration::from_secs(20), self.app.background.idle())
            .await
            .expect("shutdown does not wait for the remaining retries");
    }
}

async fn ask_for_a_link(router: &axum::Router) {
    let body: Value = json!({ "organization_slug": "acme", "email": "ana@example.com" });
    let request = portal_request("POST", "/v1/portal/links", None, Some(&body), common::PEER);
    assert_eq!(common::send(router, request).await.status, 202);
}

#[tokio::test]
async fn shutdown_ends_the_wait_of_a_refused_link_record_and_leaves_it_to_the_sweep() {
    let p = portal().await;
    let (router, hub) = p.server();
    let before = p.link_rows().await;
    p.refuse_link_records().await;
    ask_for_a_link(&router).await;
    while p.refused_link_records().await == 0 {
        tokio::task::yield_now().await;
    }

    hub.shutdown();
    p.finish_background_work().await;

    // The first attempt, one more on the request, and one more only if a wait had ended first.
    assert!((2..=3).contains(&p.refused_link_records().await));
    assert_eq!(p.intents().await, ["sign_in_link"]);
    p.sweep(SignedDuration::from_hours(1)).await;
    assert_eq!(p.link_rows().await, [before[0], before[1] + 1]);
}

#[tokio::test]
async fn a_link_record_that_begins_after_shutdown_is_tried_once() {
    let p = portal().await;
    let (router, hub) = p.server();
    p.refuse_link_records().await;

    hub.shutdown();
    ask_for_a_link(&router).await;
    p.finish_background_work().await;

    assert_eq!(p.refused_link_records().await, 1);
    assert_eq!(p.intents().await, ["sign_in_link"]);
}
