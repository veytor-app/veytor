//! "Send a new code" for a job that takes no applications: the answer of an unknown token, and
//! nothing stored, sent, or spent.

mod common;
#[path = "common/fast_apply.rs"]
mod support;

use ats_core::ids::BusinessUnitId;
use ats_core::testing;
use serde_json::{Value, json};

use common::{TestResponse, call, send};
use support::*;

/// The challenges, the number's issuing tokens, and the reserved sends.
async fn spent(f: &Fixture) -> (i64, Option<f64>, i64) {
    let mut tx = f.app.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM identity_challenges),
                (SELECT sum(issue_tokens)::float8 FROM identity_phone_budget),
                (SELECT count(*) FROM identity_send_quota
                 JOIN identity_deliveries USING (organization_id))",
    )
    .fetch_one(&mut *tx)
    .await
    .unwrap()
}

async fn new_code(f: &Fixture, token: &Value) -> TestResponse {
    let request = common::session_request(
        "POST",
        "/v1/public/organizations/acme/application-codes",
        None,
        Some(&json!({ "confirmation_token": token })),
    );
    let response = send(&f.router, request).await;
    f.app.background.idle().await;
    response
}

/// The status, the member names, and the length of the token.
fn shape(response: &TestResponse) -> (u16, Vec<String>, usize) {
    let body = response.json();
    let token = body["challenge_token"].as_str().unwrap().len();
    let members = body.as_object().unwrap().keys().cloned().collect();
    (response.status.as_u16(), members, token)
}

/// A phone submission whose first code was sent, and its confirmation token.
async fn applied(f: &Fixture) -> Value {
    let mut input = f.input().await;
    input.as_object_mut().unwrap().remove("email");
    input["phone"] = json!("+14155550123");
    let response = f.apply(&input).await;
    f.app.background.idle().await;
    assert_eq!(response.status, 202, "{}", response.text);
    assert_eq!(f.channel.sent().len(), 1);
    response.json()["confirmation_token"].clone()
}

async fn assert_no_new_code(f: &Fixture, token: &Value) {
    let before = spent(f).await;

    let known = new_code(f, token).await;
    let unknown = new_code(f, &json!("nobody")).await;

    assert_eq!(known.status, 202, "{}", known.text);
    assert_eq!(shape(&known), shape(&unknown));
    assert_eq!(f.channel.sent().len(), 1);
    assert_eq!(spent(f).await, before);
}

#[tokio::test]
async fn no_new_code_is_sent_for_a_job_that_closed() {
    let f = fixture().await;
    let token = applied(&f).await;
    let close = format!("/v1/business-units/{}/jobs/{}/close", f.unit, f.job);
    let closed = call(&f.router, "POST", &close, &f.owner, None).await;
    assert!(closed.status.is_success(), "{}", closed.text);

    assert_no_new_code(&f, &token).await;
}

#[tokio::test]
async fn no_new_code_is_sent_for_an_archived_unit() {
    let f = fixture().await;
    testing::create_business_unit(&f.app.pool, f.organization, "second").await;
    let token = applied(&f).await;
    let unit = BusinessUnitId::from_uuid(f.unit.parse().unwrap());
    testing::set_business_unit_state(&f.app.pool, unit, true, false).await;

    assert_no_new_code(&f, &token).await;

    testing::set_business_unit_state(&f.app.pool, unit, false, false).await;
    assert_eq!(new_code(&f, &token).await.status, 202);
    assert_eq!(f.channel.sent().len(), 2);
}
