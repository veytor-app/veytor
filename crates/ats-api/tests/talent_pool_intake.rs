//! The two public routes of the talent pool intake (career-builder-v2 §5.4): a submission without
//! a job, offered exactly where the published site shows the button.

mod common;
#[path = "common/fast_apply.rs"]
mod fast_apply;

use axum::body::Body;
use axum::http::Request;
use serde_json::{Value, json};
use uuid::Uuid;

use common::{ORIGIN, PEER, TestResponse, from_peer, send};
use fast_apply::{BOUNDARY, Fixture, PDF, fixture};

const SITE: &str = "acme-careers";

fn document(with_button: bool) -> Value {
    let mut blocks = vec![json!({
        "type": "hero", "headline": "Join us", "subheadline": "", "cta_label": "Roles",
    })];
    if with_button {
        blocks.push(json!({
            "type": "talent_pool_cta", "headline": "Stay in touch",
            "description": "Leave your resume.", "button_label": "Join",
        }));
    }
    json!({
        "version": 1,
        "theme": {
            "theme_mode": "light",
            "brand_primary_color": "#1F6FEB",
            "font_pair": "veytor",
            "logo_url": null,
        },
        "blocks": blocks,
    })
}

async fn execute(f: &Fixture, sql: &str) {
    let mut tx = f.app.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(sql).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
}

async fn scalar(f: &Fixture, sql: &str) -> i64 {
    let mut tx = f.app.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    let found = sqlx::query_scalar(sql).fetch_one(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    found
}

/// The fixture's unit with a published site. The block is stored directly: the validator still
/// refuses it.
async fn site(with_button: bool) -> Fixture {
    let f = fixture().await;
    execute(
        &f,
        &format!(
            "UPDATE business_units SET career_site_slug = '{SITE}' WHERE id = '{}'",
            f.unit
        ),
    )
    .await;
    execute(
        &f,
        &format!(
            "INSERT INTO career_site_revisions (id, organization_id, business_unit_id, status,
                 language, career_site_schema_json, created_by, published_at, created_at)
             SELECT gen_random_uuid(), organization_id, '{}', 'published', 'en-US', '{}', id,
                 now(), now()
             FROM users WHERE organization_id = '{}' LIMIT 1",
            f.unit,
            document(with_button),
            f.organization
        ),
    )
    .await;
    f
}

fn form_uri(slug: &str, site: &str) -> String {
    format!("/v1/public/organizations/{slug}/career-sites/{site}/talent-pool-form")
}

async fn form(f: &Fixture, slug: &str, site: &str) -> TestResponse {
    common::get(&f.router, &form_uri(slug, site)).await
}

