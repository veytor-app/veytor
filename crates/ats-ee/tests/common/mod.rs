//! What the Enterprise integration tests share: an Enterprise app over a throwaway database with
//! one organization, its owner signed in, and JSON requests with the public `Origin`.
#![allow(dead_code)]

use std::sync::Arc;
use std::time::Duration;

use ats_ee::compliance::EnterpriseExporter;
use ats_ee::license::PublicKey;
use ats_ee::license::issue::{public_key_from_text, sign};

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

const PRIVATE: &[u8] = include_bytes!("../fixtures/test-license-private-key.pk8");
const PUBLIC: &str = include_str!("../fixtures/test-license-key.pub");

pub const ALL_MODULES: [&str; 5] = [
    "sso_saml",
    "white_label_rpo",
    "outcome_ledger",
    "enterprise_country_packs",
    "advanced_compliance_exports",
];

/// A key signed with the test key pair for `organization`.
pub fn license_key(organization: OrganizationId, modules: &[&str], expires_at: &str) -> String {
    let payload = serde_json::json!({
        "license_id": "0199c0de-0000-7000-8000-00000000a003",
        "licensee": "Acme GmbH",
        "org_id": organization.as_uuid(),
        "tier": "enterprise",
        "max_seats": 1000,
        "enabled_modules": modules,
        "issued_at": "2026-01-01T00:00:00Z",
        "expires_at": expires_at,
    });
    sign(payload.to_string().as_bytes(), PRIVATE).expect("a signed key")
}

/// The Enterprise extensions of a server that trusts the test key and is configured with `keys`.
pub fn licensed_extensions(keys: &str) -> ats_core::extensions::Extensions {
    let trusted = [PublicKey::test(
        public_key_from_text(PUBLIC).expect("the committed test public key"),
    )];
    ats_ee::extensions_with_keys(&trusted, keys).expect("the Enterprise extensions")
}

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

/// The Enterprise app with organization `acme`: its first unit, its owner signed in, and a
/// license with every module until 2099.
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
    license_keys: String,
    passwords: Option<Arc<dyn ats_core::auth::password::PasswordHasher>>,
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
        let license_keys = license_key(organization, &ALL_MODULES, "2099-01-01T00:00:00Z");
        let extensions = Self::export_extensions(
            &license_keys,
            &export_directory,
            64 * 1024 * 1024,
            Duration::from_secs(60),
        );
        let (router, background) = Self::configured_router(&pool, &email, &clock, extensions, None);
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
            license_keys,
            passwords: None,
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
            &self.license_keys,
            &self.export_directory,
            bytes,
            deadline,
        ));
    }

    /// Restarts the server with `keys` as `VEYTOR_LICENSE_KEY`.
    pub fn license(&mut self, keys: &str) {
        self.license_keys = keys.to_owned();
        self.set_export_limits(64 * 1024 * 1024, Duration::from_secs(60));
    }

    /// Hashes passwords with `passwords` from the next restart on.
    pub fn set_password_hasher(
        &mut self,
        passwords: Arc<dyn ats_core::auth::password::PasswordHasher>,
    ) {
        self.passwords = Some(passwords);
    }

    fn export_extensions(
        keys: &str,
        directory: &tempfile::TempDir,
        bytes: u64,
        deadline: Duration,
    ) -> ats_core::extensions::Extensions {
        let mut extensions = licensed_extensions(keys);
        extensions.compliance_exporter = Arc::new(EnterpriseExporter::new(
            directory.path().to_path_buf(),
            bytes,
            deadline,
        ));
        extensions
    }

    pub fn set_extensions(&mut self, extensions: ats_core::extensions::Extensions) {
        (self.router, self.background) = Self::configured_router(
            &self.pool,
            &self.email,
            &self.clock,
            extensions,
            self.passwords.clone(),
        );
    }

    fn configured_router(
        pool: &PgPool,
        email: &Arc<RecordingEmailSender>,
        clock: &Arc<ManualClock>,
        extensions: ats_core::extensions::Extensions,
        passwords: Option<Arc<dyn ats_core::auth::password::PasswordHasher>>,
    ) -> (Router, BackgroundTasks) {
        let state = AppState::new(pool.clone(), testing::digest_keys())
            .with_extensions(extensions)
            .with_email(email.clone())
            .with_secrets(Arc::new(
                ats_core::secrets::SecretKeys::parse(&ats_core::secret::Secret::new(
                    "1:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".to_owned(),
                ))
                .expect("a test key"),
            ))
            .with_clock(clock.clone())
            .with_auth(AuthConfig {
                public_origin: Some(ORIGIN.to_owned()),
                ..AuthConfig::default()
            });
        let mut state = match passwords {
            Some(passwords) => state.with_passwords(passwords),
            None => state,
        };
        state.interview_link_key = Some(ats_core::interviews::room::RoomKey::new([7; 32]));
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
        self.send_with_auth(method, uri, session, None, body).await
    }

    /// Posts `body` as `content_type` with the public `Origin` and an `Authorization` value.
    pub async fn send_raw(
        &self,
        uri: &str,
        authorization: &str,
        content_type: &str,
        body: Vec<u8>,
    ) -> Response {
        let request = Request::builder()
            .method("POST")
            .uri(uri)
            .header("origin", ORIGIN)
            .header("authorization", authorization)
            .header("content-type", content_type)
            .body(Body::from(body));
        self.respond(request.unwrap()).await
    }

    pub async fn send_with_auth(
        &self,
        method: &str,
        uri: &str,
        session: Option<&str>,
        authorization: Option<&str>,
        body: Value,
    ) -> Response {
        let mut request = Request::builder()
            .method(method)
            .uri(uri)
            .header("origin", ORIGIN);
        if let Some(value) = authorization {
            request = request.header("authorization", value);
        }
        if let Some(session) = session {
            request = request.header("cookie", format!("__Host-veytor_session={session}"));
        }
        let request = if body.is_null() {
            request.body(Body::empty())
        } else {
            request
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
        };
        self.respond(request.unwrap()).await
    }

    async fn respond(&self, request: Request<Body>) -> Response {
        let response = self.router.clone().oneshot(request).await.unwrap();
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
