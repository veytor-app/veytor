//! Shared helpers for the API integration tests.
#![allow(dead_code)]

pub mod held;
pub mod imports;
pub mod mcp;
pub mod portal;
pub mod roles;
pub mod team;
pub mod world;

use ats_core::storage::{
    ConfiguredStore, ContentKind, DEFAULT_MAX_OBJECT_BYTES, LocalFsObjectStore, ObjectKey,
    ObjectStore as _,
};
use std::io::Write;
use std::sync::{Arc, Mutex};

use ats_api::app::AppState;
use ats_core::extensions::license::{EnterpriseModule, LicenseDetails, LicenseGate, LicenseStatus};
use ats_core::ids::OrganizationId;
use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode};
use http_body_util::BodyExt;
use serde_json::Value;
use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use tower::ServiceExt;

#[derive(Debug)]
pub struct TestResponse {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub text: String,
}

impl TestResponse {
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.text).unwrap_or_else(|e| panic!("not JSON ({e}): {}", self.text))
    }

    pub fn content_type(&self) -> &str {
        self.headers
            .get("content-type")
            .map(|v| v.to_str().expect("ascii"))
            .unwrap_or("")
    }

    pub fn request_id(&self) -> &str {
        self.headers
            .get("x-request-id")
            .expect("every response has x-request-id")
            .to_str()
            .expect("ascii")
    }

    /// Asserts the response is complete Problem Details of the given type.
    pub fn assert_problem(&self, problem_type: &str, title: &str, status: u16, instance: &str) {
        assert_eq!(self.status.as_u16(), status, "{}", self.text);
        assert_eq!(
            self.content_type(),
            "application/problem+json",
            "{}",
            self.text
        );
        let body = self.json();
        assert_eq!(body["type"], problem_type, "{body}");
        assert_eq!(body["title"], title, "{body}");
        assert_eq!(body["status"], status, "{body}");
        assert_eq!(body["instance"], instance, "{body}");
        assert!(
            body["detail"].as_str().is_some_and(|d| !d.is_empty()),
            "{body}"
        );
        assert_eq!(body["trace_id"], self.request_id(), "{body}");
    }
}

pub async fn send(router: &Router, request: Request<Body>) -> TestResponse {
    let response = router.clone().oneshot(request).await.expect("infallible");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    TestResponse {
        status,
        headers,
        text: String::from_utf8(bytes.to_vec()).expect("utf-8 body"),
    }
}

pub async fn get(router: &Router, uri: &str) -> TestResponse {
    send(router, Request::get(uri).body(Body::empty()).unwrap()).await
}

/// A pool that points at a TCP port where nothing listens. It never connects.
pub fn unreachable_pool() -> PgPool {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    drop(listener);
    lazy_pool(port)
}

pub fn lazy_pool(port: u16) -> PgPool {
    let options = PgConnectOptions::new()
        .host("127.0.0.1")
        .port(port)
        .username("leaky_user_name")
        .password("leaky-password")
        .database("leaky_database");
    PgPoolOptions::new()
        .acquire_timeout(std::time::Duration::from_secs(5))
        .connect_lazy_with(options)
}

pub fn state(pool: PgPool) -> AppState {
    AppState::new(pool, ats_core::testing::digest_keys())
}

/// Captures formatted log output for assertions.
#[derive(Clone, Default)]
pub struct CapturedLogs(Arc<Mutex<Vec<u8>>>);

impl CapturedLogs {
    pub fn contents(&self) -> String {
        String::from_utf8(self.0.lock().expect("lock").clone()).expect("utf-8 logs")
    }

    /// Installs a subscriber for the current thread. Use with a current-thread runtime.
    pub fn install(&self) -> tracing::subscriber::DefaultGuard {
        // `tracing` caches for the whole process whether a log call is enabled, and while one
        // subscriber is registered it asks the thread that reaches the call first. A test
        // thread without one would turn the call off for this capture too. A global
        // subscriber that writes nowhere keeps every thread interested.
        // A binary that already has a global subscriber keeps it; it must cover DEBUG.
        static EVERY_THREAD: std::sync::Once = std::sync::Once::new();
        EVERY_THREAD.call_once(|| {
            let nowhere = tracing_subscriber::fmt()
                .with_writer(std::io::sink)
                .with_max_level(tracing::Level::DEBUG)
                .finish();
            let _ = tracing::subscriber::set_global_default(nowhere);
        });
        let subscriber = tracing_subscriber::fmt()
            .with_writer(self.clone())
            .with_ansi(false)
            .with_max_level(tracing::Level::DEBUG)
            .finish();
        tracing::subscriber::set_default(subscriber)
    }
}