/// The `application` part a person who read the current form would send.
async fn input(f: &Fixture) -> Value {
    let form = form(f, "acme", SITE).await;
    assert_eq!(form.status, 200, "{}", form.text);
    let form = form.json();
    let consents: Vec<Value> = form["privacy"]["purposes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|purpose| purpose["purpose"] == "talent_pool")
        .map(|purpose| {
            json!({
                "purpose": "talent_pool",
                "notice_version": purpose["notice"]["version"],
                "notice_sha256": purpose["notice"]["sha256"],
            })
        })
        .collect();
    json!({
        "full_name": "Ada Lovelace",
        "email": "ada@example.com",
        "locale": "en-US",
        "form_revision": form["form_revision"],
        "consents": consents,
        "privacy_notice": {
            "version": form["privacy"]["privacy_notice"]["version"],
            "sha256": form["privacy"]["privacy_notice"]["sha256"],
        },
        "website": "",
    })
}

fn request(slug: &str, site: &str, input: &Value, peer: &str) -> Request<Body> {
    let mut body = Vec::new();
    body.extend_from_slice(
        format!(
            "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"application\"\r\n\
             Content-Type: application/json\r\n\r\n{input}\r\n--{BOUNDARY}\r\n\
             Content-Disposition: form-data; name=\"resume\"; filename=\"cv.pdf\"\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(PDF);
    body.extend_from_slice(format!("\r\n--{BOUNDARY}--\r\n").as_bytes());
    from_peer(
        Request::builder()
            .method("POST")
            .uri(format!(
                "/v1/public/organizations/{slug}/career-sites/{site}/talent-pool-submissions"
            ))
            .header("origin", ORIGIN)
            .header(
                "content-type",
                format!("multipart/form-data; boundary={BOUNDARY}"),
            )
            .body(Body::from(body))
            .unwrap(),
        peer,
    )
}

async fn submit(f: &Fixture, input: &Value) -> TestResponse {
    send(&f.router, request("acme", SITE, input, PEER)).await
}

async fn portal(
    f: &Fixture,
    method: &str,
    path: &str,
    cookie: Option<&str>,
    body: Option<Value>,
) -> TestResponse {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header("origin", ORIGIN);
    if let Some(cookie) = cookie {
        request = request.header("cookie", cookie);
    }
    let request = match body {
        Some(body) => request
            .header("content-type", "application/json")
            .body(Body::from(body.to_string())),
        None => request.body(Body::empty()),
    }
    .unwrap();
    send(&f.router, from_peer(request, PEER)).await
}

#[tokio::test]
async fn the_form_offers_both_purposes_and_the_notices() {
    let f = site(true).await;
    let response = form(&f, "acme", SITE).await;

    assert_eq!(response.status, 200, "{}", response.text);
    assert_eq!(response.headers["cache-control"], "no-store");
    let body = response.json();
    let mut purposes: Vec<&str> = body["privacy"]["purposes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|purpose| purpose["purpose"].as_str().unwrap())
        .collect();
    purposes.sort_unstable();
    assert_eq!(purposes, ["ai_scoring", "talent_pool"]);
    assert!(body["form_revision"].is_string());
    assert!(body.get("job").is_none() && body.get("knockout_questions").is_none());
}

#[tokio::test]
async fn a_submission_is_stored_without_a_job_and_confirmed_into_the_talent_pool() {
    let f = site(true).await;
    let response = submit(&f, &input(&f).await).await;

    assert_eq!(response.status, 202, "{}", response.text);
    assert_eq!(response.json()["confirmation_token"], Value::Null);
    assert_eq!(
        scalar(
            &f,
            "SELECT count(*) FROM application_submissions WHERE job_id IS NULL"
        )
        .await,
        1
    );
    assert_eq!(f.count("confirmation_email_outbox").await, 1);
    assert_eq!(f.count("upload_orphans").await, 0);
    assert_eq!(f.count("candidates").await, 0);

    let opened = portal(
        &f,
        "POST",
        "/v1/portal/application-confirmations",
        None,
        Some(json!({ "token": f.queued_token().await })),
    )
    .await;
    assert_eq!(opened.status, 200, "{}", opened.text);
    let cookie = opened.headers["set-cookie"].to_str().unwrap();
    let cookie = cookie.split(';').next().unwrap().to_owned();
    let submissions = "/v1/portal/application-submissions";
    let listed = portal(&f, "GET", submissions, Some(&cookie), None)
        .await
        .json();
    let id: Uuid = listed["items"][0]["id"].as_str().unwrap().parse().unwrap();
    let confirmation = format!("{submissions}/{id}/confirmation");
    let confirmed = portal(&f, "POST", &confirmation, Some(&cookie), None).await;

    assert_eq!(confirmed.status, 200, "{}", confirmed.text);
    assert_eq!(f.count("candidates").await, 1);
    assert_eq!(f.count("applications").await, 0);
    assert_eq!(
        scalar(
            &f,
            "SELECT count(*) FROM privacy_consents WHERE purpose = 'talent_pool'"
        )
        .await,
        1
    );
}

#[tokio::test]
async fn a_refused_submission_stores_nothing() {
    let f = site(true).await;
    let valid = input(&f).await;
    let with = |member: &str, value: Value| {
        let mut input = valid.clone();
        input[member] = value;
        input
    };

    let without_consent = submit(&f, &with("consents", json!([]))).await;
    assert_eq!(without_consent.status, 422, "{}", without_consent.text);
    assert_eq!(without_consent.json()["errors"][0]["pointer"], "/consents");

    let without_email = submit(&f, &with("email", json!(" "))).await;
    assert_eq!(without_email.status, 422, "{}", without_email.text);
    assert_eq!(without_email.json()["errors"][0]["pointer"], "/email");

    // A phone never stands in for the email.
    let mut by_phone = with("phone", json!("+14155550123"));
    by_phone.as_object_mut().unwrap().remove("email");
    let by_phone = submit(&f, &by_phone).await;
    assert_eq!(by_phone.status, 422, "{}", by_phone.text);

    for member in ["knockout_answers", "tax_id", "referral_code", "utm_source"] {
        let refused = submit(&f, &with(member, json!([]))).await;
        assert_eq!(refused.status, 422, "{member}: {}", refused.text);
    }

    let stale = submit(
        &f,
        &with(
            "privacy_notice",
            json!({ "version": 999, "sha256": valid["privacy_notice"]["sha256"] }),
        ),
    )
    .await;
    assert_eq!(stale.status, 409, "{}", stale.text);
    let changed = submit(&f, &with("form_revision", json!("0".repeat(64)))).await;
    assert_eq!(changed.status, 409, "{}", changed.text);

    let honeypot = submit(&f, &with("website", json!("https://spam.example"))).await;
    assert_eq!(honeypot.status, 202, "{}", honeypot.text);

    assert_eq!(f.count("application_submissions").await, 0);
    assert_eq!(f.count("confirmation_email_outbox").await, 0);
}

#[tokio::test]
async fn the_form_and_the_submission_exist_only_where_the_button_does() {
    let without_button = site(false).await;
    let f = site(true).await;
    let valid = input(&f).await;
    ats_core::testing::create_organization(&f.app.pool, "globex").await;

    let mut answers = vec![
        form(&without_button, "acme", SITE).await,
        form(&f, "nobody", SITE).await,
        form(&f, "globex", SITE).await,
        form(&f, "acme", "unknown-site").await,
        send(&without_button.router, request("acme", SITE, &valid, PEER)).await,
        send(&f.router, request("globex", SITE, &valid, PEER)).await,
        send(&f.router, request("acme", "unknown-site", &valid, PEER)).await,
    ];
    execute(
        &f,
        &format!(
            "UPDATE business_units SET archived_at = now() WHERE id = '{}'",
            f.unit
        ),
    )
    .await;
    answers.push(form(&f, "acme", SITE).await);
    answers.push(submit(&f, &valid).await);

    let bodies: Vec<Value> = answers
        .iter()
        .map(|answer| {
            assert_eq!(answer.status, 404, "{}", answer.text);
            let mut body = answer.json();
            let body_object = body.as_object_mut().unwrap();
            body_object.remove("instance");
            body_object.remove("trace_id");
            body
        })
        .collect();
    assert!(
        bodies.windows(2).all(|pair| pair[0] == pair[1]),
        "{bodies:?}"
    );
    assert_eq!(f.count("application_submissions").await, 0);
    assert_eq!(without_button.count("application_submissions").await, 0);
}

#[tokio::test]
async fn a_submission_over_the_limit_is_dropped_with_the_same_answer_and_audited() {
    let f = site(true).await;
    let valid = input(&f).await;

    for _ in 0..6 {
        let response = submit(&f, &valid).await;
        assert_eq!(response.status, 202, "{}", response.text);
    }

    assert_eq!(f.count("application_submissions").await, 5);
    assert_eq!(
        scalar(
            &f,
            "SELECT count(*) FROM audit_logs
             WHERE action = 'talent_pool.submission_dropped' AND details ->> 'reason' = 'limit'"
        )
        .await,
        1
    );
    assert_eq!(f.count("job_intake_drops").await, 0);
}
