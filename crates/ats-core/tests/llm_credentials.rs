//! ATS-001 S9a: per-organization LLM credentials on a real PostgreSQL 17 database.
//!
//! - AC 2: `DbCredentialResolver` returns the stored configuration of its organization only;
//!   with none, nothing (`NotConfigured`); with `LLM_CREDENTIALS_FALLBACK=env`, the environment
//!   configuration.
//! - AC 3: two organizations with different stored configurations each reach their own provider
//!   on gateway calls (recording providers keep the configuration they received).
//! - AC 4: a ciphertext copied to another organization's row fails to decrypt, and that
//!   organization's gateway call fails `NotConfigured`; the log names the organization, never
//!   the key.
//! - S9c: a save that changes `provider` or `base_url` without a key needs one again for a
//!   provider that needs a key (the stored row unchanged), removes the stored key for `ollama`
//!   (the next gateway call receives an empty key), and stores a submitted key; a save that
//!   changes neither keeps the stored key.
//! - REL-01: every query of `repo::llm_credentials` filters on the transaction's organization,
//!   proven through the repository API with row-level security opened.

use ats_core::talent::EmbeddingConfiguration;
use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ats_core::ai::CredentialResolver;
use ats_core::ai::provider::{
    ProviderEmbedRequest, ProviderEmbeddings, ProviderError, ProviderRequest, ProviderResponse,
};
use ats_core::ai::{
    AiCallContext, BoxFuture, EmbeddingSupport, EnvCredentialResolver, FakeProvider,
    GatewaySettings, InMemoryUsageStore, JsonSchema, Label, LlmError, LlmGateway, LlmProvider,
    ManualClock, ProviderConfig, ProviderKind, StructuredRequest, UntrustedInput,
};
use ats_core::auth::OrgRole;
use ats_core::db;
use ats_core::ids::{OrganizationId, UserId};
use ats_core::llm_credentials::{
    self, CredentialsFallback, CredentialsInput, DbCredentialResolver, MissingKeyVersion,
    SaveError, StoredKeyCheckError,
};
use ats_core::repo;
use ats_core::secret::Secret;
use ats_core::secrets::{SecretKeys, test_key_entry};
use ats_core::testing::{self, TestDatabase};
use jiff::Timestamp;
use serde_json::json;
use sqlx::PgPool;

const KEY_A: &str = "sk-org-a-PLANTED-5c1e";
const KEY_B: &str = "sk-org-b-PLANTED-77d0";

fn now() -> Timestamp {
    "2026-12-01T10:00:00Z".parse().unwrap()
}

fn keys(entries: &[(u32, u8)]) -> Arc<SecretKeys> {
    let raw = entries
        .iter()
        .map(|&(version, fill)| test_key_entry(version, fill))
        .collect::<Vec<_>>()
        .join(",");
    Arc::new(SecretKeys::parse(&Secret::new(raw)).unwrap())
}

async fn migrated(test_db: &TestDatabase) -> PgPool {
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    pool
}

struct Org {
    id: OrganizationId,
    owner: UserId,
}

async fn org(pool: &PgPool, slug: &str) -> Org {
    let (id, _) = testing::create_organization(pool, slug).await;
    let owner = testing::insert_user(
        pool,
        id,
        &format!("{slug}@example.com"),
        OrgRole::Owner,
        None,
    )
    .await;
    Org { id, owner }
}

fn input(provider: &str, base_url: &str, model: &str, key: Option<&str>) -> CredentialsInput {
    CredentialsInput {
        provider: provider.to_owned(),
        base_url: Some(base_url.to_owned()),
        model: model.to_owned(),
        embedding_model: Some(format!("{model}-embed")),
        api_key: key.map(|key| Secret::new(key.to_owned())),
    }
}

async fn save(
    pool: &PgPool,
    keys: Option<&SecretKeys>,
    org: &Org,
    input: CredentialsInput,
) -> Result<repo::llm_credentials::StoredLlmCredentials, SaveError> {
    let valid = llm_credentials::validate(input).expect("valid input");
    let mut tx = testing::tenant_tx(pool, org.id).await;
    let saved = llm_credentials::save(&mut tx, keys, valid, org.owner, now()).await;
    if saved.is_ok() {
        tx.commit().await.unwrap();
    }
    saved
}