impl Write for CapturedLogs {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("lock").extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CapturedLogs {
    type Writer = CapturedLogs;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

// ---------------------------------------------------------------------------------------------
// Sign-in and sessions.

use std::net::{IpAddr, SocketAddr};

use ats_api::app::{AuthConfig, LayerConfig};
use ats_api::background::BackgroundTasks;
use ats_core::ai::ManualClock;
use ats_core::auth::SessionSettings;
use ats_core::auth::bootstrap::{BootstrapInput, Bootstrapped, bootstrap};
use ats_core::auth::password::Argon2Passwords;
use ats_core::email::EmailSender;
use ats_core::secret::Secret;
use ats_core::testing::{CountingPasswords, TestDatabase};
use axum::extract::ConnectInfo;

/// The public origin every auth test configures.
pub const ORIGIN: &str = "https://ats.veytor.test";
/// A socket peer for requests that do not care about their address.
pub const PEER: &str = "198.51.100.7";

pub fn start_time() -> jiff::Timestamp {
    "2026-11-30T10:00:00Z".parse().unwrap()
}

/// A migrated database and a router with a manual clock and counted Argon2id verifications.
pub struct AuthApp {
    pub test_db: TestDatabase,
    pub pool: PgPool,
    pub router: Router,
    pub clock: Arc<ManualClock>,
    pub passwords: Arc<CountingPasswords<Argon2Passwords>>,
    /// The router's background tasks: wait on [`BackgroundTasks::idle`] instead of sleeping.
    pub background: BackgroundTasks,
    /// The router's email sender, when it has one.
    pub email: Option<Arc<dyn EmailSender>>,
}

impl AuthApp {
    pub async fn new() -> Self {
        Self::build(Vec::new(), None).await
    }

    pub async fn with_proxies(trusted_proxies: Vec<ipnet::IpNet>) -> Self {
        Self::build(trusted_proxies, None).await
    }

    /// An app that sends email through `email`.
    pub async fn with_email(email: Arc<dyn EmailSender>) -> Self {
        Self::build(Vec::new(), Some(email)).await
    }

    /// An app whose router carries `gateway` instead of the default fake one.
    pub async fn with_llm_gateway(gateway: ats_core::ai::LlmGateway) -> Self {
        Self::build_on_gateway(
            TestDatabase::create().await,
            Vec::new(),
            None,
            Some(gateway),
        )
        .await
    }

    /// An app behind the trusted proxies `trusted_proxies` that sends email through `email`.
    pub async fn with_proxies_and_email(
        trusted_proxies: Vec<ipnet::IpNet>,
        email: Arc<dyn EmailSender>,
    ) -> Self {
        Self::build(trusted_proxies, Some(email)).await
    }

    async fn build(
        trusted_proxies: Vec<ipnet::IpNet>,
        email: Option<Arc<dyn EmailSender>>,
    ) -> Self {
        Self::build_on(TestDatabase::create().await, trusted_proxies, email).await
    }

    /// An app whose test role defaults to repeatable read only in its own database.
    pub async fn with_repeatable_read(email: Option<Arc<dyn EmailSender>>) -> Self {
        use sqlx::Connection;
        let test_db = TestDatabase::create().await;
        let mut connection = sqlx::PgConnection::connect_with(&test_db.connect_options())
            .await
            .expect("connect to the test database");
        let name = test_db.name();
        sqlx::query(&format!(
            r#"ALTER ROLE CURRENT_USER IN DATABASE "{name}" SET default_transaction_isolation TO 'repeatable read'"#
        ))
        .execute(&mut connection)
        .await
        .expect("set the database isolation");
        connection
            .close()
            .await
            .expect("close the setup connection");
        Self::build_on(test_db, Vec::new(), email).await
    }

    async fn build_on(
        test_db: TestDatabase,
        trusted_proxies: Vec<ipnet::IpNet>,
        email: Option<Arc<dyn EmailSender>>,
    ) -> Self {
        Self::build_on_gateway(test_db, trusted_proxies, email, None).await
    }

    async fn build_on_gateway(
        test_db: TestDatabase,
        trusted_proxies: Vec<ipnet::IpNet>,
        email: Option<Arc<dyn EmailSender>>,
        gateway: Option<ats_core::ai::LlmGateway>,
    ) -> Self {
        let pool = ats_core::db::connect(&test_db.settings())
            .await
            .expect("connect");
        ats_core::db::migrate(&pool).await.expect("migrate");
        let clock = Arc::new(ManualClock::new(start_time()));
        let passwords = CountingPasswords::new(Argon2Passwords::new());
        let background = BackgroundTasks::new();
        let router = router_with_gateway(
            &pool,
            clock.clone(),
            passwords.clone(),
            trusted_proxies,
            email.clone(),
            background.clone(),
            gateway,
        );
        Self {
            test_db,
            pool,
            router,
            clock,
            passwords,
            background,
            email,
        }
    }

