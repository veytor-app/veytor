//! The candidate's screening page read, `GET /v1/screening/current` (async screening spec §7.13,
//! ADR 0018 A9).

mod common;
#[path = "../../ats-core/tests/screening_support/mod.rs"]
mod screening_support;

use std::sync::Arc;
use std::time::Duration;

use ats_api::app::{AppState, AuthConfig, LayerConfig};
use ats_api::screening::ScreeningConfig;
use ats_core::ai::ManualClock;
use ats_core::auth::SessionSettings;
use ats_core::country_packs::Purpose;
use ats_core::ids::CandidateId;
use ats_core::messaging::ChannelKind;
use ats_core::privacy::consents::ConsentAction;
use ats_core::testing;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt as _;
use jiff::SignedDuration;
use serde_json::{Value, json};
use tower::ServiceExt as _;
use uuid::Uuid;

use common::{ORIGIN, from_peer, start_time};
use screening_support::{Fixture, PHONE, RecordingQueue};

const PATH: &str = "/v1/screening/current";

struct Answer {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    body: Value,
}

fn router(fixture: &Fixture, configured: bool) -> Router {
    let mut state = AppState::new(fixture.pool.clone(), testing::digest_keys())
        .with_auth(AuthConfig {
            public_origin: Some(ORIGIN.to_owned()),
            sessions: SessionSettings::default(),
            trusted_proxies: Vec::new(),
        })
        .with_clock(Arc::new(ManualClock::new(start_time())));
    state.screening = configured.then(|| ScreeningConfig {
        page_key: fixture.page_key.clone(),
        reply_days: 7,
        turn_debounce: Duration::ZERO,
        channels: Vec::new(),
    });
    ats_api::app::router(state, LayerConfig::default())
}

/// A request from `peer` with `authorization` as the whole header value.
async fn get(router: &Router, authorization: Option<&str>, peer: &str) -> Answer {
    let mut request = Request::get(PATH);
    if let Some(value) = authorization {
        request = request.header(header::AUTHORIZATION, value);
    }
    let request = from_peer(request.body(Body::empty()).unwrap(), peer);
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let mut body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    if let Some(map) = body.as_object_mut() {
        map.remove("trace_id");
    }
    Answer {
        status,
        headers,
        body,
    }
}

fn token(fixture: &Fixture, session: Uuid) -> String {
    format!(
        "Screening {}",
        fixture.page_key.page_token(session).expose()
    )
}

async fn read(fixture: &Fixture, router: &Router, session: Uuid) -> Answer {
    get(router, Some(&token(fixture, session)), "203.0.113.1").await
}

async fn world() -> (Fixture, Router) {
    let fixture = Fixture::new().await;
    fixture.whatsapp_account().await;
    let router = router(&fixture, true);
    (fixture, router)
}

/// Questions for the application's job, in a country whose pack screens over WhatsApp.
async fn whatsapp_job(fixture: &Fixture, application: Uuid) {
    fixture.questions_once(application).await;
    fixture
        .run("UPDATE jobs SET location_country_code = 'BR'")
        .await;
}

/// A WhatsApp session of a new application, and that application.
async fn session(fixture: &Fixture, email: &str) -> (Uuid, Uuid) {
    let application = fixture.application(email).await;
    whatsapp_job(fixture, application).await;
    let started = fixture
        .start(
            &RecordingQueue::default(),
            application,
            ChannelKind::Whatsapp,
            true,
        )
        .await
        .unwrap();
    (started.session, application)
}

async fn end(fixture: &Fixture, session: Uuid, status: &str, reason: Option<&str>) {
    let reason = reason.map_or("NULL".to_owned(), |reason| format!("'{reason}'"));
    fixture
        .run(&format!(
            "UPDATE messaging_sessions SET status = '{status}', end_reason = {reason},
                 ended_at = now() WHERE id = '{session}'"
        ))
        .await;
}

#[tokio::test]
async fn an_open_session_shows_its_notices_and_nothing_about_the_candidate() {
    let (fixture, router) = world().await;
    fixture
        .run("UPDATE business_units SET privacy_contact_email = 'privacy@acme.example'")
        .await;
    let (session, _) = session(&fixture, "zebulon@example.test").await;
    fixture
        .run("UPDATE candidates SET full_name = 'Zebulon Quartz'")
        .await;

    let answer = read(&fixture, &router, session).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.body);
    assert_eq!(answer.headers[header::CACHE_CONTROL], "no-store");
    let body = &answer.body;
    assert_eq!(body["channel"], "whatsapp");
    assert_eq!(body["locale"], "en-US");
    assert_eq!(body["open"], true);
    assert_eq!(body["ai_review"], "pending");
    assert_eq!(body["ai_review_refusal"], Value::Null);
    assert_eq!(body["privacy_contact_email"], "privacy@acme.example");
    assert!(
        body["privacy_portal_url"]
            .as_str()
            .unwrap()
            .starts_with(&format!("{ORIGIN}/privacy/"))
    );
    let kinds: Vec<&str> = body["notices"]
        .as_array()
        .unwrap()
        .iter()
        .map(|notice| notice["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["privacy", "ai_scoring", "interview_recording"]);
    for notice in body["notices"].as_array().unwrap() {
        let text = notice["text"].as_str().unwrap();
        assert!(notice["version"].as_u64().unwrap() >= 1);
        assert!(
            !text.is_empty() && !text.contains('{') && !text.contains('}'),
            "{text}"
        );
    }
    let members: Vec<&str> = body
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(members.len(), 11, "{members:?}");

    let serialized = body.to_string();
    let ids = fixture
        .text(
            "SELECT string_agg(concat_ws(' ', id, organization_id, business_unit_id, job_id,
                 application_id, candidate_id), ' ') FROM messaging_sessions",
        )
        .await;
    for private in ["Zebulon", "zebulon@", PHONE, "Why?", "A reason"]
        .into_iter()
        .chain(ids.split(' '))
    {
        assert!(!serialized.contains(private), "{private}");
    }
}