/// Every row of `llm_credentials` as JSON text (the key as hex), read in system scope.
async fn raw_rows(pool: &PgPool) -> Vec<String> {
    testing::snapshot(pool, "llm_credentials").await
}

/// Runs `sql` with system access, as an operator with database access could.
async fn system_exec(pool: &PgPool, sql: &str, a: OrganizationId, b: OrganizationId) {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(sql)
        .bind(a.as_uuid())
        .bind(b.as_uuid())
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

/// A provider of a real kind that answers like the fake and records each configuration it was
/// handed.
struct RecordingProvider {
    kind: ProviderKind,
    inner: FakeProvider,
    seen: Mutex<Vec<ProviderConfig>>,
}

impl RecordingProvider {
    fn new(kind: ProviderKind) -> Arc<Self> {
        Arc::new(Self {
            kind,
            inner: FakeProvider::new(),
            seen: Mutex::new(Vec::new()),
        })
    }

    fn seen(&self) -> Vec<ProviderConfig> {
        self.seen.lock().unwrap().clone()
    }
}

impl LlmProvider for RecordingProvider {
    fn kind(&self) -> ProviderKind {
        self.kind
    }

    fn complete<'a>(
        &'a self,
        config: &'a ProviderConfig,
        request: &'a ProviderRequest,
    ) -> BoxFuture<'a, Result<ProviderResponse, ProviderError>> {
        self.seen.lock().unwrap().push(config.clone());
        self.inner.complete(config, request)
    }

    fn embed<'a>(
        &'a self,
        config: &'a ProviderConfig,
        request: &'a ProviderEmbedRequest,
    ) -> BoxFuture<'a, Result<ProviderEmbeddings, ProviderError>> {
        self.inner.embed(config, request)
    }
}

fn gateway(resolver: DbCredentialResolver, providers: &[Arc<RecordingProvider>]) -> LlmGateway {
    let mut gateway = LlmGateway::new(
        GatewaySettings::default(),
        Arc::new(resolver),
        Arc::new(InMemoryUsageStore::new()),
        Arc::new(ManualClock::new(now())),
    );
    for provider in providers {
        gateway = gateway.with_provider(provider.clone());
    }
    gateway
}

async fn call(gateway: &LlmGateway, org: OrganizationId) -> Result<serde_json::Value, LlmError> {
    let request = StructuredRequest {
        instructions: "Extract the skills as JSON.".to_owned(),
        untrusted: vec![UntrustedInput::new(Label::new("resume").unwrap(), "Rust")],
        schema: JsonSchema::new(json!({"type": "object"})).unwrap(),
        max_output_tokens: 50,
    };
    let ctx = AiCallContext {
        organization_id: org.as_uuid(),
        purpose: "test.byok",
        request_id: "req-byok".to_owned(),
    };
    gateway
        .complete::<serde_json::Value>(&ctx, request)
        .await
        .map(|completion| completion.value)
}

#[derive(Clone, Default)]
struct CapturedLogs(Arc<Mutex<Vec<u8>>>);