    /// Replaces the router with one whose license allows `white_label_rpo`, so the Community
    /// routes can be driven with active `client_reviewer` memberships.
    pub fn license_white_label(&mut self) {
        let mut state = AppState::new(self.pool.clone(), ats_core::testing::digest_keys())
            .with_clock(self.clock.clone())
            .with_passwords(self.passwords.clone())
            .with_auth(AuthConfig {
                public_origin: Some(ORIGIN.to_owned()),
                sessions: SessionSettings::default(),
                trusted_proxies: Vec::new(),
            })
            .with_llm_gateway(default_test_gateway(&self.pool, self.clock.clone()))
            .with_extensions(white_label_extensions());
        state.email = self.email.clone();
        state.background = self.background.clone();
        state.secrets = Some(test_secret_keys());
        state.geocoder = Arc::new(ats_core::geo::FixturePostalGeocoder);
        state.screening_hash_key = Some(ats_core::testing::screening_hash_key());
        self.router = ats_api::app::router(state, LayerConfig::default());
    }

    /// Replaces the router with one that has the secret keys and whatever `configure` adds for
    /// interview scheduling.
    pub fn configure_scheduling(&mut self, configure: impl FnOnce(AppState) -> AppState) {
        let mut state = AppState::new(self.pool.clone(), ats_core::testing::digest_keys())
            .with_clock(self.clock.clone())
            .with_passwords(self.passwords.clone())
            .with_auth(AuthConfig {
                public_origin: Some(ORIGIN.to_owned()),
                sessions: SessionSettings::default(),
                trusted_proxies: Vec::new(),
            })
            .with_llm_gateway(default_test_gateway(&self.pool, self.clock.clone()));
        state.email = self.email.clone();
        state.background = self.background.clone();
        state.secrets = Some(test_secret_keys());
        self.router = ats_api::app::router(configure(state), LayerConfig::default());
    }

    /// Replaces the router with one that also has screening messaging configured, with the
    /// fake email channel.
    pub fn configure_screening(&mut self) {
        self.configure_screening_with(|state| state);
    }

    pub fn configure_screening_with(&mut self, configure: impl FnOnce(AppState) -> AppState) {
        let mut state = AppState::new(self.pool.clone(), ats_core::testing::digest_keys())
            .with_clock(self.clock.clone())
            .with_passwords(self.passwords.clone())
            .with_auth(AuthConfig {
                public_origin: Some(ORIGIN.to_owned()),
                sessions: SessionSettings::default(),
                trusted_proxies: Vec::new(),
            })
            .with_llm_gateway(default_test_gateway(&self.pool, self.clock.clone()));
        state.email = self.email.clone();
        state.background = self.background.clone();
        state.secrets = Some(test_secret_keys());
        state.screening_hash_key = Some(ats_core::testing::screening_hash_key());
        state.screening = Some(screening_config());
        self.router = ats_api::app::router(configure(state), LayerConfig::default());
    }

    /// A router on this app's database, clock, and passwords carrying `gateway`.
    pub fn router_with_gateway(&self, gateway: ats_core::ai::LlmGateway) -> Router {
        router_with_gateway(
            &self.pool,
            self.clock.clone(),
            self.passwords.clone(),
            Vec::new(),
            self.email.clone(),
            self.background.clone(),
            Some(gateway),
        )
    }

    /// A router on this app's database with `masker` as the build's PII masker, as the
    /// Enterprise binary composes its own (spec §9.1).
    pub fn router_with_masker(
        &self,
        masker: Arc<dyn ats_core::extensions::pii::PiiMasker>,
    ) -> Router {
        let mut extensions = ats_core::extensions::Extensions::community();
        extensions.pii_masker = masker;
        let mut state = AppState::new(self.pool.clone(), ats_core::testing::digest_keys())
            .with_clock(self.clock.clone())
            .with_passwords(self.passwords.clone())
            .with_auth(AuthConfig {
                public_origin: Some(ORIGIN.to_owned()),
                sessions: SessionSettings::default(),
                trusted_proxies: Vec::new(),
            })
            .with_llm_gateway(default_test_gateway(&self.pool, self.clock.clone()))
            .with_extensions(extensions);
        state.email = self.email.clone();
        state.background = self.background.clone();
        state.secrets = Some(test_secret_keys());
        state.screening_hash_key = Some(ats_core::testing::screening_hash_key());
        state.geocoder = Arc::new(ats_core::geo::FixturePostalGeocoder);
        ats_api::app::router(state, LayerConfig::default())
    }

    /// A router on this app's database whose build sends one-time codes through `channel`.
    pub fn router_with_code_channel(
        &self,
        channel: Arc<dyn ats_core::identity::CodeChannel>,
    ) -> Router {
        let gateway = default_test_gateway(&self.pool, self.clock.clone());
        self.router_with_code_channel_and_gateway(channel, gateway)
    }

