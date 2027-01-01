//! An organization with an open job and the application routes, shared by the Fast Apply tests.

// Each test binary uses its own part of it.
#![allow(dead_code)]

use std::sync::Arc;

use ats_api::app::{AppState, AuthConfig, LayerConfig};
use ats_core::auth::OrgRole;
use ats_core::identity::RecordingCodeChannel;
use ats_core::storage::{ConfiguredStore, DEFAULT_MAX_OBJECT_BYTES, LocalFsObjectStore};
use ats_core::testing;
use axum::Router;
use axum::body::Body;
use axum::http::Request;
use serde_json::{Value, json};

use crate::common::{self, AuthApp, ORIGIN, PEER, TestResponse, call, from_peer, send};

pub const BOUNDARY: &str = "veytor-test-boundary";
pub const PDF: &[u8] = b"%PDF-1.7\n% resume\n";

pub struct Fixture {
    pub app: AuthApp,
    pub router: Router,
    pub channel: Arc<RecordingCodeChannel>,
    pub organization: ats_core::ids::OrganizationId,
    pub job: String,
    pub unit: String,
    pub owner: String,
    pub _files: tempfile::TempDir,
}

/// An organization with one open job that asks one knockout question.
pub struct Opened {
    pub organization: ats_core::ids::OrganizationId,
    pub unit: ats_core::ids::BusinessUnitId,
    pub owner: String,
    pub job: String,
}

pub async fn open_job(app: &AuthApp, slug: &str) -> Opened {
    let (organization, unit) = testing::create_organization(&app.pool, slug).await;
    let owner_id = testing::insert_user(
        &app.pool,
        organization,
        &format!("owner@{slug}.example.com"),
        OrgRole::Owner,
        None,
    )
    .await;
    let owner = common::session_for(&app.pool, organization, owner_id).await;
    let id = publish_job(app, unit, &owner).await;
    Opened {
        organization,
        unit,
        owner,
        job: id,
    }
}

/// An approved job of `unit`, and its ID.
pub async fn publish_job(
    app: &AuthApp,
    unit: ats_core::ids::BusinessUnitId,
    owner: &str,
) -> String {
    let jobs = format!("/v1/business-units/{unit}/jobs");
    let content = json!({
        "title": "Platform Engineer",
        "description": "Build and run the services.",
        "contract_type": "full_time",
        "location_subdivision_code": "US-TX",
        "location_city": "Austin",
        "salary_min_cents": 9_000_000,
        "salary_max_cents": 12_000_000,
        "salary_period": "year",
        "knockout_questions": [
            { "question": "Are you authorized to work?", "disqualifying_answer": "no" }
        ],
        "scorecard_template": { "attributes": [
            { "name": "Systems thinking", "description": "Designs for failure." }
        ] },
        "requirements_json": { "criteria": [
            { "name": "Rust", "description": "Production services.", "weight": 100, "must_have": true }
        ] },
    });
    let ok = |response: TestResponse| {
        assert!(response.status.is_success(), "{}", response.text);
        response.json()
    };
    let job = ok(call(&app.router, "POST", &jobs, owner, Some(content)).await);
    let id = job["id"].as_str().unwrap().to_owned();
    let pending = ok(call(
        &app.router,
        "POST",
        &format!("{jobs}/{id}/submit"),
        owner,
        None,
    )
    .await);
    ok(call(
        &app.router,
        "POST",
        &format!("{jobs}/{id}/approve"),
        owner,
        Some(json!({ "approval_id": pending["pending_approval"]["id"] })),
    )
    .await);
    id
}

pub async fn fixture() -> Fixture {
    fixture_with(ats_core::extensions::Extensions::community()).await
}

pub async fn fixture_with_network() -> Fixture {
    fixture_built(
        ats_core::extensions::Extensions::community(),
        |mut state| {
            state.spam_network_key = Some(
                ats_core::spam::network::NetworkKey::parse(testing::TEST_SPAM_NETWORK_KEY).unwrap(),
            );
            state
        },
    )
    .await
}

pub async fn fixture_with(extensions: ats_core::extensions::Extensions) -> Fixture {
    fixture_built(extensions, |state| state).await
}

