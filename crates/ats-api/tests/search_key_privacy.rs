//! The stored folded copy of a candidate's name and email (`candidates.search_key`, ADR 0008
//! section 6) never leaves the database: no response, export, audit entry, or log holds it.
//!
//! Alone in its binary: `tracing` caches each callsite's interest process-wide.

mod common;

use ats_core::auth::OrgRole;
use ats_core::ids::JobId;
use ats_core::jobs::{JobStatus, testing as jobs_testing};
use ats_core::testing;
use serde_json::json;
use uuid::Uuid;

use common::{AuthApp, CapturedLogs, call};

const NAME: &str = "Zo\u{eb} \u{c5}ngstr\u{f6}m-Prob\u{e9}";
/// The edit's new name, and its folded form.
const EDITED: &str = "Chlo\u{e9} \u{c5}ngstr\u{f6}m-Prob\u{e9}";
const EDITED_FOLDED: &str = "chloe angstrom-probe";
/// What both folded names hold and no stored or shown name spells.
const NEEDLE: &str = "angstrom-probe";
const EMAIL: &str = "z.probe@example.test";
/// What only the folded copy spells: the name lower case and without accents.
const FOLDED: &str = "zoe angstrom-probe";

#[tokio::test]
async fn the_folded_copy_reaches_no_response_export_audit_entry_or_log() {
    let logs = CapturedLogs::default();
    let _guard = logs.install();
    let app = AuthApp::new().await;
    let (org, unit) = testing::create_organization(&app.pool, "search-key").await;
    let owner =
        testing::insert_user(&app.pool, org, "owner@example.com", OrgRole::Owner, None).await;
    let session = common::session_for(&app.pool, org, owner).await;
    let scope = format!("/v1/business-units/{unit}");
    let send = |method: &'static str, uri: String, body| {
        let router = app.router.clone();
        let session = session.clone();
        async move { call(&router, method, &uri, &session, body).await }
    };
    let job = send(
        "POST",
        format!("{scope}/jobs"),
        Some(json!({"title": "Engineer"})),
    )
    .await;
    let job = job.json()["id"].as_str().unwrap().to_owned();
    jobs_testing::set_job_status(
        &app.pool,
        JobId::from_uuid(Uuid::parse_str(&job).unwrap()),
        JobStatus::Open,
        common::start_time(),
    )
    .await;

    let mut answers = Vec::new();
    let created = send(
        "POST",
        format!("{scope}/candidates"),
        Some(json!({"full_name": NAME, "email": EMAIL})),
    )
    .await;
    assert_eq!(created.status, 201, "{}", created.text);
    let candidate = created.json()["id"].as_str().unwrap().to_owned();
    let one = format!("{scope}/candidates/{candidate}");
    answers.push(created);
    answers.push(
        send(
            "POST",
            format!("{scope}/jobs/{job}/applications"),
            Some(json!({"candidate_id": candidate})),
        )
        .await,
    );
    // The key is the one that the needle expects.
    let key = testing::system_scalar(&app.pool, "SELECT search_key FROM candidates").await;
    assert_eq!(key, Some(format!("{FOLDED} {EMAIL}")));

    let board = send(
        "GET",
        format!("{scope}/jobs/{job}/pipeline?q=angstrom"),
        None,
    )
    .await;
    let stage = board.json()["stages"][0]["stage"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        board.text.contains("ngstr"),
        "the search found the candidate"
    );
    answers.push(board);
    for uri in [
        format!("{scope}/jobs/{job}/pipeline"),
        format!("{scope}/jobs/{job}/applications?stage_id={stage}&q=angstrom"),
        format!("{scope}/jobs/{job}/applications?stage_id={stage}"),
        format!("{scope}/candidates"),
        one.clone(),
    ] {
        answers.push(send("GET", uri, None).await);
    }
    answers.push(send("POST", format!("{one}/export"), None).await);
    answers.push(send("PATCH", one.clone(), Some(json!({"full_name": EDITED}))).await);
    let key = testing::system_scalar(&app.pool, "SELECT search_key FROM candidates").await;
    assert_eq!(key, Some(format!("{EDITED_FOLDED} {EMAIL}")));

    // A write that breaks a `CHECK` of `candidates`: PostgreSQL's `DETAIL` prints the row, the
    // stored key included.
    sqlx::query("ALTER TABLE candidates ADD CONSTRAINT probe_check CHECK (false) NOT VALID")
        .execute(&app.pool)
        .await
        .unwrap();
    let broken = send(
        "POST",
        format!("{scope}/candidates"),
        Some(json!({"full_name": NAME, "email": "second.probe@example.test"})),
    )
    .await;
    assert_eq!(broken.status, 500, "{}", broken.text);
    answers.push(broken);
    sqlx::query("ALTER TABLE candidates DROP CONSTRAINT probe_check")
        .execute(&app.pool)
        .await
        .unwrap();
    answers.push(
        send(
            "POST",
            format!("{one}/erasure"),
            Some(json!({"confirm": true})),
        )
        .await,
    );
    answers.push(send("GET", "/v1/audit-logs".to_owned(), None).await);

    for answer in &answers {
        assert!(
            answer.status.is_success() || answer.status == 500,
            "{}",
            answer.text
        );
        assert!(
            !answer.text.to_lowercase().contains(NEEDLE),
            "{}",
            answer.text
        );
    }
    let audit = testing::snapshot(&app.pool, "audit_logs").await;
    let audit = audit.join("\n");
    for action in [
        "candidate.created",
        "candidate.updated",
        "erasure.scheduled",
    ] {
        assert!(audit.contains(action), "no {action} entry: {audit}");
    }
    assert!(!audit.to_lowercase().contains(NEEDLE));
    let logs = logs.contents();
    assert!(!logs.is_empty());
    assert!(!logs.to_lowercase().contains(NEEDLE), "{logs}");
}
