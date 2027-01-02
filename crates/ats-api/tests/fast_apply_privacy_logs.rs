//! ATS-005 S2 AC 13: an application, its confirmation, and their refusals leave no name, email,
//! phone, profile URL, file name, or code in a log, a job row, or a Problem body.
//!
//! Alone in its binary: `tracing` caches each callsite's interest process-wide, so a capturing
//! subscriber must not race other tests. The test runs on one thread.

mod common;
#[path = "common/fast_apply.rs"]
mod support;

use ats_core::identity::CodeMessage;
use serde_json::{Value, json};

use common::{CapturedLogs, PEER, TestResponse, call, from_peer, send};
use support::*;

const NAME: &str = "Quintessa Canaryname";
const EMAIL: &str = "quintessa.canary@example.org";
const PHONE: &str = "+14155550199";
const PROFILE: &str = "https://www.linkedin.com/in/quintessa-canary-profile";

const CANARIES: [&str; 8] = [
    PEER,
    "198.51.100",
    "Quintessa",
    "Canaryname",
    "quintessa.canary",
    "4155550199",
    "quintessa-canary-profile",
    // The file name the request sends.
    "cv.pdf",
];

fn assert_clean(what: &str, text: &str) {
    for canary in CANARIES {
        assert!(!text.contains(canary), "{what} holds {canary}: {text}");
    }
}

fn assert_no_code(what: &str, text: &str, code: &str) {
    assert!(
        !text
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|word| word == code),
        "{what} holds the code"
    );
}

#[tokio::test]
async fn an_application_leaves_no_personal_data_in_logs_jobs_or_problems() {
    let logs = CapturedLogs::default();
    let guard = logs.install();
    let f = fixture_with_network().await;
    let mut input = f.input().await;
    input["full_name"] = json!(NAME);
    input["email"] = json!(EMAIL);
    input["linkedin_url"] = json!(PROFILE);
    let mut problems: Vec<TestResponse> = Vec::new();

    assert_eq!(f.apply(&input).await.status, 202);
    assert_eq!(f.count("intake_network_marks").await, 1);
    let mut phone = input.clone();
    phone.as_object_mut().unwrap().remove("email");
    phone["phone"] = json!(PHONE);
    let applied = f.apply(&phone).await;
    assert_eq!(applied.status, 202, "{}", applied.text);
    f.app.background.idle().await;
    let code = match &f.channel.sent()[0].message {
        CodeMessage::Code { code, .. } => code.clone(),
        other => panic!("unexpected message {other:?}"),
    };
    let token: Value = applied.json()["challenge_token"].clone();
    let wrong = if code == "000000" { "111111" } else { "000000" };
    for (guess, status) in [(wrong, 422), (code.as_str(), 200)] {
        let request = common::session_request(
            "POST",
            "/v1/portal/codes/verify",
            None,
            Some(&json!({ "challenge_token": token, "code": guess })),
        );
        let response = send(&f.router, from_peer(request, PEER)).await;
        assert_eq!(response.status, status, "{}", response.text);
        if status != 200 {
            problems.push(response);
        }
    }

    // Refusals that carry the values back to the server.
    let mut invalid = input.clone();
    invalid["phone"] = json!("4155550199");
    invalid["email"] = json!("quintessa.canary");
    problems.push(f.apply(&invalid).await);
    let mut stale = input.clone();
    stale["form_revision"] = json!("0".repeat(64));
    problems.push(f.apply(&stale).await);
    problems.push(f.apply_from(&input, b"MZ not a resume", PEER).await);
    let erasure = call(
        &f.router,
        "POST",
        "/v1/privacy/application-submission-erasures",
        &f.owner,
        Some(json!({ "email": EMAIL, "identity_checked": false })),
    )
    .await;
    problems.push(erasure);
    f.app.background.idle().await;
    drop(guard);

    for problem in &problems {
        assert!(problem.status.is_client_error(), "{}", problem.text);
        assert_clean("a problem", &problem.text);
        assert_no_code("a problem", &problem.text, &code);
    }
    let logged = logs.contents();
    assert!(logged.contains("request"), "nothing was captured");
    assert_clean("the log", &logged);
    assert_no_code("the log", &logged, &code);
    let jobs: Vec<String> = sqlx::query_scalar("SELECT row_to_json(t)::text FROM underway.task t")
        .fetch_all(&f.app.pool)
        .await
        .unwrap();
    assert!(!jobs.is_empty(), "the confirmation enqueued no job");
    for job in &jobs {
        assert_clean("a job row", job);
        assert_no_code("a job row", job, &code);
    }
}
