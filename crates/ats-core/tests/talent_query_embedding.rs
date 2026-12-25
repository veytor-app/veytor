//! The embedding of a search's text: cached per unit and configuration, and never a reason to
//! fail the search (spec §§5.4 and 7.2; ADR 0012 section 2).

use std::sync::Arc;
use std::time::Duration;

use ats_core::ai::{
    EnvCredentialResolver, FakeProvider, GatewaySettings, InMemoryUsageStore, LlmError, LlmGateway,
    ManualClock,
};
use ats_core::auth::OrgRole;
use ats_core::db;
use ats_core::ids::{BusinessUnitId, OrganizationId};
use ats_core::llm_credentials::{CredentialsFallback, DbCredentialResolver};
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