    /// [`Self::router_with_code_channel`] with `gateway`.
    pub fn router_with_code_channel_and_gateway(
        &self,
        channel: Arc<dyn ats_core::identity::CodeChannel>,
        gateway: ats_core::ai::LlmGateway,
    ) -> Router {
        let mut extensions = ats_core::extensions::Extensions::community();
        extensions.code_channel = channel;
        let mut state = AppState::new(self.pool.clone(), ats_core::testing::digest_keys())
            .with_clock(self.clock.clone())
            .with_passwords(self.passwords.clone())
            .with_auth(AuthConfig {
                public_origin: Some(ORIGIN.to_owned()),
                sessions: SessionSettings::default(),
                trusted_proxies: Vec::new(),
            })
            .with_llm_gateway(gateway)
            .with_extensions(extensions);
        state.email = self.email.clone();
        state.background = self.background.clone();
        state.secrets = Some(test_secret_keys());
        ats_api::app::router(state, LayerConfig::default())
    }

    /// A router on `pool` (a pool of another size, for admission) with this app's clock, email
    /// sender and background tasks.
    pub fn router_on(&self, pool: &PgPool) -> Router {
        router_with_gateway(
            pool,
            self.clock.clone(),
            self.passwords.clone(),
            Vec::new(),
            self.email.clone(),
            self.background.clone(),
            None,
        )
    }

    /// Another API instance on the same database and clock.
    pub fn second_instance(&self) -> Router {
        router_with_gateway(
            &self.pool,
            self.clock.clone(),
            self.passwords.clone(),
            Vec::new(),
            self.email.clone(),
            self.background.clone(),
            None,
        )
    }

