//! The embedding of a search's text: cached per unit and configuration, and never a reason to
//! fail the search (spec §§5.4 and 7.2; ADR 0012 section 2).

use std::sync::Arc;
use std::time::Duration;

use ats_core::ai::{
    EnvCredentialResolver, FakeProvider, GatewaySettings, InMemoryUsageStore, LlmError, LlmGateway,
    ManualClock, ProviderKind,
};
use ats_core::auth::OrgRole;
use ats_core::db;
use ats_core::ids::{BusinessUnitId, OrganizationId};
use ats_core::llm_credentials::{
    self, CredentialsFallback, CredentialsInput, DbCredentialResolver,
};
use ats_core::secret::Secret;
use ats_core::secrets::{SecretKeys, test_key_entry};
use ats_core::talent::jobs::TalentAi;
use ats_core::talent::query_embedding::{QueryEmbeddings, QueryRequest};
use ats_core::testing::{self, TestDatabase};
use jiff::Timestamp;
use sqlx::PgPool;
use uuid::Uuid;

fn start() -> Timestamp {
    "2026-07-28T10:00:00Z".parse().expect("a timestamp")
}

struct World {
    _db: TestDatabase,
    pool: PgPool,
    org: OrganizationId,
    unit: BusinessUnitId,
    fake: Arc<FakeProvider>,
    embeddings: QueryEmbeddings,
}

async fn world() -> World {
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    let (org, unit) = testing::create_organization(&pool, "acme").await;
    testing::insert_user(&pool, org, "owner@acme.test", OrgRole::Owner, None).await;
    let fake = Arc::new(FakeProvider::new());
    let embeddings = embeddings(&pool, &fake, "fake-embed");
    World {
        _db: test_db,
        pool,
        org,
        unit,
        fake,
        embeddings,
    }
}

fn embeddings(pool: &PgPool, fake: &Arc<FakeProvider>, model: &'static str) -> QueryEmbeddings {
    let env = EnvCredentialResolver::from_lookup(|name| match name {
        "LLM_PROVIDER" => Some("fake".to_owned()),
        "LLM_MODEL" => Some("fake-model".to_owned()),
        "LLM_EMBEDDING_MODEL" => Some(model.to_owned()),
        _ => None,
    })
    .expect("a fake provider");
    let credentials = Arc::new(
        DbCredentialResolver::new(pool.clone(), None).with_fallback(CredentialsFallback::Env, env),
    );
    let clock = Arc::new(ManualClock::new(start()));
    let gateway = LlmGateway::new(
        GatewaySettings::default(),
        credentials.clone(),
        Arc::new(InMemoryUsageStore::default()),
        clock,
    )
    .with_provider(fake.clone())
    .with_authorization_pool(pool.clone());
    QueryEmbeddings {
        pool: pool.clone(),
        ai: Some(TalentAi {
            gateway,
            credentials,
        }),
        lock_timeout: Duration::from_secs(5),
    }
}

impl World {
    fn request<'a>(&self, unit: BusinessUnitId, text: &'a str) -> QueryRequest<'a> {
        QueryRequest {
            organization_id: self.org,
            business_unit_id: unit,
            text,
            request_id: Uuid::new_v4().to_string(),
            now: start(),
        }
    }

    async fn embed(&self, unit: BusinessUnitId, text: &str) -> (Vec<f32>, bool) {
        let found = self
            .embeddings
            .embed(self.request(unit, text))
            .await
            .expect("database")
            .expect("an embedding");
        (found.values, found.input_tokens.is_none())
    }
}

#[tokio::test]
async fn a_second_search_reads_the_cache_and_sends_nothing() {
    let w = world().await;

    let (first, first_cached) = w.embed(w.unit, "rust developer").await;
    let (second, second_cached) = w.embed(w.unit, "rust developer").await;

    assert!(!first_cached);
    assert!(second_cached);
    assert_eq!(first, second);
    let sent = w.fake.embed_requests();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].purpose, "talent.query_embed");
}

