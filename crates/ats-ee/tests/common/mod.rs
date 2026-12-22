//! What the Enterprise integration tests share: an Enterprise app over a throwaway database with
//! one organization, its owner signed in, and JSON requests with the public `Origin`.
#![allow(dead_code)]

use std::sync::Arc;
use std::time::Duration;

use ats_ee::compliance::EnterpriseExporter;

use ats_api::app::{AppState, AuthConfig, LayerConfig, router};
use ats_api::background::BackgroundTasks;
use ats_core::ai::ManualClock;
use ats_core::auth::OrgRole;
use ats_core::email::RecordingEmailSender;
use ats_core::ids::{BusinessUnitId, OrganizationId, UserId};
use ats_core::testing::{self, TestDatabase};
use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Request};
use http_body_util::BodyExt;
use serde_json::Value;
use sqlx::PgPool;
use tower::ServiceExt;

pub const ORIGIN: &str = "https://ats.veytor.test";

pub fn now() -> jiff::Timestamp {
    "2026-12-01T10:00:00Z".parse().unwrap()
}

/// The response of one request: its status, its body as text, and the body parsed as JSON
/// (`Null` when it is not JSON).
pub struct Response {
    pub status: u16,
    pub headers: HeaderMap,
    pub text: String,
    pub json: Value,
}

/// The Enterprise app with organization `acme`: its first unit, and its owner signed in.
pub struct EnterpriseApp {
    pub router: Router,
    pub pool: PgPool,
    pub email: Arc<RecordingEmailSender>,
    pub background: BackgroundTasks,
    pub clock: Arc<ManualClock>,
    pub organization: OrganizationId,
    pub unit: BusinessUnitId,
    pub owner: UserId,
    pub owner_session: String,
    _db: TestDatabase,
    export_directory: tempfile::TempDir,
}

impl EnterpriseApp {
    pub async fn new() -> Self {
        Self::with_max_connections(ats_core::config::DatabaseSettings::DEFAULT_MAX_CONNECTIONS)
            .await
    }

    pub async fn with_max_connections(max_connections: u32) -> Self {
        let db = TestDatabase::create().await;
        let mut settings = db.settings();
        settings.max_connections = max_connections;
        let pool = ats_core::db::connect(&settings).await.unwrap();
        ats_core::db::migrate(&pool).await.unwrap();
        let (organization, unit) = testing::create_organization(&pool, "acme").await;
        let owner = testing::insert_user(
            &pool,
            organization,
            "owner@example.com",
            OrgRole::Owner,
            None,
        )
        .await;
        let owner_session = testing::insert_session(&pool, organization, owner, now())
            .await
            .cookie_value()
            .to_owned();
        let email = Arc::new(RecordingEmailSender::new());
        let clock = Arc::new(ManualClock::new(now()));
        let export_directory = tempfile::tempdir().unwrap();
        let extensions =
            Self::export_extensions(&export_directory, 64 * 1024 * 1024, Duration::from_secs(60));
        let (router, background) = Self::configured_router(&pool, &email, &clock, extensions);
        Self {
            router,
            background,
            pool,
            email,
            clock,
            organization,
            unit,
            owner,
            owner_session,
            _db: db,
            export_directory,
        }
    }

    pub fn exporter(&self) -> EnterpriseExporter {
        EnterpriseExporter::new(
            self.export_directory.path().to_path_buf(),
            64 * 1024 * 1024,
            Duration::from_secs(60),
        )
    }

    pub fn set_export_limits(&mut self, bytes: u64, deadline: Duration) {
        self.set_extensions(Self::export_extensions(
            &self.export_directory,
            bytes,
            deadline,
        ));
    }

    fn export_extensions(
        directory: &tempfile::TempDir,
        bytes: u64,
        deadline: Duration,
    ) -> ats_core::extensions::Extensions {
        let mut extensions = ats_ee::extensions(&ats_ee::license::keys::production())
            .expect("the Enterprise extensions are configured");
        extensions.compliance_exporter = Arc::new(EnterpriseExporter::new(
            directory.path().to_path_buf(),
            bytes,
            deadline,
        ));
        extensions
    }

    pub fn set_extensions(&mut self, extensions: ats_core::extensions::Extensions) {
        (self.router, self.background) =
            Self::configured_router(&self.pool, &self.email, &self.clock, extensions);
    }

    fn configured_router(
        pool: &PgPool,
        email: &Arc<RecordingEmailSender>,
        clock: &Arc<ManualClock>,
        extensions: ats_core::extensions::Extensions,
    ) -> (Router, BackgroundTasks) {
        let state = AppState::new(pool.clone(), testing::digest_keys())
            .with_extensions(extensions)
            .with_email(email.clone())
            .with_clock(clock.clone())
            .with_auth(AuthConfig {
                public_origin: Some(ORIGIN.to_owned()),
                ..AuthConfig::default()
            });
        let background = state.background.clone();
        (router(state, LayerConfig::default()), background)
    }

    /// A user of the organization with `role`, signed in. Returns its ID and session cookie.
    pub async fn user(&self, email: &str, role: OrgRole) -> (UserId, String) {
        let user = testing::insert_user(&self.pool, self.organization, email, role, None).await;
        let session = testing::insert_session(&self.pool, self.organization, user, now())
            .await
            .cookie_value()
            .to_owned();
        (user, session)
    }

    /// Sends `body` (or nothing, for `Value::Null`) as JSON with the public `Origin` and, when
    /// given, a session cookie.
    pub async fn send(
        &self,
        method: &str,
        uri: &str,
        session: Option<&str>,
        body: Value,
    ) -> Response {
        let mut request = Request::builder()
            .method(method)
            .uri(uri)
            .header("origin", ORIGIN);
        if let Some(session) = session {
            request = request.header("cookie", format!("__Host-talvoro_session={session}"));
        }
        let request = if body.is_null() {
            request.body(Body::empty())
        } else {
            request
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
        };
        let response = self.router.clone().oneshot(request.unwrap()).await.unwrap();
        let status = response.status().as_u16();
        let headers = response.headers().clone();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        Response {
            status,
            headers,
            text,
            json,
        }
    }
}

/// Asserts a Problem Details response of `status` and type slug `slug`.
pub fn assert_problem(response: &Response, status: u16, slug: &str) {
    assert_eq!(response.status, status, "{}", response.text);
    assert_eq!(
        response.json["type"],
        format!("urn:talvoro:problem:{slug}"),
        "{}",
        response.text
    );
}

/// The `code` of every item of a `validation-failed` response.
pub fn error_codes(response: &Response) -> Vec<String> {
    response.json["errors"]
        .as_array()
        .map(|errors| {
            errors
                .iter()
                .filter_map(|error| error["code"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}