pub async fn fixture_built(
    mut extensions: ats_core::extensions::Extensions,
    configure: impl FnOnce(AppState) -> AppState,
) -> Fixture {
    let app = AuthApp::new().await;
    let Opened {
        organization,
        unit,
        owner,
        job: id,
    } = open_job(&app, "acme").await;

    let files = tempfile::tempdir().unwrap();
    let store = Arc::new(LocalFsObjectStore::new(
        files.path().to_path_buf(),
        b"0123456789abcdef0123456789abcdef".to_vec().into(),
        DEFAULT_MAX_OBJECT_BYTES,
        app.clock.clone(),
    ));
    let channel = Arc::new(RecordingCodeChannel::new());
    extensions.code_channel = channel.clone();
    let mut state = AppState::new(app.pool.clone(), testing::digest_keys())
        .with_clock(app.clock.clone())
        .with_auth(AuthConfig {
            public_origin: Some(ORIGIN.to_owned()),
            ..AuthConfig::default()
        })
        .with_extensions(extensions)
        .with_storage(ConfiguredStore::Local(store));
    state.background = app.background.clone();
    let state = configure(state);
    let router = ats_api::app::router(state, LayerConfig::default());
    Fixture {
        app,
        router,
        channel,
        organization,
        unit: unit.to_string(),
        owner,
        job: id,
        _files: files,
    }
}

impl Fixture {
    /// The `application` part a person who read the current form would send.
    pub async fn input(&self) -> Value {
        input_for(&self.router, "acme", &self.job).await
    }

    pub fn request(&self, input: &Value, file: &[u8], peer: &str) -> Request<Body> {
        request_for("acme", &self.job, input, file, peer)
    }

    pub async fn apply_from(&self, input: &Value, file: &[u8], peer: &str) -> TestResponse {
        send(&self.router, self.request(input, file, peer)).await
    }

    pub async fn apply(&self, input: &Value) -> TestResponse {
        self.apply_from(input, PDF, PEER).await
    }

    /// The link token of the one queued confirmation email.
    pub async fn queued_token(&self) -> String {
        let mut tx = self.app.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
            .execute(&mut *tx)
            .await
            .unwrap();
        let (link, nonce): (uuid::Uuid, Vec<u8>) =
            sqlx::query_as("SELECT portal_link_id, token_nonce FROM confirmation_email_outbox")
                .fetch_one(&mut *tx)
                .await
                .unwrap();
        tx.commit().await.unwrap();
        testing::digest_keys()
            .confirmation_token(self.organization, link, &nonce)
            .expose()
            .to_owned()
    }

    pub async fn count(&self, table: &str) -> i64 {
        let mut tx = testing::tenant_tx(&self.app.pool, self.organization).await;
        let count = testing::count_rows(&mut tx, table).await;
        tx.commit().await.unwrap();
        count
    }
}

pub fn assert_field(response: &TestResponse, code: &str) {
    assert_eq!(response.status, 422, "{}", response.text);
    assert!(response.text.contains(code), "{}", response.text);
}

pub async fn input_for(router: &Router, slug: &str, job: &str) -> Value {
    let form = common::get(
        router,
        &format!("/v1/public/organizations/{slug}/jobs/{job}/application-form"),
    )
    .await
    .json();
    json!({
        "full_name": "Kate Applicant",
        "email": "kate@example.com",
        "locale": "en-US",
        "form_revision": form["form_revision"],
        "knockout_answers": [
            { "question_id": form["knockout_questions"][0]["id"], "answer": "yes" }
        ],
        "consents": [],
        "privacy_notice": {
            "version": form["privacy"]["privacy_notice"]["version"],
            "sha256": form["privacy"]["privacy_notice"]["sha256"],
        },
        "website": "",
    })
}

pub fn request_for(slug: &str, job: &str, input: &Value, file: &[u8], peer: &str) -> Request<Body> {
    let mut body = Vec::new();
    body.extend_from_slice(
        format!(
            "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"application\"\r\n\r\n{input}\r\n--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"resume\"; filename=\"cv.pdf\"\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(file);
    body.extend_from_slice(format!("\r\n--{BOUNDARY}--\r\n").as_bytes());
    let request = Request::post(format!(
        "/v1/public/organizations/{slug}/jobs/{job}/applications"
    ))
    .header("origin", ORIGIN)
    .header(
        "content-type",
        format!("multipart/form-data; boundary={BOUNDARY}"),
    )
    .body(Body::from(body))
    .unwrap();
    from_peer(request, peer)
}