#[tokio::test]
async fn each_unit_has_its_own_entry() {
    let w = world().await;
    let other = testing::create_business_unit(&w.pool, w.org, "other").await;

    w.embed(w.unit, "rust developer").await;
    let (_, cached) = w.embed(other, "rust developer").await;

    assert!(!cached);
    assert_eq!(w.fake.embed_requests().len(), 2);
}

#[tokio::test]
async fn another_configuration_does_not_read_a_warm_entry() {
    let w = world().await;
    w.embed(w.unit, "rust developer").await;
    let changed = embeddings(&w.pool, &w.fake, "another-embed");

    let found = changed
        .embed(w.request(w.unit, "rust developer"))
        .await
        .expect("database")
        .expect("an embedding");

    assert!(found.input_tokens.is_some());
    assert_eq!(found.model, "another-embed");
    assert_eq!(w.fake.embed_requests().len(), 2);
}

/// Two accounts with the same provider, endpoint, model and dimensions may embed differently,
/// so a change of account is a new configuration: no warm entry and no old vector serves it.
#[tokio::test]
async fn another_account_with_the_same_public_configuration_does_not_read_a_warm_entry() {
    let mut w = world().await;
    let keys =
        Arc::new(SecretKeys::parse(&Secret::new(test_key_entry(1, 7))).expect("a secret key"));
    w.fake = Arc::new(FakeProvider::new().answering_as(ProviderKind::OpenAiCompatible));
    let credentials = Arc::new(DbCredentialResolver::new(
        w.pool.clone(),
        Some(keys.clone()),
    ));
    let gateway = LlmGateway::new(
        GatewaySettings::default(),
        credentials.clone(),
        Arc::new(InMemoryUsageStore::default()),
        Arc::new(ManualClock::new(start())),
    )
    .with_provider(w.fake.clone())
    .with_authorization_pool(w.pool.clone());
    w.embeddings.ai = Some(TalentAi {
        gateway,
        credentials,
    });
    let owner = testing::insert_user(&w.pool, w.org, "admin@acme.test", OrgRole::Owner, None).await;
    let use_account = async |api_key: &str| {
        let valid = llm_credentials::validate(CredentialsInput {
            provider: "openai-compatible".to_owned(),
            base_url: Some("https://llm.example.test/v1".to_owned()),
            model: "model".to_owned(),
            embedding_model: Some("embed".to_owned()),
            api_key: Some(Secret::new(api_key.to_owned())),
        })
        .expect("a configuration");
        let mut tx = testing::tenant_tx(&w.pool, w.org).await;
        llm_credentials::save(&mut tx, Some(&keys), valid, owner, start())
            .await
            .expect("save");
        tx.commit().await.expect("commit");
    };
    let search = async || {
        w.embeddings
            .embed(w.request(w.unit, "rust developer"))
            .await
            .expect("database")
            .expect("an embedding")
    };

    use_account("first-account").await;
    let first = search().await;
    assert!(search().await.input_tokens.is_none(), "the entry is warm");

    use_account("second-account").await;
    let second = search().await;

    assert!(
        second.input_tokens.is_some(),
        "the provider was asked again"
    );
    assert_eq!(
        (&second.model, second.values.len()),
        (&first.model, first.values.len())
    );
    // The search statement compares a query only with stored vectors of its digest.
    assert_ne!(second.config_digest, first.config_digest);
    assert_eq!(w.fake.embed_requests().len(), 2);
}

#[tokio::test]
async fn a_provider_failure_or_no_provider_leaves_no_embedding() {
    let mut w = world().await;
    w.fake.script_embed_failure(LlmError::AuthenticationFailed);

    let failed = w.embeddings.embed(w.request(w.unit, "rust")).await;
    assert!(failed.expect("database").is_none());

    w.embeddings.ai = None;
    let unconfigured = w.embeddings.embed(w.request(w.unit, "rust")).await;
    assert!(unconfigured.expect("database").is_none());
}