    /// Creates an organization with its business unit and owner, as the bootstrap command does.
    pub async fn bootstrap(&self, slug: &str, email: &str, password: &str) -> Bootstrapped {
        bootstrap(
            &self.pool,
            Arc::new(Argon2Passwords::new()),
            BootstrapInput {
                org_slug: slug.to_owned(),
                org_name: format!("{slug} Inc."),
                country: "BR".to_owned(),
                owner_email: email.to_owned(),
                owner_name: "Owner Name".to_owned(),
                password: Secret::new(password.to_owned()),
            },
            ats_core::ai::Clock::now(self.clock.as_ref()),
        )
        .await
        .expect("bootstrap")
    }
}

/// Asserts isolation in the same transaction as the corresponding API or sweep write.
pub async fn assert_candidate_write_isolation(pool: &PgPool) {
    sqlx::raw_sql(
        "CREATE FUNCTION assert_candidate_write_isolation() RETURNS trigger LANGUAGE plpgsql AS $$
         DECLARE actual text;
         BEGIN
             SHOW transaction_isolation INTO actual;
             IF actual <> 'read committed' THEN
                 RAISE EXCEPTION 'expected read committed for %, got %', NEW.action, actual;
             END IF;
             RETURN NEW;
         END;
         $$;
         CREATE TRIGGER candidate_write_isolation BEFORE INSERT ON audit_logs
             FOR EACH ROW WHEN (NEW.action IN (
                 'candidate.contact_key_changed', 'erasure.completed', 'retention.anonymized'
             ))
             EXECUTE FUNCTION assert_candidate_write_isolation();",
    )
    .execute(pool)
    .await
    .unwrap();
}

pub fn auth_router(
    pool: &PgPool,
    clock: Arc<ManualClock>,
    passwords: Arc<CountingPasswords<Argon2Passwords>>,
    trusted_proxies: Vec<ipnet::IpNet>,
) -> Router {
    router_with_gateway(
        pool,
        clock,
        passwords,
        trusted_proxies,
        None,
        BackgroundTasks::new(),
        None,
    )
}

/// The LLM gateway every [`AuthApp`] router carries unless a test installs its own: the
/// deterministic fake provider (ADR 0005 §5) over the Postgres usage store, with the test
/// clock, so the AI Job Architect answers the committed fixtures without a real key.
pub fn default_test_gateway(pool: &PgPool, clock: Arc<ManualClock>) -> ats_core::ai::LlmGateway {
    use ats_core::ai::{
        Clock, FakeProvider, GatewaySettings, LlmGateway, PgUsageStore, ProviderConfig,
        ProviderKind, StaticCredentialResolver,
    };
    let fake = Arc::new(FakeProvider::new());
    ats_core::jobs::architect::register_fixtures(&fake);
    ats_core::career_site::generate::register_fixtures(&fake);
    ats_core::ai::fake::talent_search::register_fixtures(&fake);
    LlmGateway::new(
        GatewaySettings::default(),
        Arc::new(StaticCredentialResolver::new(ProviderConfig {
            endpoint_source: ats_core::ai::EndpointSource::Operator,
            provider: ProviderKind::Fake,
            base_url: None,
            model: "fake-model".to_owned(),
            api_key: Secret::default(),
            embedding_model: None,
            account_generation: None,
        })),
        Arc::new(PgUsageStore::new(pool.clone())),
        clock as Arc<dyn Clock>,
    )
    .with_provider(fake)
}

fn router_with_gateway(
    pool: &PgPool,
    clock: Arc<ManualClock>,
    passwords: Arc<CountingPasswords<Argon2Passwords>>,
    trusted_proxies: Vec<ipnet::IpNet>,
    email: Option<Arc<dyn EmailSender>>,
    background: BackgroundTasks,
    gateway: Option<ats_core::ai::LlmGateway>,
) -> Router {
    let mut state = AppState::new(pool.clone(), ats_core::testing::digest_keys())
        .with_clock(clock.clone())
        .with_passwords(passwords)
        .with_auth(AuthConfig {
            public_origin: Some(ORIGIN.to_owned()),
            sessions: SessionSettings::default(),
            trusted_proxies,
        })
        .with_llm_gateway(gateway.unwrap_or_else(|| default_test_gateway(pool, clock)));
    state.email = email;
    state.background = background;
    state.secrets = Some(test_secret_keys());
    state.geocoder = Arc::new(ats_core::geo::FixturePostalGeocoder);
    state.screening_hash_key = Some(ats_core::testing::screening_hash_key());
    ats_api::app::router(state, LayerConfig::default())
}

/// A router on `app` whose object store holds a file for each candidate document, so that an
/// export can sign their links. Each document's key becomes a canonical one. Keep the directory
/// for as long as the router is used.
pub async fn router_with_stored_files(app: &AuthApp) -> (tempfile::TempDir, Router) {
    let files = tempfile::tempdir().expect("temp dir");
    let store = LocalFsObjectStore::new(
        files.path().to_path_buf(),
        b"0123456789abcdef0123456789abcdef".to_vec().into(),
        DEFAULT_MAX_OBJECT_BYTES,
        app.clock.clone(),
    );
    let mut tx = app.pool.begin().await.expect("begin");
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .expect("system access");
    let documents: Vec<(uuid::Uuid, uuid::Uuid)> = sqlx::query_as(
        "UPDATE candidate_documents
         SET object_key = 'orgs/' || organization_id || '/resumes/' || id
         RETURNING organization_id, id",
    )
    .fetch_all(&mut *tx)
    .await
    .expect("documents");
    tx.commit().await.expect("commit");
    for (organization, document) in documents {
        let key = ObjectKey::for_organization(organization, "resumes", &document.to_string())
            .expect("key");
        store
            .put(&key, b"%PDF-1.4\n", ContentKind::Pdf)
            .await
            .expect("put");
    }
    let state = AppState::new(app.pool.clone(), ats_core::testing::digest_keys())
        .with_clock(app.clock.clone())
        .with_auth(AuthConfig {
            public_origin: Some(ORIGIN.to_owned()),
            ..AuthConfig::default()
        })
        .with_storage(ConfiguredStore::Local(Arc::new(store)));
    (files, ats_api::app::router(state, LayerConfig::default()))
}

/// The Community extensions under a license that allows `white_label_rpo`.
pub fn white_label_extensions() -> ats_core::extensions::Extensions {
    let mut extensions = ats_core::extensions::Extensions::community();
    extensions.license = Arc::new(WhiteLabelLicense);
    extensions
}

/// A gate that allows `white_label_rpo`, and nothing else, for every organization.
#[derive(Debug)]
struct WhiteLabelLicense;

impl LicenseGate for WhiteLabelLicense {
    fn status(&self, _organization: OrganizationId, now: jiff::Timestamp) -> LicenseStatus {
        LicenseStatus::enterprise(
            Some(Arc::new(LicenseDetails {
                license_id: uuid::Uuid::nil(),
                licensee: "Test".to_owned(),
                tier: "enterprise".to_owned(),
                max_seats: u32::MAX,
                issued_at: jiff::Timestamp::UNIX_EPOCH,
                expires_at: jiff::Timestamp::MAX,
                enabled_modules: vec![EnterpriseModule::WhiteLabelRpo],
                unsupported_modules: Vec::new(),
                test_license: true,
            })),
            Arc::from([]),
            now,
        )
    }

    fn any_valid(&self, _now: jiff::Timestamp) -> bool {
        true
    }

