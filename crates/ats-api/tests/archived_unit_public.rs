//! An archived business unit is offline to the public: its jobs, feed entries, application
//! forms, and career site answer as if they did not exist, and it takes no application.

mod common;
#[path = "common/fast_apply.rs"]
mod support;

use ats_core::ai::Clock;
use ats_core::ids::{BusinessUnitId, CandidateId};
use ats_core::testing;
use serde_json::{Value, json};

use common::portal::{create_candidate, insert_portal_session, portal_request};
use common::{PEER, TestResponse, call};
use support::*;

const ORGANIZATION: &str = "/v1/public/organizations/acme";
const UNKNOWN_JOB: &str = "01920000-0000-7000-8000-000000000000";

struct Unit {
    id: String,
    job: String,
    site: &'static str,
}

/// The fixture's unit `a` and a second unit `b`, each with one open job and a published site.
async fn two_units() -> (Fixture, Unit, Unit) {
    let f = fixture().await;
    let unit = json!({ "name": "Second", "country_code": "US" });
    let second = staff(&f, "POST", "/v1/business-units", Some(unit)).await;
    let second = BusinessUnitId::from_uuid(second["id"].as_str().unwrap().parse().unwrap());
    let job = publish_job(&f.app, second, &f.owner).await;
    let a = Unit {
        id: f.unit.clone(),
        job: f.job.clone(),
        site: "site-a",
    };
    let b = Unit {
        id: second.to_string(),
        job,
        site: "site-b",
    };
    for unit in [&a, &b] {
        publish_site(&f, unit).await;
    }
    (f, a, b)
}

async fn staff(f: &Fixture, method: &str, uri: &str, body: Option<Value>) -> Value {
    let response = call(&f.router, method, uri, &f.owner, body).await;
    assert!(response.status.is_success(), "{uri}: {}", response.text);
    response.json()
}

async fn publish_site(f: &Fixture, unit: &Unit) {
    let root = format!("/v1/business-units/{}/career-site", unit.id);
    let slug = json!({ "career_site_slug": unit.site });
    staff(f, "PATCH", &root, Some(slug)).await;
    let body = json!({ "language": "en-US", "document": {
        "version": 1,
        "theme": {
            "theme_mode": "light",
            "brand_primary_color": "#1F6FEB",
            "font_pair": "veytor",
            "logo_url": null,
        },
        "blocks": [
            { "type": "hero", "headline": "Join us", "subheadline": "", "cta_label": "Roles" },
            { "type": "open_roles_board", "title": "Open roles",
              "filters": { "country": true, "department": true } },
        ],
    } });
    let revision = staff(f, "POST", &format!("{root}/revisions"), Some(body)).await;
    let publish = format!(
        "{root}/revisions/{}/publish",
        revision["id"].as_str().unwrap()
    );
    let expected = json!({ "expected_published_revision_id": null });
    staff(f, "POST", &publish, Some(expected)).await;
}

async fn set_archived(f: &Fixture, unit: &Unit, archived: bool) {
    let operation = if archived { "archive" } else { "unarchive" };
    let uri = format!("/v1/business-units/{}/{operation}", unit.id);
    staff(f, "POST", &uri, None).await;
}

async fn public(f: &Fixture, path: &str) -> TestResponse {
    common::get(&f.router, &format!("{ORGANIZATION}{path}")).await
}

/// The status and the body but its trace ID.
fn shape(response: &TestResponse) -> (u16, Value) {
    let mut body = response.json();
    if let Some(fields) = body.as_object_mut() {
        fields.remove("trace_id");
    }
    (response.status.as_u16(), body)
}

/// Every public read that names `unit` or its job, as (path, whether it answers).
async fn reads(f: &Fixture, unit: &Unit) -> Vec<(String, bool)> {
    let mut reads = Vec::new();
    for path in [
        format!("/jobs/{}", unit.job),
        format!("/jobs/{}/application-form", unit.job),
        format!("/jobs?career_site={}", unit.site),
        format!("/feeds/jobs.xml?career_site={}", unit.site),
        format!("/career-sites/{}", unit.site),
    ] {
        let status = public(f, &path).await.status;
        assert!(status == 200 || status == 404, "{path}: {status}");
        reads.push((path, status == 200));
    }
    let list = public(f, "/jobs").await.text;
    reads.push(("list".to_owned(), list.contains(&unit.job)));
    let feed = public(f, "/feeds/jobs.xml").await.text;
    reads.push(("feed".to_owned(), feed.contains(&unit.job)));
    let sites = public(f, "/career-sites").await.text;
    reads.push(("sites".to_owned(), sites.contains(unit.site)));
    reads
}