impl CapturedLogs {
    fn contents(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

impl Write for CapturedLogs {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CapturedLogs {
    type Writer = Self;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// AC 2 and AC 3.
#[tokio::test]
async fn each_organization_resolves_and_calls_with_its_own_configuration() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let keys = keys(&[(1, 7)]);
    let a = org(&pool, "byok-a").await;
    let b = org(&pool, "byok-b").await;
    let c = org(&pool, "byok-c").await;
    save(
        &pool,
        Some(&keys),
        &a,
        input(
            "openai-compatible",
            "https://a.example.com/v1",
            "model-a",
            Some(KEY_A),
        ),
    )
    .await
    .unwrap();
    save(
        &pool,
        Some(&keys),
        &b,
        input("anthropic", "https://b.example.com", "model-b", Some(KEY_B)),
    )
    .await
    .unwrap();

    // The key is stored only as ciphertext.
    let rows = raw_rows(&pool).await.join("\n");
    assert_eq!(raw_rows(&pool).await.len(), 2);
    for key in [KEY_A, KEY_B] {
        assert!(!rows.contains(key), "{rows}");
        assert!(!rows.contains(&hex::encode(key)), "{rows}");
    }

    let resolver = DbCredentialResolver::new(pool.clone(), Some(keys.clone()));
    let resolved_a = resolver.resolve(a.id.as_uuid()).await.unwrap().unwrap();
    assert_eq!(resolved_a.provider, ProviderKind::OpenAiCompatible);
    assert_eq!(
        resolved_a.base_url.as_deref(),
        Some("https://a.example.com/v1")
    );
    assert_eq!(resolved_a.model, "model-a");
    assert_eq!(resolved_a.embedding_model.as_deref(), Some("model-a-embed"));
    assert_eq!(resolved_a.api_key.expose(), KEY_A);
    assert!(!format!("{resolved_a:?} {resolver:?}").contains(KEY_A));
    let resolved_b = resolver.resolve(b.id.as_uuid()).await.unwrap().unwrap();
    assert_eq!(resolved_b.provider, ProviderKind::Anthropic);
    assert_eq!(resolved_b.api_key.expose(), KEY_B);
    assert_eq!(resolver.resolve(c.id.as_uuid()).await.unwrap(), None);

    // AC 3: each organization's gateway call reaches its own provider with its own key.
    let openai = RecordingProvider::new(ProviderKind::OpenAiCompatible);
    let anthropic = RecordingProvider::new(ProviderKind::Anthropic);
    let gateway = gateway(resolver.clone(), &[openai.clone(), anthropic.clone()]);
    call(&gateway, a.id).await.unwrap();
    call(&gateway, b.id).await.unwrap();
    call(&gateway, a.id).await.unwrap();
    assert!(matches!(
        call(&gateway, c.id).await,
        Err(LlmError::NotConfigured)
    ));
    assert_eq!(openai.seen(), vec![resolved_a.clone(), resolved_a.clone()]);
    assert_eq!(anthropic.seen(), vec![resolved_b.clone()]);

    // Deleting a configuration ends its organization's calls only.
    let mut tx = testing::tenant_tx(&pool, a.id).await;
    assert!(repo::llm_credentials::delete(&mut tx).await.unwrap());
    assert!(!repo::llm_credentials::delete(&mut tx).await.unwrap());
    tx.commit().await.unwrap();
    assert!(matches!(
        call(&gateway, a.id).await,
        Err(LlmError::NotConfigured)
    ));
    call(&gateway, b.id).await.unwrap();
}

/// AC 2: `LLM_CREDENTIALS_FALLBACK=env` serves organizations without stored credentials; a
/// stored configuration still wins.
#[tokio::test]
async fn the_environment_fallback_serves_only_organizations_without_stored_credentials() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let keys = keys(&[(1, 7)]);
    let stored = org(&pool, "fallback-stored").await;
    let bare = org(&pool, "fallback-bare").await;
    save(
        &pool,
        Some(&keys),
        &stored,
        input(
            "gemini",
            "https://g.example.com",
            "model-stored",
            Some(KEY_A),
        ),
    )
    .await
    .unwrap();
    let env = EnvCredentialResolver::from_lookup(|name| match name {
        "LLM_PROVIDER" => Some("ollama".to_owned()),
        "LLM_MODEL" => Some("model-env".to_owned()),
        _ => None,
    })
    .unwrap();

    let without = DbCredentialResolver::new(pool.clone(), Some(keys.clone()))
        .with_fallback(CredentialsFallback::None, env.clone());
    assert_eq!(without.resolve(bare.id.as_uuid()).await.unwrap(), None);

    let with = DbCredentialResolver::new(pool.clone(), Some(keys.clone()))
        .with_fallback(CredentialsFallback::Env, env);
    let fallback = with.resolve(bare.id.as_uuid()).await.unwrap().unwrap();
    assert_eq!(fallback.provider, ProviderKind::Ollama);
    assert_eq!(fallback.model, "model-env");
    let own = with.resolve(stored.id.as_uuid()).await.unwrap().unwrap();
    assert_eq!(own.model, "model-stored");
    assert_eq!(own.api_key.expose(), KEY_A);
}

/// AC 4: a ciphertext copied into another organization's row does not decrypt there, and that
/// organization's gateway call fails `NotConfigured`; the event names the organization only.
#[tokio::test]
async fn a_ciphertext_copied_to_another_organization_never_decrypts() {
    let logs = CapturedLogs::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(logs.clone())
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let keys = keys(&[(1, 7)]);
    let a = org(&pool, "copy-a").await;
    let b = org(&pool, "copy-b").await;
    save(
        &pool,
        Some(&keys),
        &a,
        input(
            "openai-compatible",
            "https://a.example.com/v1",
            "model-a",
            Some(KEY_A),
        ),
    )
    .await
    .unwrap();
    save(
        &pool,
        Some(&keys),
        &b,
        input(
            "openai-compatible",
            "https://b.example.com/v1",
            "model-b",
            Some(KEY_B),
        ),
    )
    .await
    .unwrap();
    system_exec(
        &pool,
        "UPDATE llm_credentials SET api_key_ciphertext =
             (SELECT api_key_ciphertext FROM llm_credentials WHERE organization_id = $1)
         WHERE organization_id = $2",
        a.id,
        b.id,
    )
    .await;

    let resolver = DbCredentialResolver::new(pool.clone(), Some(keys.clone()));
    assert_eq!(resolver.resolve(b.id.as_uuid()).await.unwrap(), None);
    let provider = RecordingProvider::new(ProviderKind::OpenAiCompatible);
    let gateway = gateway(resolver.clone(), std::slice::from_ref(&provider));
    assert!(matches!(
        call(&gateway, b.id).await,
        Err(LlmError::NotConfigured)
    ));
    // The owner of the ciphertext still works; nothing reached the provider for `b`.
    call(&gateway, a.id).await.unwrap();
    assert!(
        provider
            .seen()
            .iter()
            .all(|config| config.model == "model-a")
    );

    // What reads and sweeps ask about: configured, with a key that cannot be used.
    system_exec(
        &pool,
        "UPDATE llm_credentials SET embedding_model = 'model-embed'
         WHERE organization_id IN ($1, $2)",
        a.id,
        b.id,
    )
    .await;
    for (organization, usable) in [(a.id, true), (b.id, false)] {
        let mut tx = ats_core::testing::tenant_tx(&pool, organization).await;
        let support = resolver.embedding_support(&mut tx, false).await.unwrap();
        assert_eq!(
            matches!(support, EmbeddingSupport::Configured(_)),
            usable,
            "{support:?}"
        );
        assert_eq!(matches!(support, EmbeddingSupport::Unusable(_)), !usable);
    }

    // Without any key configured, a stored key resolves nothing either.
    let unkeyed = DbCredentialResolver::new(pool.clone(), None);
    assert_eq!(unkeyed.resolve(a.id.as_uuid()).await.unwrap(), None);

    let text = logs.contents();
    assert!(text.contains("llm_credentials.decrypt_failed"), "{text}");
    assert!(text.contains(&b.id.to_string()), "{text}");
    assert!(
        text.contains("reason=\"rejected\"") || text.contains("reason=rejected"),
        "{text}"
    );
    for key in [KEY_A, KEY_B] {
        assert!(!text.contains(key), "{text}");
    }
}

/// AC 5 (core): without encryption keys a submitted key is refused before anything is written;
/// a provider that needs a key gets `api_key.required` when none is submitted or stored; an
/// omitted key keeps the stored one.
#[tokio::test]
async fn saving_never_stores_a_key_in_clear() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let a = org(&pool, "save-a").await;

    let refused = save(
        &pool,
        None,
        &a,
        input("anthropic", "https://a.example.com", "m", Some(KEY_A)),
    )
    .await;
    assert!(matches!(refused, Err(SaveError::EncryptionNotConfigured)));
    assert!(raw_rows(&pool).await.is_empty());

    let missing = save(
        &pool,
        None,
        &a,
        input("anthropic", "https://a.example.com", "m", None),
    )
    .await;
    match missing {
        Err(SaveError::Invalid(issues)) => assert_eq!(issues[0].code, "api_key.required"),
        other => panic!("{other:?}"),
    }
    assert!(raw_rows(&pool).await.is_empty());

    // A provider without a key needs no encryption.
    let local = save(
        &pool,
        None,
        &a,
        input("ollama", "http://127.0.0.1:11434", "llama", None),
    )
    .await
    .unwrap();
    assert_eq!(local.api_key_ciphertext, None);
    assert_eq!(local.updated_by, a.owner);
    assert_eq!(local.updated_at, now());

    let keys = keys(&[(1, 7)]);
    let with_key = save(
        &pool,
        Some(&keys),
        &a,
        input("anthropic", "https://a.example.com", "m2", Some(KEY_A)),
    )
    .await
    .unwrap();
    let ciphertext = with_key.api_key_ciphertext.clone().unwrap();
    let kept = save(
        &pool,
        Some(&keys),
        &a,
        input("anthropic", "https://a.example.com", "m3", None),
    )
    .await
    .unwrap();
    assert_eq!(kept.api_key_ciphertext, Some(ciphertext));
    assert_eq!(kept.model, "m3");
    assert!(!format!("{kept:?}").contains("api_key_ciphertext: Some"));
}

/// ADR 0003 §6: the API refuses to start when a stored key names an unconfigured key version.
#[tokio::test]
async fn stored_key_versions_must_all_be_configured() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    assert!(
        llm_credentials::stored_key_versions(&pool)
            .await
            .unwrap()
            .is_empty()
    );
    llm_credentials::check_stored_key_versions(&pool, None)
        .await
        .unwrap();