    fn log_startup_events(&self) {}
}

/// Screening messaging over the fake email channel.
pub fn screening_config() -> ats_api::screening::ScreeningConfig {
    use base64::Engine as _;
    let key = base64::engine::general_purpose::STANDARD.encode([7u8; 32]);
    ats_api::screening::ScreeningConfig {
        upload: Default::default(),
        page_key: ats_core::messaging::tokens::PageTokenKey::from_lookup(&|_| Some(key.clone()))
            .unwrap()
            .unwrap(),
        reply_days: 7,
        turn_debounce: std::time::Duration::ZERO,
        channels: vec![Arc::new(ats_core::testing::fake_channel::FakeChannel::new(
            ats_core::messaging::ChannelKind::Email,
        ))],
    }
}

/// The `SECRETS_ENCRYPTION_KEYS` every [`AuthApp`] router has: one test key, version 1.
pub fn test_secret_keys() -> Arc<ats_core::secrets::SecretKeys> {
    Arc::new(
        ats_core::secrets::SecretKeys::parse(&Secret::new(ats_core::secrets::test_key_entry(
            1, 0x5a,
        )))
        .expect("a valid test key"),
    )
}

/// A request from `peer` (the socket address the server sees).
pub fn from_peer(mut request: Request<Body>, peer: &str) -> Request<Body> {
    let ip: IpAddr = peer.parse().expect("peer address");
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::new(ip, 40_000)));
    request
}

pub fn sign_in_request(slug: &str, email: &str, password: &str) -> Request<Body> {
    let body = serde_json::json!({
        "organization_slug": slug,
        "email": email,
        "password": password,
    });
    let request = Request::post("/v1/auth/sessions")
        .header("content-type", "application/json")
        .header("origin", ORIGIN)
        .body(Body::from(body.to_string()))
        .unwrap();
    from_peer(request, PEER)
}

pub async fn sign_in(router: &Router, slug: &str, email: &str, password: &str) -> TestResponse {
    send(router, sign_in_request(slug, email, password)).await
}

pub async fn sign_in_from(
    router: &Router,
    peer: &str,
    slug: &str,
    email: &str,
    password: &str,
) -> TestResponse {
    let request = sign_in_request(slug, email, password);
    send(router, from_peer(request, peer)).await
}

impl TestResponse {
    /// The `Set-Cookie` header, which must be present exactly once.
    pub fn set_cookie(&self) -> &str {
        let mut values = self.headers.get_all("set-cookie").iter();
        let value = values.next().expect("a Set-Cookie header");
        let value = value.to_str().expect("ascii");
        let rest: Vec<&str> = values.map(|v| v.to_str().expect("ascii")).collect();
        // An answer that sets a cookie also clears its 1.0.0 name, and nothing else.
        match value.split_once('=') {
            Some((name, token)) if !token.starts_with(';') => {
                let old = name.replace("veytor", "talvoro");
                let cleared = format!("{old}=; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age=0");
                assert_eq!(rest, [cleared.as_str()], "the 1.0.0 cookie is cleared");
            }
            _ => assert!(rest.is_empty(), "one Set-Cookie header"),
        }
        value
    }

    /// Fails unless the response sets the cookie `__Host-veytor_{name}` and clears its 1.0.0
    /// name, and sets nothing else (ADR 0019).
    pub fn assert_sets_and_clears_old(&self, name: &str) {
        let values: Vec<&str> = self
            .headers
            .get_all("set-cookie")
            .iter()
            .map(|value| value.to_str().expect("ascii"))
            .collect();
        assert_eq!(values.len(), 2, "{}: {values:?}", self.text);
        let set = values[0]
            .strip_prefix(&format!("__Host-veytor_{name}="))
            .expect("the cookie");
        assert!(!set.starts_with(';'), "{set}");
        assert_eq!(
            values[1],
            format!("__Host-talvoro_{name}=; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age=0")
        );
    }

    /// Fails unless the response sets exactly two cookies that clear `name`: under its new name
    /// and under its 1.0.0 name.
    pub fn assert_clears(&self, name: &str) {
        let values: Vec<&str> = self
            .headers
            .get_all("set-cookie")
            .iter()
            .map(|value| value.to_str().expect("ascii"))
            .collect();
        let expected = ["veytor", "talvoro"].map(|product| {
            format!("__Host-{product}_{name}=; HttpOnly; Secure; SameSite=Lax; Path=/; Max-Age=0")
        });
        assert_eq!(values, expected);
    }

    /// The session token set by this response.
    pub fn session_cookie(&self) -> String {
        let value = self.set_cookie();
        let pair = value.split(';').next().unwrap();
        let token = pair
            .strip_prefix("__Host-veytor_session=")
            .expect("the session cookie");
        assert!(!token.is_empty(), "a session token: {value}");
        token.to_owned()
    }
}

/// `GET /v1/me` with a session cookie.
pub async fn me(router: &Router, token: &str) -> TestResponse {
    let request = Request::get("/v1/me")
        .header("cookie", format!("__Host-veytor_session={token}"))
        .body(Body::empty())
        .unwrap();
    send(router, request).await
}