#[tokio::test]
async fn the_locale_and_the_recorded_choice_are_the_session_s() {
    let (fixture, router) = world().await;
    let application = fixture.application("a@example.test").await;
    whatsapp_job(&fixture, application).await;
    fixture.run("UPDATE candidates SET locale = 'pt-BR'").await;
    let session = fixture
        .start(
            &RecordingQueue::default(),
            application,
            ChannelKind::Whatsapp,
            true,
        )
        .await
        .unwrap()
        .session;
    for (ai_review, refusal) in [
        ("granted", None),
        ("declined", None),
        ("declined", Some("number_unverified")),
    ] {
        let stored = refusal.map_or("NULL".to_owned(), |refusal| format!("'{refusal}'"));
        fixture
            .run(&format!(
                "UPDATE messaging_sessions SET ai_review = '{ai_review}',
                     ai_review_refusal = {stored}"
            ))
            .await;
        let body = read(&fixture, &router, session).await.body;
        assert_eq!(body["locale"], "pt-BR");
        assert_eq!(body["ai_review"], ai_review);
        assert_eq!(body["ai_review_refusal"], json!(refusal));
    }
}

/// A candidate must be able to learn how to withdraw after the screening, and a disabled account
/// takes nothing away from that.
#[tokio::test]
async fn an_ended_session_stays_readable() {
    let (fixture, router) = world().await;
    let application = fixture.application("a@example.test").await;
    whatsapp_job(&fixture, application).await;
    for (status, reason) in [
        ("completed", None),
        ("opted_out", None),
        ("expired", Some("no_reply")),
        ("expired", Some("cancelled")),
        ("expired", Some("delivery_failed")),
    ] {
        let session = fixture
            .start(
                &RecordingQueue::default(),
                application,
                ChannelKind::Whatsapp,
                true,
            )
            .await
            .unwrap()
            .session;
        // A stop keeps the number from a new session.
        end(&fixture, session, status, reason).await;
        let answer = read(&fixture, &router, session).await;
        assert_eq!(answer.status, StatusCode::OK, "{status} {reason:?}");
        assert_eq!(answer.body["open"], false, "{status} {reason:?}");
    }
    fixture
        .run("UPDATE messaging_channel_accounts SET status = 'disabled'")
        .await;
    let session = fixture
        .uuid("SELECT id FROM messaging_sessions LIMIT 1")
        .await;
    assert_eq!(
        read(&fixture, &router, session).await.status,
        StatusCode::OK
    );
}

/// Every refusal is one body, so a link tells a stranger nothing.
#[tokio::test]
async fn every_refusal_is_the_same() {
    let (fixture, router) = world().await;
    let (open, application) = session(&fixture, "a@example.test").await;
    assert_eq!(read(&fixture, &router, open).await.status, StatusCode::OK);

    let good = token(&fixture, open);
    let other_key = ats_core::messaging::tokens::PageTokenKey::from_lookup(&|_| {
        Some("CQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQk=".to_owned())
    })
    .unwrap()
    .unwrap();
    let forged = format!("Screening {}", other_key.page_token(open).expose());
    let unknown = token(&fixture, Uuid::new_v4());
    let other_scheme = good.replacen("Screening", "Bearer", 1);
    let mut refusals = vec![
        get(&router, None, "203.0.113.2").await,
        get(&router, Some("Screening nonsense"), "203.0.113.2").await,
        get(&router, Some(&forged), "203.0.113.2").await,
        get(&router, Some(&unknown), "203.0.113.2").await,
        get(&router, Some(&other_scheme), "203.0.113.2").await,
        get(&unconfigured_router(&fixture), Some(&good), "203.0.113.2").await,
    ];

    fixture
        .run("UPDATE messaging_sessions SET recipient_unverified_at = now()")
        .await;
    refusals.push(read(&fixture, &router, open).await);
    fixture
        .run("UPDATE messaging_sessions SET recipient_unverified_at = NULL")
        .await;

    for reason in ["recipient_changed", "candidate_erased"] {
        let started = fixture
            .uuid("SELECT id FROM messaging_sessions WHERE ended_at IS NULL")
            .await;
        end(&fixture, started, "expired", Some(reason)).await;
        refusals.push(read(&fixture, &router, started).await);
        fixture
            .start(
                &RecordingQueue::default(),
                application,
                ChannelKind::Whatsapp,
                true,
            )
            .await
            .unwrap();
    }

    let anonymized = fixture
        .uuid("SELECT id FROM messaging_sessions WHERE ended_at IS NULL")
        .await;
    fixture
        .run(
            "UPDATE candidates SET anonymized_at = now(), full_name = NULL, email = NULL,
                 phone = NULL, phone_digest = NULL, tax_id_digest = NULL, linkedin_url = NULL,
                 privacy_notice_status = NULL",
        )
        .await;
    refusals.push(read(&fixture, &router, anonymized).await);

    let first = refusals[0].body.clone();
    assert_eq!(first["type"], "urn:talvoro:problem:invalid-token");
    for (index, refusal) in refusals.iter().enumerate() {
        assert_eq!(refusal.status, StatusCode::BAD_REQUEST, "{index}");
        assert_eq!(refusal.body, first, "{index}");
    }
}