    let a = org(&pool, "versions-a").await;
    let old = keys(&[(3, 1)]);
    save(
        &pool,
        Some(&old),
        &a,
        input("anthropic", "https://a.example.com", "m", Some(KEY_A)),
    )
    .await
    .unwrap();
    assert_eq!(
        llm_credentials::stored_key_versions(&pool).await.unwrap(),
        std::collections::BTreeSet::from([3u32])
    );
    llm_credentials::check_stored_key_versions(&pool, Some(&old))
        .await
        .unwrap();
    llm_credentials::check_stored_key_versions(&pool, Some(&keys(&[(4, 2), (3, 1)])))
        .await
        .unwrap();
    for configured in [None, Some(keys(&[(4, 2)]))] {
        match llm_credentials::check_stored_key_versions(&pool, configured.as_deref()).await {
            Err(StoredKeyCheckError::Missing(MissingKeyVersion { version: 3 })) => {}
            other => panic!("{other:?}"),
        }
    }
}

/// REL-01: with row-level security opened, each repository function still sees and changes
/// only the transaction's organization's row.
#[tokio::test]
async fn every_credentials_query_filters_on_the_organization() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let keys = keys(&[(1, 7)]);
    let a = org(&pool, "rel-a").await;
    let b = org(&pool, "rel-b").await;
    save(
        &pool,
        Some(&keys),
        &b,
        input("anthropic", "https://b.example.com", "model-b", Some(KEY_B)),
    )
    .await
    .unwrap();
    let b_before = raw_rows(&pool).await;

    let mut tx = testing::tenant_tx_without_row_level_security(&pool, a.id).await;
    assert_eq!(repo::llm_credentials::get(&mut tx).await.unwrap(), None);
    assert!(!repo::llm_credentials::delete(&mut tx).await.unwrap());
    let fenced = repo::llm_credentials::get_for_share(&mut tx).await;
    assert_eq!(fenced.unwrap(), None);
    let valid =
        llm_credentials::validate(input("ollama", "http://127.0.0.1:11434", "model-a", None))
            .unwrap();
    let saved = llm_credentials::save(&mut tx, Some(&keys), valid, a.owner, now())
        .await
        .unwrap();
    assert_eq!(saved.model, "model-a");
    assert_eq!(
        repo::llm_credentials::get(&mut tx)
            .await
            .unwrap()
            .unwrap()
            .model,
        "model-a"
    );
    assert!(repo::llm_credentials::delete(&mut tx).await.unwrap());
    tx.commit().await.unwrap();
    assert_eq!(
        raw_rows(&pool).await,
        b_before,
        "another organization's row changed"
    );

    let ran = testing::recorded_queries();
    for query in repo::llm_credentials::QUERIES {
        assert!(ran.contains(query), "not exercised by this test:\n{query}");
    }
}

