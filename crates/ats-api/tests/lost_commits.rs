//! A write whose `COMMIT` was applied but not acknowledged never answers as one that did
//! nothing, and never loses what it owed.

mod common;

use std::sync::Arc;
use std::time::Duration;

use ats_core::email::{EmailError, RecordingEmailSender};
use ats_core::ids::CandidateId;
use ats_core::portal::email_intents::{self, Confirmations};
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
        let now = common::start_time().checked_add(later).unwrap();
        email_intents::sweep(&self.app.pool, Some(&with), now)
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
    p.sender.fail_next(EmailError::Rejected { permanent: true });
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
    let later = common::start_time()
        .checked_add(SignedDuration::from_mins(5))
        .unwrap();
    let outcome = tokio::time::timeout(
        Duration::from_secs(30),
        email_intents::sweep(&p.app.pool, Some(&with), later),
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
