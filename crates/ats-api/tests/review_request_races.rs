//! Concurrent resolves of one review request (consent and privacy spec §7.5).

mod common;

use std::sync::Arc;

use ats_core::testing;
use common::portal::{create_candidate, portal_call};
use common::team::{MailpitSender, assert_problem, org};
use common::{AuthApp, call};
use serde_json::json;
use tokio::sync::Barrier;

const RESOLVERS: usize = 6;

#[tokio::test]
async fn concurrent_resolves_of_one_review_request_succeed_exactly_once() {
    let sender = MailpitSender::new();
    let app = AuthApp::with_email(sender.clone()).await;
    let org = org(&app, "review-races").await;
    let created = create_candidate(
        &app,
        &org.owner_token,
        org.unit,
        json!({ "full_name": "Ana Example", "email": "races@example.com", "country_code": "BR" }),
    )
    .await;
    assert_eq!(created.status, 201, "{}", created.text);
    let id = ats_core::ids::CandidateId::from_uuid(
        serde_json::from_value(created.json()["id"].clone()).unwrap(),
    );
    let (_, token) = common::portal::insert_portal_session(
        &app.pool,
        org.id,
        org.unit,
        id,
        "race-session@ats.veytor.test",
        ats_core::ai::Clock::now(app.clock.as_ref()),
    )
    .await;
    let cookie = token.cookie_value().to_owned();
    let request = portal_call(
        &app.router,
        "POST",
        "/v1/portal/requests",
        &cookie,
        Some(json!({ "kind": "dispute", "message": "Please check my application." })),
    )
    .await;
    assert_eq!(request.status, 201, "{}", request.text);
    let request_id = request.json()["id"].as_str().unwrap().to_owned();
    app.background.idle().await;
    let sent_before = sender.sent().len();

    let uri = format!(
        "/v1/business-units/{}/privacy-requests/{request_id}/resolve",
        org.unit
    );
    // Every task reaches the barrier before any sends, so the resolves overlap in the database.
    let barrier = Arc::new(Barrier::new(RESOLVERS));
    let tasks: Vec<_> = (0..RESOLVERS)
        .map(|_| {
            let router = app.router.clone();
            let barrier = barrier.clone();
            let uri = uri.clone();
            let owner = org.owner_token.clone();
            tokio::spawn(async move {
                barrier.wait().await;
                call(
                    &router,
                    "POST",
                    &uri,
                    &owner,
                    Some(json!({ "resolution": "confirmed", "response": "Checked." })),
                )
                .await
            })
        })
        .collect();
    let mut responses = Vec::new();
    for task in tasks {
        responses.push(task.await.unwrap());
    }

    let ok = responses.iter().filter(|r| r.status == 200).count();
    assert_eq!(ok, 1, "exactly one resolve succeeds");
    for conflict in responses.iter().filter(|r| r.status != 200) {
        assert_problem(conflict, 409, "conflict");
    }
    app.background.idle().await;
    assert_eq!(sender.sent().len(), sent_before + 1, "one email");
    let trail = testing::snapshot(&app.pool, "audit_logs").await;
    assert_eq!(
        trail
            .iter()
            .filter(|row| row.contains("privacy_request.resolved"))
            .count(),
        1,
        "one audit row"
    );
}