/// ATS-001 S9c: the stored key of a configuration with `KEY_A`, as the resolver hands it out.
async fn resolved(pool: &PgPool, keys: &Arc<SecretKeys>, org: &Org) -> ProviderConfig {
    DbCredentialResolver::new(pool.clone(), Some(keys.clone()))
        .resolve(org.id.as_uuid())
        .await
        .unwrap()
        .unwrap()
}

fn endpoint(provider: &str, base_url: Option<&str>, key: Option<&str>) -> CredentialsInput {
    CredentialsInput {
        provider: provider.to_owned(),
        base_url: base_url.map(str::to_owned),
        model: "model-a".to_owned(),
        embedding_model: Some("model-a-embed".to_owned()),
        api_key: key.map(|key| Secret::new(key.to_owned())),
    }
}

/// S9c AC 1: a `provider` or `base_url` change (added, removed, or changed) without a key
/// fails `api_key.required` for a provider that needs one, and the stored row is unchanged.
#[tokio::test]
async fn changing_the_endpoint_without_a_key_requires_one() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let keys = keys(&[(1, 7)]);
    let with_url = org(&pool, "endpoint-with-url").await;
    let without_url = org(&pool, "endpoint-without-url").await;
    let stored_url = Some("https://a.example.com/v1");
    save(
        &pool,
        Some(&keys),
        &with_url,
        endpoint("openai-compatible", stored_url, Some(KEY_A)),
    )
    .await
    .unwrap();
    save(
        &pool,
        Some(&keys),
        &without_url,
        endpoint("anthropic", None, Some(KEY_B)),
    )
    .await
    .unwrap();
    let before = raw_rows(&pool).await;

    let cases = [
        // `base_url` changed to a host the caller controls.
        (
            &with_url,
            endpoint(
                "openai-compatible",
                Some("https://attacker.example.net/v1"),
                None,
            ),
        ),
        // `base_url` removed: the provider's default endpoint.
        (&with_url, endpoint("openai-compatible", None, None)),
        // Another provider, same `base_url`.
        (&with_url, endpoint("anthropic", stored_url, None)),
        (&with_url, endpoint("gemini", stored_url, None)),
        // `base_url` added where none was stored.
        (
            &without_url,
            endpoint("anthropic", Some("https://attacker.example.net"), None),
        ),
        // Another provider at its default endpoint.
        (&without_url, endpoint("openai-compatible", None, None)),
    ];
    for (org, input) in cases {
        let described = format!("{input:?}");
        match save(&pool, Some(&keys), org, input).await {
            Err(SaveError::Invalid(issues)) => {
                assert_eq!(
                    issues,
                    [llm_credentials::key_required_issue()],
                    "{described}"
                );
            }
            other => panic!("{described}: {other:?}"),
        }
        assert_eq!(raw_rows(&pool).await, before, "{described}");
    }
    // Without encryption keys the answer is the same: nothing is encrypted.
    let unkeyed = save(
        &pool,
        None,
        &with_url,
        endpoint("openai-compatible", Some("https://other.example.com"), None),
    )
    .await;
    assert!(matches!(unkeyed, Err(SaveError::Invalid(_))), "{unkeyed:?}");
    assert_eq!(raw_rows(&pool).await, before);
    assert_eq!(
        resolved(&pool, &keys, &with_url).await.api_key.expose(),
        KEY_A
    );
    assert_eq!(
        resolved(&pool, &keys, &without_url).await.api_key.expose(),
        KEY_B
    );
}