async fn assert_online(f: &Fixture, unit: &Unit, online: bool) {
    for (read, answers) in reads(f, unit).await {
        assert_eq!(answers, online, "{}: {read}", unit.site);
    }
}

#[tokio::test]
async fn archiving_a_unit_takes_its_public_pages_offline_until_it_is_unarchived() {
    let (f, a, b) = two_units().await;
    assert_online(&f, &a, true).await;

    set_archived(&f, &a, true).await;

    assert_online(&f, &a, false).await;
    assert_online(&f, &b, true).await;
    for suffix in ["", "/application-form"] {
        let archived = public(&f, &format!("/jobs/{}{suffix}", a.job)).await;
        let unknown = public(&f, &format!("/jobs/{UNKNOWN_JOB}{suffix}")).await;
        assert_eq!(shape(&archived), shape(&unknown), "{suffix}");
    }

    set_archived(&f, &a, false).await;

    assert_online(&f, &a, true).await;
    let applied = f.apply(&f.input().await).await;
    assert_eq!(applied.status, 202, "{}", applied.text);
}

#[tokio::test]
async fn an_organization_whose_only_open_jobs_are_archived_answers_as_one_without() {
    let f = fixture().await;
    testing::create_business_unit(&f.app.pool, f.organization, "second").await;
    let a = Unit {
        id: f.unit.clone(),
        job: f.job.clone(),
        site: "site-a",
    };
    set_archived(&f, &a, true).await;

    for path in ["/jobs", "/feeds/jobs.xml"] {
        let archived = public(&f, path).await;
        let none = common::get(&f.router, &format!("/v1/public/organizations/nobody{path}")).await;
        assert_eq!(archived.status, 404, "{path}: {}", archived.text);
        assert_eq!(shape(&archived), shape(&none), "{path}");
    }
}

#[tokio::test]
async fn an_application_for_a_form_read_before_the_archive_stores_nothing() {
    let f = fixture().await;
    testing::create_business_unit(&f.app.pool, f.organization, "second").await;
    let input = f.input().await;
    // Intake shares the job's row in its final transaction, after the form was read and the
    // file stored: the unit is archived while it waits there.
    let mut holder = f.app.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *holder)
        .await
        .unwrap();
    sqlx::query("SELECT id FROM jobs FOR UPDATE")
        .fetch_all(&mut *holder)
        .await
        .unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *holder)
        .await
        .unwrap();
    let waiting = {
        let (router, request) = (f.router.clone(), f.request(&input, PDF, PEER));
        tokio::spawn(async move { common::send(&router, request).await })
    };
    testing::until_waiters_on(&f.app.pool, pid, 1).await;
    testing::set_business_unit_state(
        &f.app.pool,
        BusinessUnitId::from_uuid(f.unit.parse().unwrap()),
        true,
        false,
    )
    .await;
    holder.commit().await.unwrap();

    let refused = waiting.await.unwrap();

    assert_eq!(refused.status, 404, "{}", refused.text);
    for table in ["application_submissions", "upload_orphans"] {
        assert_eq!(f.count(table).await, 0, "{table}");
    }
    assert_eq!(f.count("object_deletions").await, 1);
}

/// The refusal names neither the archive nor a status.
fn assert_closed(response: &TestResponse) {
    assert_eq!(response.status, 409, "{}", response.text);
    let body = response.json();
    assert!(
        body["type"]
            .as_str()
            .unwrap()
            .ends_with("job-state-conflict"),
        "{body}"
    );
    let detail = body["detail"].as_str().unwrap();
    assert!(
        !detail.contains("archiv") && !detail.contains("open"),
        "{detail}"
    );
}