/// The API without the page-token key.
fn unconfigured_router(fixture: &Fixture) -> Router {
    router(fixture, false)
}

#[tokio::test]
async fn a_read_writes_only_the_rate_counter() {
    let (fixture, router) = world().await;
    let (session, _) = session(&fixture, "a@example.test").await;
    let versions = "SELECT string_agg(v, ',' ORDER BY v) FROM (
        SELECT 's' || xmin::text AS v FROM messaging_sessions
        UNION ALL SELECT 'm' || xmin::text FROM messaging_messages
        UNION ALL SELECT 'c' || xmin::text FROM candidates
        UNION ALL SELECT 'a' || xmin::text FROM audit_logs
        UNION ALL SELECT 'j' || xmin::text FROM jobs
        UNION ALL SELECT 'u' || xmin::text FROM business_units) rows";
    let before = fixture.text(versions).await;
    assert_eq!(
        read(&fixture, &router, session).await.status,
        StatusCode::OK
    );
    assert_eq!(fixture.text(versions).await, before);
}

#[tokio::test]
async fn one_address_reads_sixty_times_a_minute() {
    let (fixture, router) = world().await;
    let (session, _) = session(&fixture, "a@example.test").await;
    let authorization = token(&fixture, session);
    for _ in 0..60 {
        let answer = get(&router, Some(&authorization), "203.0.113.3").await;
        assert_eq!(answer.status, StatusCode::OK);
    }
    let limited = get(&router, Some(&authorization), "203.0.113.3").await;
    assert_eq!(limited.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(limited.headers.contains_key(header::RETRY_AFTER));
    let other = get(&router, Some(&authorization), "203.0.113.4").await;
    assert_eq!(other.status, StatusCode::OK);
}

#[tokio::test]
async fn each_link_shows_its_own_organization() {
    let (mut fixture, router) = world().await;
    let (first, _) = session(&fixture, "a@example.test").await;
    let first_org = fixture.org;
    fixture
        .run("UPDATE organizations SET name = 'First Org'")
        .await;
    // Only the first organization's candidate has active AI consents.
    let candidate = fixture
        .uuid("SELECT candidate_id FROM messaging_sessions")
        .await;
    for purpose in [Purpose::AiScoring, Purpose::InterviewRecording] {
        testing::ai_feature::append_consent(
            &fixture.pool,
            fixture.org,
            fixture.unit,
            CandidateId::from_uuid(candidate),
            purpose,
            ConsentAction::Granted,
            100,
            Some(start_time() + SignedDuration::from_hours(24)),
            start_time(),
        )
        .await;
    }
    let (org, unit) = testing::create_organization(&fixture.pool, "screening-other").await;
    (fixture.org, fixture.unit) = (org, unit);
    fixture.user = ats_core::ids::UserId::new();
    fixture
        .run(
            "UPDATE organizations SET name = 'Second Org'
             WHERE id = talvoro_current_organization()",
        )
        .await;
    // An account's provider ID and app secret belong to one organization.
    fixture.whatsapp_account_of("101", "201", "cd").await;
    let (second, _) = session(&fixture, "b@example.test").await;

    fixture
        .run("UPDATE messaging_sessions SET ai_review = 'granted'")
        .await;
    fixture.org = first_org;
    fixture
        .run("UPDATE messaging_sessions SET ai_review = 'granted'")
        .await;

    let both = json!(["ai_scoring", "interview_recording"]);
    for (session, name, other, ended) in [
        (first, "First Org", "Second Org", json!([])),
        (second, "Second Org", "First Org", both),
    ] {
        let answer = read(&fixture, &router, session).await;
        assert_eq!(answer.status, StatusCode::OK);
        let body = answer.body.to_string();
        assert!(body.contains(name) && !body.contains(other), "{body}");
        assert_eq!(answer.body["ai_consents_ended"], ended, "{name}");
    }
}