/// S9c AC 2: the same change to `ollama` without a key succeeds and removes the stored key; the
/// next gateway call receives an empty key.
#[tokio::test]
async fn changing_the_endpoint_to_a_keyless_provider_removes_the_key() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let keys = keys(&[(1, 7)]);
    let a = org(&pool, "endpoint-ollama").await;
    let b = org(&pool, "endpoint-ollama-url").await;
    for (org, provider) in [(&a, "openai-compatible"), (&b, "ollama")] {
        save(
            &pool,
            Some(&keys),
            org,
            endpoint(provider, Some("https://a.example.com/v1"), Some(KEY_A)),
        )
        .await
        .unwrap();
    }

    // `a` changes provider; `b` stays on `ollama` and changes `base_url`.
    let new_url = "http://ollama.internal:11434";
    for (org, provider) in [(&a, "ollama"), (&b, "ollama")] {
        let saved = save(
            &pool,
            Some(&keys),
            org,
            endpoint(provider, Some(new_url), None),
        )
        .await
        .unwrap();
        assert_eq!(saved.provider, ProviderKind::Ollama);
        assert_eq!(saved.base_url.as_deref(), Some(new_url));
        assert_eq!(saved.api_key_ciphertext, None);
        let mut tx = testing::tenant_tx(&pool, org.id).await;
        let stored = repo::llm_credentials::get(&mut tx).await.unwrap().unwrap();
        tx.commit().await.unwrap();
        assert_eq!(stored.api_key_ciphertext, None);
    }

    let ollama = RecordingProvider::new(ProviderKind::Ollama);
    let gateway = gateway(
        DbCredentialResolver::new(pool.clone(), Some(keys.clone())),
        std::slice::from_ref(&ollama),
    );
    call(&gateway, a.id).await.unwrap();
    call(&gateway, b.id).await.unwrap();
    let seen = ollama.seen();
    assert_eq!(seen.len(), 2);
    for config in &seen {
        assert_eq!(config.provider, ProviderKind::Ollama);
        assert_eq!(config.base_url.as_deref(), Some(new_url));
        assert_eq!(config.api_key.expose(), "");
    }
    let rows = raw_rows(&pool).await.join("\n");
    assert!(!rows.contains(&hex::encode(KEY_A)), "{rows}");
}

