//! The match settings save refuses a form that is out of date (resume matching spec §7.5).

use ats_core::testing;
use serde_json::{Value, json};

use super::{Org, TestResponse, settings};

async fn read(org: &Org) -> Value {
    let read = org.call("GET", "match-settings", None).await;
    assert_eq!(read.status, 200, "{}", read.text);
    read.json()
}

async fn save(org: &Org, overall: u8, expected: &Value) -> TestResponse {
    let mut body = settings(overall, 100 - overall, 0, Value::Null);
    body["expected_version"] = expected.clone();
    org.call("PUT", "match-settings", Some(body)).await
}

async fn runs(org: &Org) -> usize {
    testing::snapshot(&org.app.pool, "job_rescore_runs")
        .await
        .len()
}

fn assert_stale(response: &TestResponse) {
    assert_eq!(response.status, 409, "{}", response.text);
    assert_eq!(
        response.json()["type"],
        "urn:talvoro:problem:match-settings-changed"
    );
}

#[tokio::test]
async fn a_save_from_an_out_of_date_form_writes_nothing() {
    let org = Org::new("ms-stale-a").await;
    let version = read(&org).await["version"].clone();
    let first = save(&org, 60, &version).await;
    assert_eq!(first.status, 200, "{}", first.text);
    assert_eq!(first.json()["version"], version.as_i64().unwrap() + 1);
    let stored = read(&org).await;

    let mut body = settings(70, 30, 0, Value::Null);
    body["expected_version"] = version;
    body["candidate_explanation_visible"] = json!(true);
    assert_stale(&org.call("PUT", "match-settings", Some(body)).await);

    assert_eq!(read(&org).await, stored);
    assert_eq!(org.saves().await, 1);
    assert_eq!(runs(&org).await, 1);
}

#[tokio::test]
async fn a_resend_of_a_save_answers_again_and_starts_nothing() {
    let org = Org::new("ms-stale-b").await;
    let version = read(&org).await["version"].clone();
    let first = save(&org, 60, &version).await;
    let again = save(&org, 60, &version).await;
    assert_eq!(again.status, 200, "{}", again.text);
    assert_eq!(again.json(), first.json());
    assert_eq!(org.saves().await, 1);
    assert_eq!(runs(&org).await, 1);
}

#[tokio::test]
async fn one_of_two_saves_of_the_same_version_wins() {
    let org = Org::new("ms-stale-c").await;
    let version = read(&org).await["version"].clone();
    let (first, second) = tokio::join!(save(&org, 60, &version), save(&org, 70, &version));
    let (won, lost) = if first.status == 200 {
        (first, second)
    } else {
        (second, first)
    };
    assert_eq!(won.status, 200, "{}", won.text);
    assert_stale(&lost);
    assert_eq!(read(&org).await["weights"], won.json()["weights"]);
    assert_eq!(runs(&org).await, 1);
}

#[tokio::test]
async fn a_save_without_a_version_replaces_what_is_stored() {
    let org = Org::new("ms-stale-d").await;
    let version = read(&org).await["version"].clone();
    assert_eq!(save(&org, 60, &version).await.status, 200);
    let null = save(&org, 70, &Value::Null).await;
    assert_eq!(null.status, 200, "{}", null.text);
    let body = settings(80, 20, 0, Value::Null);
    let left_out = org.call("PUT", "match-settings", Some(body)).await;
    assert_eq!(left_out.status, 200, "{}", left_out.text);
    assert_eq!(left_out.json()["version"], version.as_i64().unwrap() + 3);
}

#[tokio::test]
async fn candidate_visibility_alone_does_not_move_the_version() {
    let org = Org::new("ms-stale-e").await;
    let version = read(&org).await["version"].clone();
    assert_eq!(save(&org, 60, &version).await.status, 200);
    // The settings equal the stored ones, so the old version is no reason to refuse.
    let mut body = settings(60, 40, 0, Value::Null);
    body["expected_version"] = version.clone();
    body["candidate_explanation_visible"] = json!(true);
    let saved = org.call("PUT", "match-settings", Some(body)).await;
    assert_eq!(saved.status, 200, "{}", saved.text);
    assert_eq!(saved.json()["version"], version.as_i64().unwrap() + 1);
    assert_eq!(saved.json()["candidate_explanation_visible"], true);
}

#[tokio::test]
async fn a_version_below_one_is_refused() {
    let org = Org::new("ms-stale-f").await;
    let refused = save(&org, 60, &json!(0)).await;
    assert_eq!(refused.status, 422, "{}", refused.text);
    assert_eq!(org.saves().await, 0);
}

#[tokio::test]
async fn a_caller_who_may_not_change_the_job_is_forbidden_whatever_the_version() {
    let org = Org::new("ms-stale-g").await;
    let interviewer = org.interviewer().await;
    let version = read(&org).await["version"].clone();
    assert_eq!(save(&org, 60, &version).await.status, 200);
    let uri = format!(
        "/v1/business-units/{}/jobs/{}/match-settings",
        org.unit, org.job
    );
    let mut body = settings(70, 30, 0, Value::Null);
    body["expected_version"] = version;
    let refused = super::common::call(&org.app.router, "PUT", &uri, &interviewer, Some(body)).await;
    assert_eq!(refused.status, 403, "{}", refused.text);
}
