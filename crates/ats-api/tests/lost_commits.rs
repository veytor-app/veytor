//! A write whose `COMMIT` was applied but not acknowledged never answers as one that did
//! nothing, and never loses what it owed.

mod common;

use std::sync::Arc;

use ats_core::email::RecordingEmailSender;
use ats_core::ids::CandidateId;
use ats_core::testing;
use common::portal::{create_candidate, insert_portal_session, portal_call};
use common::team::{CommitFault, Org, assert_problem, org};
use common::{AuthApp, call};
use serde_json::json;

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
    let created = create_candidate(
        &app,
        &acme.owner_token,
        acme.unit,
        json!({ "full_name": "Ana Souza", "email": "ana@example.com" }),
    )
    .await;
    assert_eq!(created.status, 201, "{}", created.text);
    let id = created.json()["id"].as_str().unwrap().to_owned();
    let candidate = CandidateId::from_uuid(uuid::Uuid::parse_str(&id).unwrap());
    let (_, token) = insert_portal_session(
        &app.pool,
        acme.id,
        acme.unit,
        candidate,
        "evidence-lost-commits@ats.veytor.test",
        common::start_time(),
    )
    .await;
    Portal {
        app,
        sender,
        acme,
        candidate,
        cookie: token.cookie_value().to_owned(),
    }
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