/// S9c AC 3: the same change with a new key stores the new key.
#[tokio::test]
async fn changing_the_endpoint_with_a_key_stores_the_new_key() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let keys = keys(&[(1, 7)]);
    let a = org(&pool, "endpoint-new-key").await;
    save(
        &pool,
        Some(&keys),
        &a,
        endpoint(
            "openai-compatible",
            Some("https://a.example.com/v1"),
            Some(KEY_A),
        ),
    )
    .await
    .unwrap();
    for (provider, base_url, key) in [
        ("openai-compatible", Some("https://b.example.com/v1"), KEY_B),
        ("anthropic", None, KEY_A),
        ("gemini", Some("https://g.example.com"), KEY_B),
    ] {
        save(
            &pool,
            Some(&keys),
            &a,
            endpoint(provider, base_url, Some(key)),
        )
        .await
        .unwrap();
        let config = resolved(&pool, &keys, &a).await;
        assert_eq!(config.provider.as_str(), provider);
        assert_eq!(config.base_url.as_deref(), base_url);
        assert_eq!(config.api_key.expose(), key);
    }
}

/// S9c AC 4: a save that changes neither `provider` nor `base_url` (after normalization) keeps
/// the stored key when none is submitted.
#[tokio::test]
async fn keeping_the_endpoint_keeps_the_key() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let keys = keys(&[(1, 7)]);
    let a = org(&pool, "endpoint-same").await;
    let b = org(&pool, "endpoint-same-default").await;
    save(
        &pool,
        Some(&keys),
        &a,
        endpoint("anthropic", Some("https://a.example.com/v1"), Some(KEY_A)),
    )
    .await
    .unwrap();
    save(
        &pool,
        Some(&keys),
        &b,
        endpoint("gemini", None, Some(KEY_B)),
    )
    .await
    .unwrap();
    let stored_key = |rows: Vec<String>| -> Vec<serde_json::Value> {
        rows.iter()
            .map(|row| {
                serde_json::from_str::<serde_json::Value>(row).unwrap()["api_key_ciphertext"]
                    .clone()
            })
            .collect()
    };
    let before = stored_key(raw_rows(&pool).await);

    let same_a = [
        Some(" https://a.example.com/v1 "),
        Some("https://a.example.com/v1/"),
        Some("  https://a.example.com/v1/  "),
        Some("https://a.example.com/v1"),
    ];
    for (i, base_url) in same_a.into_iter().enumerate() {
        let mut input = endpoint("anthropic", base_url, None);
        input.model = format!("model-{i}");
        input.embedding_model = (i % 2 == 0).then(|| format!("embed-{i}"));
        let saved = save(&pool, Some(&keys), &a, input).await.unwrap();
        assert_eq!(saved.base_url.as_deref(), Some("https://a.example.com/v1"));
        assert_eq!(saved.model, format!("model-{i}"));
        let config = resolved(&pool, &keys, &a).await;
        assert_eq!(config.api_key.expose(), KEY_A, "{base_url:?}");
    }
    // No `base_url` before and none now, given as absent or blank.
    for base_url in [None, Some("   "), Some("")] {
        let mut input = endpoint("gemini", base_url, None);
        input.model = "model-b2".to_owned();
        save(&pool, Some(&keys), &b, input).await.unwrap();
        assert_eq!(resolved(&pool, &keys, &b).await.api_key.expose(), KEY_B);
    }
    assert_eq!(stored_key(raw_rows(&pool).await), before);
}

