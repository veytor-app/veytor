//! No text of a search reaches a log or an audit row (spec §9 S1 item 3). It has a test binary
//! of its own, because `tracing` caches per process whether a callsite is wanted.

mod talent_world;

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ats_core::ai::{
    EnvCredentialResolver, FakeProvider, GatewaySettings, InMemoryUsageStore, LlmGateway,
    ManualClock,
};
use ats_core::country_packs::CountryCode;
use ats_core::cursor::Sealer;
use ats_core::geo::FixturePostalGeocoder;
use ats_core::llm_credentials::{CredentialsFallback, DbCredentialResolver};
use ats_core::privacy::audit::Actor;
use ats_core::talent::jobs::TalentAi;
use ats_core::talent::page::{PageRequest, SearchFilter, TalentSearch};
use ats_core::talent::query_embedding::QueryEmbeddings;
use ats_core::talent::settings::SearchSettings;
use talent_world::{Profile, World, now, world};
use uuid::Uuid;

fn search(w: &World, fake: &Arc<FakeProvider>) -> TalentSearch {
    let env = EnvCredentialResolver::from_lookup(|name| match name {
        "LLM_PROVIDER" => Some("fake".to_owned()),
        "LLM_MODEL" => Some("fake-model".to_owned()),
        "LLM_EMBEDDING_MODEL" => Some("fake-embed".to_owned()),
        _ => None,
    })
    .expect("a fake provider");
    let credentials = Arc::new(
        DbCredentialResolver::new(w.pool.clone(), None)
            .with_fallback(CredentialsFallback::Env, env),
    );
    let clock = Arc::new(ManualClock::new(now()));
    let gateway = LlmGateway::new(
        GatewaySettings::default(),
        credentials.clone(),
        Arc::new(InMemoryUsageStore::default()),
        clock.clone(),
    )
    .with_provider(fake.clone())
    .with_authorization_pool(w.pool.clone());
    TalentSearch {
        pool: w.pool.clone(),
        embeddings: QueryEmbeddings {
            pool: w.pool.clone(),
            ai: Some(TalentAi {
                gateway,
                credentials,
            }),
            lock_timeout: Duration::from_secs(30),
        },
        geocoder: Arc::new(FixturePostalGeocoder),
        settings: SearchSettings {
            sealer: Sealer::new(&[7; 32], None),
            ..SearchSettings::ephemeral()
        },
        clock,
        lock_timeout: Duration::from_secs(30),
    }
}

#[derive(Clone, Default)]
struct CapturedLogs(Arc<Mutex<Vec<u8>>>);

impl Write for CapturedLogs {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("the logs").extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CapturedLogs {
    type Writer = Self;

    fn make_writer(&'a self) -> Self {
        self.clone()
    }
}

#[tokio::test]
async fn no_text_of_a_search_is_logged_or_audited() {
    let w = world().await;
    w.profile(Profile {
        words: "rust engineer",
        ..Profile::default()
    })
    .await;
    let logs = CapturedLogs::default();
    let _guard = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_writer(logs.clone())
            .finish(),
    );
    let fake = Arc::new(FakeProvider::new());
    let service = search(&w, &fake);
    let with_chip = SearchFilter {
        skills: vec!["canaryskill".to_owned()],
        ..SearchFilter::default()
    };
    let mut found = None;
    for filter in [&with_chip, &SearchFilter::default()] {
        let page = service
            .search(PageRequest {
                organization_id: w.org,
                business_unit_id: w.unit,
                country: CountryCode::parse("BR").expect("a country"),
                distance_unit: ats_core::country_packs::DistanceUnit::Km,
                actor: Actor::User(w.owner),
                semantic_text: "engineer canaryword",
                filter,
                cursor: None,
                limit: 25,
                request_id: Uuid::new_v4().to_string(),
                trace_id: None,
            })
            .await
            .expect("a page");
        found = Some(page);
    }
    let found = found.expect("two pages");

    assert_eq!(found.hits.len(), 1);
    let logged = String::from_utf8(logs.0.lock().expect("the logs").clone()).expect("UTF-8");
    assert!(logged.contains("talent_search_branch_rows"), "{logged}");
    assert!(!logged.contains("canary"), "{logged}");
    let mut tx = w.raw().await;
    let details: Vec<String> = sqlx::query_scalar("SELECT details::text FROM audit_logs")
        .fetch_all(&mut *tx)
        .await
        .expect("details");
    assert!(details.iter().all(|row| !row.contains("canary")));
}