/// `DELETE /v1/auth/sessions/current` with an optional cookie and an optional `Origin`.
pub async fn sign_out(router: &Router, token: Option<&str>, origin: Option<&str>) -> TestResponse {
    let mut builder = Request::delete("/v1/auth/sessions/current");
    if let Some(token) = token {
        builder = builder.header("cookie", format!("__Host-veytor_session={token}"));
    }
    if let Some(origin) = origin {
        builder = builder.header("origin", origin);
    }
    send(router, builder.body(Body::empty()).unwrap()).await
}

/// Fails unless the test connects as a role that cannot bypass row-level security.
pub async fn assert_rls_applies(pool: &PgPool) {
    let (superuser, bypass): (bool, bool) =
        sqlx::query_as("SELECT rolsuper, rolbypassrls FROM pg_roles WHERE rolname = current_user")
            .fetch_one(pool)
            .await
            .expect("read the role");
    assert!(
        !superuser && !bypass,
        "these tests must run as a role without SUPERUSER and BYPASSRLS"
    );
}

// ---------------------------------------------------------------------------------------------
// Signed-in calls.

/// A request with an optional session cookie, the public `Origin`, a fixed socket peer, and an
/// optional JSON body.
pub fn session_request(
    method: &str,
    uri: &str,
    token: Option<&str>,
    body: Option<&Value>,
) -> Request<Body> {
    let mut builder = Request::builder()
        .method(axum::http::Method::from_bytes(method.as_bytes()).expect("a method"))
        .uri(uri)
        .header("origin", ORIGIN);
    if let Some(token) = token {
        builder = builder.header("cookie", format!("__Host-veytor_session={token}"));
    }
    let request = match body {
        Some(body) => builder
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    from_peer(request, PEER)
}

/// `request` as a browser that still holds the 1.0.0 cookie `__Host-talvoro_{name}` sends it.
pub fn with_old_cookie(mut request: Request<Body>, name: &str) -> Request<Body> {
    let value = format!("__Host-talvoro_{name}=left-by-someone-else");
    request
        .headers_mut()
        .append("cookie", value.parse().expect("ascii"));
    request
}

/// Sends [`session_request`].
pub async fn call(
    router: &Router,
    method: &str,
    uri: &str,
    token: &str,
    body: Option<Value>,
) -> TestResponse {
    send(
        router,
        session_request(method, uri, Some(token), body.as_ref()),
    )
    .await
}

/// A session for an existing user, created without a sign-in (no Argon2id), at the test clock's
/// start time.
pub async fn session_for(
    pool: &PgPool,
    organization: ats_core::ids::OrganizationId,
    user: ats_core::ids::UserId,
) -> String {
    ats_core::testing::insert_session(pool, organization, user, start_time())
        .await
        .cookie_value()
        .to_owned()
}

/// Inspect the entire outbox of a fixture job, including the schema of the
/// stored rows. Every new column needs an explicit privacy decision.
pub async fn assert_pipeline_events(
    app: &AuthApp,
    org: ats_core::ids::OrganizationId,
    unit: ats_core::ids::BusinessUnitId,
    job: uuid::Uuid,
    session: &str,
    expected: &[(&str, Value, Value)],
) {
    use ats_core::ids::JobId;
    use ats_core::pipeline::events::{Poll, Position};
    use serde_json::json;
    let pool = &app.pool;
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(org.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    let rows: Vec<Value> = sqlx::query_scalar("SELECT to_jsonb(e) FROM pipeline_events e WHERE organization_id = $1 AND job_id = $2 ORDER BY tx_id, id")
        .bind(org.as_uuid()).bind(job).fetch_all(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(rows.len(), expected.len());
    let state = state(pool.clone()).with_clock(app.clock.clone());
    let hub = state.live.clone();
    let horizon = rows.last().unwrap()["tx_id"].as_i64().unwrap() + 1;
    hub.record_poll(Poll {
        horizon,
        ..Default::default()
    });
    let router = ats_api::app::router(state, Default::default());
    let job_id = JobId::from_uuid(job);
    let cursor = hub.seal(org, job_id, Position::at_horizon(0));
    let uri = format!("/v1/business-units/{unit}/jobs/{job}/pipeline/events?after={cursor}");
    let response = router
        .oneshot(session_request("GET", &uri, Some(session), None))
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let mut body = response.into_body();
    for (row, (kind, stages, applications)) in rows.into_iter().zip(expected) {
        let fields: std::collections::BTreeSet<_> = row
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            fields,
            std::collections::BTreeSet::from([
                "id",
                "tx_id",
                "organization_id",
                "business_unit_id",
                "job_id",
                "kind",
                "stage_ids",
                "application_ids",
                "created_at"
            ])
        );
        for field in ["stage_ids", "application_ids"] {
            for value in row[field].as_array().unwrap() {
                uuid::Uuid::parse_str(value.as_str().unwrap()).unwrap();
            }
        }
        assert_eq!(row["kind"], *kind);
        assert_eq!(row["business_unit_id"], json!(unit));
        assert_eq!(&row["stage_ids"], stages);
        assert_eq!(&row["application_ids"], applications);
        let frame = tokio::time::timeout(std::time::Duration::from_secs(5), body.frame())
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .into_data()
            .unwrap();
        let text = std::str::from_utf8(&frame).unwrap();
        let lines: Vec<_> = text.lines().filter(|line| !line.is_empty()).collect();
        assert_eq!(lines.len(), 3, "{text}");
        let field = |prefix: &str| {
            lines
                .iter()
                .find_map(|line| line.strip_prefix(prefix))
                .unwrap()
        };
        assert_eq!(field("event: "), *kind);
        assert_eq!(
            hub.open(org, job_id, field("id: ")),
            Some(Position {
                tx_id: row["tx_id"].as_i64().unwrap(),
                id: row["id"].as_i64().unwrap()
            })
        );
        let data: Value = serde_json::from_str(field("data: ")).unwrap();
        assert_eq!(
            data,
            json!({"job_id":job,"stage_ids":stages,"application_ids":applications})
        );
    }
}

/// Seed a confirmed recording with the same Ogg fixture used for playback.
pub async fn insert_audio_answer(
    pool: &PgPool,
    org: OrganizationId,
    session: uuid::Uuid,
    store: Option<&dyn ats_core::storage::ObjectStore>,
) -> (uuid::Uuid, Vec<u8>) {
    use sha2::{Digest, Sha256};
    use uuid::Uuid;

    let message = Uuid::new_v4();
    let key = ObjectKey::for_organization(
        org.as_uuid(),
        "screening",
        &format!("{session}/{message}.ogg"),
    )
    .unwrap();
    let bytes = ats_core::ai::ogg::opus_fixture(3, &[]);
    if let Some(store) = store {
        store.put(&key, &bytes, ContentKind::Ogg).await.unwrap();
    }
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(org.as_uuid().to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("INSERT INTO messaging_messages
        (id, organization_id, business_unit_id, session_id, candidate_id, channel, direction, role,
         turn, content_kind, counted, received_at, created_at, updated_at, media_object_key,
         media_upload_state, media_bytes, media_seconds, media_sha256, transcript_status)
        SELECT $2, organization_id, business_unit_id, id, candidate_id, 'whatsapp', 'inbound', 'answer',
         2, 'audio', true, now(), now(), now(), $3, 'confirmed', $4, 3, $5, 'skipped_no_consent'
        FROM messaging_sessions WHERE organization_id = $1 AND id = $6")
        .bind(org.as_uuid()).bind(message).bind(key.as_str()).bind(bytes.len() as i32)
        .bind(Sha256::digest(&bytes).to_vec()).bind(session).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    (message, bytes)
}

/// An open suspected spam cluster holding `applications`, joined in the given order, as the
/// detector would have written it.
pub async fn insert_spam_cluster(
    pool: &PgPool,
    org: ats_core::ids::OrganizationId,
    applications: &[uuid::Uuid],
) -> uuid::Uuid {
    let cluster = uuid::Uuid::new_v4();
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(org.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO spam_clusters (id, organization_id, business_unit_id, status, is_open,
            reasons, revision, member_count, candidate_count, job_count,
            first_member_at, last_member_at, created_at, updated_at)
         SELECT $1, organization_id, business_unit_id, 'open', true,
            ARRAY['near_duplicate_resume'], 1, count(*), count(DISTINCT candidate_id),
            count(DISTINCT job_id), $4::text::timestamptz, $4::text::timestamptz,
            $4::text::timestamptz, $4::text::timestamptz
         FROM applications WHERE organization_id = $2 AND id = ANY($3)
         GROUP BY organization_id, business_unit_id",
    )
    .bind(cluster)
    .bind(org.as_uuid())
    .bind(applications)
    .bind(start_time().to_string())
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO spam_cluster_members (cluster_id, organization_id, business_unit_id,
            application_id, candidate_id, job_id, cluster_open, reasons, similarity, added_at)
         SELECT $1, a.organization_id, a.business_unit_id, a.id, a.candidate_id, a.job_id, true,
            ARRAY['near_duplicate_resume'], 63,
            $4::text::timestamptz + listed.position * interval '1 second'
         FROM unnest($3::uuid[]) WITH ORDINALITY AS listed(id, position)
         JOIN applications a ON a.organization_id = $2 AND a.id = listed.id",
    )
    .bind(cluster)
    .bind(org.as_uuid())
    .bind(applications)
    .bind(start_time().to_string())
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    cluster
}