/// Two accounts with the same provider, endpoint, model, and dimensions are two configurations:
/// a warm cache of the first is not read, and a refresh in flight does not commit.
#[tokio::test]
async fn a_change_of_the_account_changes_the_embedding_configuration() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let org = org(&pool, "acme").await;
    let keys = keys(&[(1, 7)]);
    let resolver = DbCredentialResolver::new(pool.clone(), Some(keys.clone()));
    let digest = async || {
        let mut tx = testing::tenant_tx(&pool, org.id).await;
        let configuration = resolver.embedding_configuration(&mut tx).await.unwrap();
        tx.commit().await.unwrap();
        configuration.map(|c| c.digest(8))
    };
    let store = async |key: Option<&str>, model: &str| {
        let input = input("openai-compatible", "https://llm.example.com", model, key);
        save(&pool, Some(&keys), &org, input).await.unwrap();
    };
    assert_eq!(digest().await, None);
    store(Some(KEY_A), "m").await;
    let first = digest().await.unwrap();
    // A save that keeps the key and the endpoint keeps the account.
    store(None, "m").await;
    assert_eq!(digest().await.unwrap(), first);
    store(Some(KEY_B), "m").await;
    let second = digest().await.unwrap();
    assert_ne!(first, second);
    // What a call captured is what a reader computes.
    let config = resolver.resolve(org.id.as_uuid()).await.unwrap().unwrap();
    assert_eq!(
        EmbeddingConfiguration::of(&config).unwrap().digest(8),
        second
    );

    let mut tx = testing::tenant_tx(&pool, org.id).await;
    assert!(repo::llm_credentials::delete(&mut tx).await.unwrap());
    tx.commit().await.unwrap();
    store(Some(KEY_B), "m").await;
    assert_ne!(digest().await.unwrap(), second);
}

/// The fence holds back the first save of an organization, which has no row to lock, as well as
/// a later save.
#[tokio::test]
async fn a_change_of_the_configuration_waits_for_the_fence() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let org = org(&pool, "acme").await;
    let keys = keys(&[(1, 7)]);
    let resolver = DbCredentialResolver::new(pool.clone(), Some(keys.clone()));
    for key in [KEY_A, KEY_B] {
        let mut fenced = testing::tenant_tx(&pool, org.id).await;
        resolver
            .lock_embedding_configuration(&mut fenced)
            .await
            .unwrap();
        let mut writer =
            testing::guarded_tenant_tx(&pool, org.id, Duration::from_millis(100)).await;
        let valid = llm_credentials::validate(input(
            "openai-compatible",
            "https://llm.example.com",
            "m",
            Some(key),
        ))
        .unwrap();
        let blocked =
            llm_credentials::save(&mut writer, Some(&keys), valid, org.owner, now()).await;
        assert!(matches!(blocked, Err(SaveError::Db(_))), "{blocked:?}");
        drop(writer);
        fenced.commit().await.unwrap();
        save(
            &pool,
            Some(&keys),
            &org,
            input(
                "openai-compatible",
                "https://llm.example.com",
                "m",
                Some(key),
            ),
        )
        .await
        .unwrap();
    }
}
