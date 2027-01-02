//! The Enterprise E2E server gives the fake AI provider to marked organizations only.
#![cfg(feature = "enterprise")]

#[path = "../examples/llm_stand_in/mod.rs"]
mod llm_stand_in;

use ats_api::app::{ApiConfig, PreparedApi};
use ats_core::auth::OrgRole;
use ats_core::testing::{self, TestDatabase};
use axum::body::Body;
use axum::http::Request;
use tower::ServiceExt;

const ORIGIN: &str = "https://ats.veytor.test";

fn config(database: &TestDatabase, extra: &[(&str, &str)]) -> ApiConfig {
    let mut config = ApiConfig::from_lookup(|name| {
        if let Some((_, value)) = extra.iter().find(|(key, _)| *key == name) {
            return Some((*value).to_owned());
        }
        Some(match name {
            "IDENTITY_DIGEST_KEY" => testing::TEST_IDENTITY_DIGEST_KEY.to_owned(),
            "PIPELINE_CURSOR_KEY" => testing::TEST_PIPELINE_CURSOR_KEY.to_owned(),
            "OFFER_LINK_KEY" => testing::TEST_OFFER_LINK_KEY.to_owned(),
            "SPAM_NETWORK_KEY" => testing::TEST_SPAM_NETWORK_KEY.to_owned(),
            "SCHEDULING_LINK_KEY" => testing::TEST_SCHEDULING_LINK_KEY.to_owned(),
            "TALENT_SEARCH_CURSOR_KEY" => testing::TEST_TALENT_SEARCH_CURSOR_KEY.to_owned(),
            "DATABASE_URL" => database.url(),
            "PUBLIC_ORIGIN" => ORIGIN.to_owned(),
            _ => return None,
        })
    })
    .unwrap();
    config.database = database.settings();
    config
}

/// A prepared Enterprise server serves the activated interviewer: a bad link is refused as a
/// link, not as a Community server refuses the feature.
#[tokio::test]
async fn the_enterprise_server_activates_its_interviewer() {
    let database = TestDatabase::create().await;
    let config = config(
        &database,
        &[(
            "INTERVIEW_LINK_KEY",
            "BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc",
        )],
    );
    let extensions = ats_ee::extensions_with_keys(&[], "").unwrap();
    let router = PreparedApi::prepare(&config)
        .await
        .unwrap()
        .with_extensions(extensions)
        .router();
    let request = Request::get("/v1/interview-room")
        .header("authorization", "Interview not-a-link")
        .extension(axum::extract::ConnectInfo(std::net::SocketAddr::from((
            [127, 0, 0, 1],
            40_000,
        ))))
        .body(Body::empty())
        .unwrap();
    let response = router.oneshot(request).await.unwrap();
    assert_eq!(response.status().as_u16(), 401);
}

#[tokio::test]
async fn only_a_marked_organization_gets_an_answer() {
    let database = TestDatabase::create().await;
    let config = config(&database, &[]);
    let directory = tempfile::tempdir().unwrap();
    let api = PreparedApi::prepare(&config).await.unwrap();
    let api = llm_stand_in::install(api, &config, directory.path()).unwrap();
    let router = api.router();
    let pool = ats_core::db::connect(&database.settings()).await.unwrap();

    let mut answers = Vec::new();
    for (name, marked) in [("marked", true), ("unmarked", false)] {
        let (organization, unit) = testing::create_organization(&pool, name).await;
        let owner = testing::insert_user(
            &pool,
            organization,
            &format!("{name}@example.test"),
            OrgRole::Owner,
            None,
        )
        .await;
        let now = jiff::Timestamp::now();
        let session = testing::insert_session(&pool, organization, owner, now)
            .await
            .cookie_value()
            .to_owned();
        let job = testing::pipeline::insert_job(&pool, organization, unit).await;
        // The marker appears after the server is built, as in the journey.
        if marked {
            std::fs::write(directory.path().join(format!("llm-{organization}")), "").unwrap();
        }
        let request = Request::post(format!("/v1/business-units/{unit}/jobs/{job}/architect"))
            .header("origin", ORIGIN)
            .header("content-type", "application/json")
            .header("cookie", format!("__Host-veytor_session={session}"))
            .body(Body::from(
                r#"{"brief":"A backend engineer who builds and runs our hiring services."}"#,
            ))
            .unwrap();
        let response = router.clone().oneshot(request).await.unwrap();
        let status = response.status().as_u16();
        let body = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap();
        answers.push((status, String::from_utf8_lossy(&body).into_owned()));
    }
    assert_eq!(answers[0].0, 200, "{}", answers[0].1);
    assert_eq!(answers[1].0, 409, "{}", answers[1].1);
    assert!(
        answers[1].1.contains("ai-not-configured"),
        "{}",
        answers[1].1
    );
}