#[tokio::test]
async fn a_code_entered_after_the_archive_answers_a_closed_job() {
    let f = fixture().await;
    testing::create_business_unit(&f.app.pool, f.organization, "second").await;
    let mut input = f.input().await;
    input.as_object_mut().unwrap().remove("email");
    input["phone"] = json!("+14155550123");
    let applied = f.apply(&input).await;
    f.app.background.idle().await;
    assert_eq!(applied.status, 202, "{}", applied.text);
    let code = match &f.channel.sent()[0].message {
        ats_core::identity::CodeMessage::Code { code, .. } => code.clone(),
        other => panic!("unexpected message {other:?}"),
    };
    testing::set_business_unit_state(
        &f.app.pool,
        BusinessUnitId::from_uuid(f.unit.parse().unwrap()),
        true,
        false,
    )
    .await;
    let proof = json!({ "challenge_token": applied.json()["challenge_token"], "code": code });

    let refused = common::send(
        &f.router,
        common::from_peer(
            axum::http::Request::post("/v1/portal/codes/verify")
                .header("origin", common::ORIGIN)
                .header("content-type", "application/json")
                .body(axum::body::Body::from(proof.to_string()))
                .unwrap(),
            PEER,
        ),
    )
    .await;

    assert_closed(&refused);
    assert_eq!(f.count("candidates").await, 0);
}

/// The one submission waiting under the email that `cookie` proves, and its confirmation path.
async fn confirmation_path(f: &Fixture, cookie: &str) -> String {
    let submissions = "/v1/portal/application-submissions";
    let listed = portal(f, "GET", submissions, cookie).await;
    assert_eq!(listed.status, 200, "{}", listed.text);
    let id = listed.json()["items"][0]["id"].as_str().unwrap().to_owned();
    format!("{submissions}/{id}/confirmation")
}

async fn portal(f: &Fixture, method: &str, path: &str, cookie: &str) -> TestResponse {
    let mut request = portal_request(method, path, None, None, PEER);
    request
        .headers_mut()
        .insert("cookie", cookie.parse().unwrap());
    common::send(&f.router, request).await
}

/// The cookie of the confirmation session that the emailed link opens.
async fn open_email_link(f: &Fixture) -> String {
    let token = json!({ "token": f.queued_token().await });
    let request = portal_request(
        "POST",
        "/v1/portal/application-confirmations",
        None,
        Some(&token),
        PEER,
    );
    let opened = common::send(&f.router, request).await;
    assert_eq!(opened.status, 200, "{}", opened.text);
    opened.set_cookie().split(';').next().unwrap().to_owned()
}

#[tokio::test]
async fn an_email_link_confirmation_after_the_archive_answers_a_closed_job() {
    let (f, a, _) = two_units().await;
    assert_eq!(f.apply(&f.input().await).await.status, 202);
    let cookie = open_email_link(&f).await;
    let confirmation = confirmation_path(&f, &cookie).await;
    set_archived(&f, &a, true).await;

    let refused = portal(&f, "POST", &confirmation, &cookie).await;

    assert_closed(&refused);
    assert_eq!(f.count("candidates").await, 0);
    assert_eq!(f.count("applications").await, 0);
}

#[tokio::test]
async fn a_portal_session_confirmation_after_the_archive_answers_a_closed_job() {
    let (f, a, _) = two_units().await;
    let unit = BusinessUnitId::from_uuid(a.id.parse().unwrap());
    let holder = json!({ "full_name": "Kate Applicant", "email": "kate@example.com" });
    let created = create_candidate(&f.app, &f.owner, unit, holder).await;
    assert_eq!(created.status, 201, "{}", created.text);
    let candidate = CandidateId::from_uuid(created.json()["id"].as_str().unwrap().parse().unwrap());
    assert_eq!(f.apply(&f.input().await).await.status, 202);
    let (_, token) = insert_portal_session(
        &f.app.pool,
        f.organization,
        unit,
        candidate,
        "evidence@example.com",
        f.app.clock.now(),
    )
    .await;
    let cookie = format!("{}={}", common::portal::PORTAL_COOKIE, token.cookie_value());
    let confirmation = confirmation_path(&f, &cookie).await;
    set_archived(&f, &a, true).await;

    let refused = portal(&f, "POST", &confirmation, &cookie).await;

    assert_closed(&refused);
    assert_eq!(f.count("candidates").await, 1);
    assert_eq!(f.count("applications").await, 0);
}

#[tokio::test]
async fn an_application_is_confirmed_again_once_its_unit_is_unarchived() {
    let (f, a, _) = two_units().await;
    set_archived(&f, &a, true).await;
    set_archived(&f, &a, false).await;
    assert_eq!(f.apply(&f.input().await).await.status, 202);
    let cookie = open_email_link(&f).await;
    let confirmation = confirmation_path(&f, &cookie).await;

    let confirmed = portal(&f, "POST", &confirmation, &cookie).await;

    assert_eq!(confirmed.status, 200, "{}", confirmed.text);
    assert_eq!(f.count("candidates").await, 1);
    assert_eq!(f.count("applications").await, 1);
}
