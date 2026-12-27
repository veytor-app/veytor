//! The talent profile index (talent pool search spec §§6.1, 7.7 and 9 S1; ADR 0012 sections 1
//! and 5): the refresh and its triggers, the purge, the backfill, erasure and export.

use std::sync::Arc;
use std::time::Duration;

use ats_core::ai::{
    Clock, EmbedStep, EnvCredentialResolver, FakeProvider, GatewaySettings, InMemoryUsageStore,
    LlmGateway, ManualClock, ProviderKind,
};
use ats_core::auth::{OrgRole, sessions};

use ats_core::ai::LlmError;
use ats_core::candidates::ValidCandidate;
use ats_core::country_packs::Purpose;
use ats_core::country_packs::{CountryCode, NoticeLocale};
use ats_core::db;
use ats_core::geo::TsvPostalGeocoder;
use ats_core::ids::{BusinessUnitId, CandidateId, OrganizationId, UserId};
use ats_core::llm_credentials::{
    self, CredentialsFallback, CredentialsInput, DbCredentialResolver,
};
use ats_core::privacy::ExportAudience;
use ats_core::privacy::ai_audit;
use ats_core::privacy::consents::ConsentAction;
use ats_core::privacy::registry::{CandidateRef, CurrentKeys, PROVIDERS};
use ats_core::repo;
use ats_core::resumes::hooks::Hooks;
use ats_core::resumes::profile::Month;
use ats_core::secret::Secret;
use ats_core::secrets::{SecretKeys, test_key_entry};
use ats_core::talent::hnsw::IndexPolicy;
use ats_core::talent::jobs::{
    BACKFILL_BATCH, BACKFILL_DELAY, DEFAULT_REPAIR_BATCH, INDEX_VERSION, TalentAi, TalentJobs,
};
use ats_core::talent::queue::{
    BACKFILL_QUEUE, BackfillInput, MAINTAIN_QUEUE, MaintainInput, PURGE_QUEUE, PurgeTalentInput,
    REFRESH_QUEUE, RefreshInput,
};
use ats_core::talent::sanitize;
use ats_core::testing::ai_feature::append_consent;
use ats_core::testing::resumes::RecordingResumeQueue;
use ats_core::testing::{self, TestDatabase};
use jiff::{SignedDuration, Timestamp};
use sqlx::{PgPool, Postgres, Transaction};
use tokio::sync::Notify;
use uuid::Uuid;

fn start() -> Timestamp {
    "2026-07-28T10:00:00Z".parse().expect("a timestamp")
}

const PARSED: &str = r#"{"version":1,"positions":[{"title":"Rust Engineer","employer":"Initech",
"start":"2020-01","end":"2024-01"}],"skills":[{"name":"PostgreSQL"}]}"#;

struct World {
    _db: TestDatabase,
    pool: PgPool,
    org: OrganizationId,
    unit: BusinessUnitId,
    candidate: CandidateId,
    owner: UserId,
    clock: Arc<ManualClock>,
    fake: Arc<FakeProvider>,
    jobs: TalentJobs,
}

/// A candidate with a succeeded parse and no consent yet.
async fn world() -> World {
    world_with(FakeProvider::new(), None).await
}

async fn world_with(fake: FakeProvider, secret_keys: Option<Arc<SecretKeys>>) -> World {
    world_limited(fake, secret_keys, u32::MAX, u64::MAX / 4)
        .await
        .0
}

/// A world with the AI limits of the gateway, and the usage it records.
async fn world_limited(
    fake: FakeProvider,
    secret_keys: Option<Arc<SecretKeys>>,
    rate_per_minute: u32,
    monthly_token_budget: u64,
) -> (World, Arc<InMemoryUsageStore>) {
    let usage = Arc::new(InMemoryUsageStore::default());
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    let (org, unit) = testing::create_organization(&pool, "acme").await;
    let user = testing::insert_user(&pool, org, "owner@acme.test", OrgRole::Owner, None).await;
    let candidate = testing::insert_candidate(
        &pool,
        org,
        unit,
        user,
        "Ana Souza",
        "ana@acme.test",
        start(),
    )
    .await;
    let clock =
        Arc::new(ManualClock::new(start()).holding(GatewaySettings::default().request_timeout));
    let fake = Arc::new(fake);
    let env = EnvCredentialResolver::from_lookup(|name| match name {
        "LLM_PROVIDER" => Some("fake".to_owned()),
        "LLM_MODEL" => Some("fake-model".to_owned()),
        "LLM_EMBEDDING_MODEL" => Some("fake-embed".to_owned()),
        _ => None,
    })
    .expect("a fake provider");
    let credentials = Arc::new(
        DbCredentialResolver::new(pool.clone(), secret_keys)
            .with_fallback(CredentialsFallback::Env, env),
    );
    let settings = GatewaySettings {
        rate_per_minute,
        monthly_token_budget,
        ..GatewaySettings::default()
    };
    let gateway = LlmGateway::new(settings, credentials.clone(), usage.clone(), clock.clone())
        .with_provider(fake.clone())
        .with_authorization_pool(pool.clone());
    let jobs = TalentJobs {
        pool: pool.clone(),
        keys: testing::digest_keys(),
        ai: Some(TalentAi {
            gateway,
            credentials,
        }),
        geocoder: Arc::new(TsvPostalGeocoder::default()),
        clock: clock.clone(),
        lock_timeout: Duration::from_secs(5),
        repair_batch: DEFAULT_REPAIR_BATCH,
        index_policy: IndexPolicy::default(),
    };
    let w = World {
        _db: test_db,
        pool,
        org,
        unit,
        candidate,
        owner: user,
        clock,
        fake,
        jobs,
    };
    w.parse().await;
    (w, usage)
}

impl World {
    /// A resume and its succeeded parse, read under an `ai_scoring` grant that the parse names.
    async fn parse(&self) {
        let grant = self
            .consent(Purpose::AiScoring, ConsentAction::Granted)
            .await;
        self.insert_parse(grant, PARSED).await;
    }

    /// A newer resume of the candidate, parsed under `grant`.
    async fn insert_parse(&self, grant: Uuid, profile: &str) -> Uuid {
        let (document, parse) = (Uuid::new_v4(), Uuid::new_v4());
        let mut tx = self.raw().await;
        sqlx::query(
            "INSERT INTO candidate_documents (id, organization_id, business_unit_id,
                 candidate_id, kind, object_key, content_kind, size_bytes, sha256, created_at,
                 channel)
             VALUES ($1, $2, $3, $4, 'resume', 'key/' || $1::uuid, 'pdf', 10, repeat('a', 64),
                 now(), 'staff_upload')",
        )
        .bind(document)
        .bind(self.org.as_uuid())
        .bind(self.unit.as_uuid())
        .bind(self.candidate.as_uuid())
        .execute(&mut *tx)
        .await
        .expect("a document");
        sqlx::query(
            "INSERT INTO resume_parses (id, organization_id, business_unit_id, candidate_id,
                 document_id, status, extractor, parser_version, source_text, source_text_sha256,
                 parsed_profile_json, consent_grant_id, received_on, created_at)
             VALUES ($1, $2, $3, $4, $5, 'succeeded', 'pdf_text', 'rp1', 'Rust engineer',
                 sha256('Rust engineer'), $6::jsonb, $7, '2026-07-01', now())",
        )
        .bind(parse)
        .bind(self.org.as_uuid())
        .bind(self.unit.as_uuid())
        .bind(self.candidate.as_uuid())
        .bind(document)
        .bind(profile)
        .bind(grant)
        .execute(&mut *tx)
        .await
        .expect("a parse");
        tx.commit().await.expect("commit");
        parse
    }

    /// The backfill of the organization, with its refreshes spread and done.
    async fn finish_backfill(&self) {
        self.jobs.start_backfills().await.expect("start");
        self.backfill().await;
        self.clock.advance(Duration::from_secs(60));
    }

    async fn maintain(&self) {
        self.jobs
            .maintain(MaintainInput {
                organization_id: self.org.as_uuid(),
            })
            .await
            .expect("maintain");
    }

    async fn backfill(&self) {
        self.jobs
            .backfill(BackfillInput {
                organization_id: self.org.as_uuid(),
                index_version: INDEX_VERSION,
                after: None,
            })
            .await
            .expect("backfill");
    }

    /// The organization's own provider account.
    async fn save_account(&self, keys: &SecretKeys, api_key: &str) {
        let valid = llm_credentials::validate(CredentialsInput {
            provider: "openai-compatible".to_owned(),
            base_url: Some("https://llm.example.test/v1".to_owned()),
            model: "model".to_owned(),
            embedding_model: Some("embed".to_owned()),
            api_key: Some(Secret::new(api_key.to_owned())),
        })
        .expect("a configuration");
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        llm_credentials::save(&mut tx, Some(keys), valid, self.owner, self.clock.now())
            .await
            .expect("save");
        tx.commit().await.expect("commit");
    }

    /// A transaction for the test's own SQL.
    async fn raw(&self) -> Transaction<'static, Postgres> {
        let mut tx = self.pool.begin().await.expect("begin");
        sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
            .execute(&mut *tx)
            .await
            .expect("system access");
        tx
    }

    async fn consent(&self, purpose: Purpose, action: ConsentAction) -> Uuid {
        // Ledger rows of one pair need distinct times.
        self.clock.advance(Duration::from_secs(1));
        append_consent(
            &self.pool,
            self.org,
            self.unit,
            self.candidate,
            purpose,
            action,
            1,
            (purpose == Purpose::TalentPool)
                .then(|| start() + SignedDuration::from_hours(24 * 365)),
            self.clock.now(),
        )
        .await
        .id
        .as_uuid()
    }

    async fn join_pool(&self) {
        self.consent(Purpose::TalentPool, ConsentAction::Granted)
            .await;
    }

    async fn refresh(&self) {
        self.jobs
            .refresh(RefreshInput {
                organization_id: self.org.as_uuid(),
                business_unit_id: self.unit.as_uuid(),
                candidate_id: self.candidate.as_uuid(),
                attempt: 0,
                refused: 0,
            })
            .await
            .expect("refresh");
    }

    async fn purge(&self) {
        self.jobs
            .purge(PurgeTalentInput {
                organization_id: self.org.as_uuid(),
                business_unit_id: self.unit.as_uuid(),
                candidate_id: self.candidate.as_uuid(),
            })
            .await
            .expect("purge");
    }

    /// The single number a statement gives.
    async fn count(&self, sql: &'static str) -> i64 {
        let mut tx = self.raw().await;
        sqlx::query_scalar(sql)
            .fetch_one(&mut *tx)
            .await
            .expect("count")
    }

    async fn single_id(&self, sql: &'static str) -> Uuid {
        let mut tx = self.raw().await;
        sqlx::query_scalar(sql)
            .fetch_one(&mut *tx)
            .await
            .expect("an ID")
    }

    async fn profiles(&self) -> i64 {
        self.count("SELECT count(*) FROM talent_profiles").await
    }

    async fn embeddings(&self) -> i64 {
        self.count("SELECT count(*) FROM talent_profile_embeddings")
            .await
    }

    async fn tasks(&self, queue: &str) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM underway.task WHERE task_queue_name = $1")
            .bind(queue)
            .fetch_one(&self.pool)
            .await
            .expect("count the tasks")
    }

    async fn staff(&self) -> ExportAudience {
        let token =
            testing::insert_session(&self.pool, self.org, self.owner, self.clock.now()).await;
        let (_, staff) = sessions::resolve(&self.pool, &token, self.clock.now())
            .await
            .expect("resolve")
            .expect("a session");
        ExportAudience::Staff(staff.expect("a staff principal"))
    }

    fn reference(&self) -> CandidateRef {
        CandidateRef {
            business_unit_id: self.unit,
            candidate_id: self.candidate,
            at: self.clock.now(),
        }
    }
}

/// Waits for the held provider call; a call that never comes fails the test.
async fn arrived(started: &Notify) {
    tokio::time::timeout(Duration::from_secs(30), started.notified())
        .await
        .expect("the provider call");
}

const AUDIT_ROWS: &str =
    "SELECT count(*) FROM ai_scoring_audit_logs WHERE feature = 'talent.profile'";

#[tokio::test]
async fn a_profile_needs_both_consents() {
    let w = world().await;
    w.refresh().await;
    assert_eq!(w.profiles().await, 0);

    w.join_pool().await;
    w.refresh().await;
    assert_eq!((w.profiles().await, w.embeddings().await), (1, 1));
    assert_eq!(w.count(AUDIT_ROWS).await, 1);
}

#[tokio::test]
async fn a_second_refresh_of_unchanged_inputs_writes_and_sends_nothing() {
    let w = world().await;
    w.join_pool().await;
    w.refresh().await;
    w.clock.advance(Duration::from_secs(60));
    const WRITTEN: &str =
        "SELECT (extract(epoch FROM refreshed_at) * 1000000)::bigint FROM talent_profiles";
    let before = w.count(WRITTEN).await;

    w.refresh().await;

    assert_eq!(w.count(WRITTEN).await, before);
    assert_eq!(w.fake.embed_requests().len(), 1);
    assert_eq!(w.count(AUDIT_ROWS).await, 1);
}

#[tokio::test]
async fn the_embedded_text_names_no_person_employer_or_contact() {
    let w = world().await;
    w.join_pool().await;
    w.refresh().await;

    // The request's `Debug` form leaves out the text.
    let sent = w
        .fake
        .embed_requests()
        .into_iter()
        .flat_map(|request| request.inputs)
        .collect::<Vec<_>>()
        .join("\n")
        .to_lowercase();
    assert!(
        sent.contains("postgresql"),
        "the skills are embedded: {sent}"
    );
    for canary in ["souza", "ana@acme.test", "initech"] {
        assert!(!sent.contains(canary), "{canary} reached the provider");
    }
}

#[tokio::test]
async fn a_withdrawal_during_the_call_stores_nothing_and_is_audited() {
    let w = world().await;
    w.join_pool().await;
    let (started, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    w.fake.script_embed(EmbedStep::Gated {
        started: started.clone(),
        release: release.clone(),
    });

    let withdraw = async {
        arrived(&started).await;
        w.consent(Purpose::TalentPool, ConsentAction::Withdrawn)
            .await;
        release.notify_one();
    };
    tokio::join!(w.refresh(), withdraw);

    assert_eq!((w.profiles().await, w.embeddings().await), (0, 0));
    assert_eq!(
        w.count("SELECT count(*) FROM audit_logs WHERE action = 'ai.discarded_consent_changed'")
            .await,
        1
    );
}

#[tokio::test]
async fn grants_enqueue_a_refresh_and_a_withdrawal_enqueues_a_purge() {
    let w = world().await;
    let refreshes = w.tasks(REFRESH_QUEUE).await;
    w.join_pool().await;
    assert_eq!(w.tasks(REFRESH_QUEUE).await, refreshes + 1);
    assert_eq!(w.tasks(PURGE_QUEUE).await, 0);

    w.consent(Purpose::AiScoring, ConsentAction::Withdrawn)
        .await;
    assert_eq!(w.tasks(PURGE_QUEUE).await, 1);
}

#[tokio::test]
async fn the_purge_removes_what_ended_grants_left_and_runs_twice() {
    let w = world().await;
    w.join_pool().await;
    w.refresh().await;
    w.purge().await;
    assert_eq!(w.profiles().await, 1, "active grants keep their profile");

    w.consent(Purpose::TalentPool, ConsentAction::Withdrawn)
        .await;
    w.purge().await;
    w.purge().await;

    assert_eq!((w.profiles().await, w.embeddings().await), (0, 0));
}

/// Withdraw, grant again, and only then the purge of the withdrawal.
#[tokio::test]
async fn a_late_purge_leaves_a_profile_of_the_new_grants_only() {
    let w = world().await;
    w.join_pool().await;
    w.refresh().await;
    w.consent(Purpose::TalentPool, ConsentAction::Withdrawn)
        .await;
    w.join_pool().await;

    w.purge().await;
    w.refresh().await;

    assert_eq!((w.profiles().await, w.embeddings().await), (1, 1));
    assert_eq!(w.fake.embed_requests().len(), 2, "embedded again");
}

#[tokio::test]
async fn simultaneous_starts_claim_one_backfill_of_an_organization() {
    let w = world().await;

    let (a, b, c) = tokio::join!(
        w.jobs.start_backfills(),
        w.jobs.start_backfills(),
        w.jobs.start_backfills(),
    );

    assert_eq!(a.unwrap() + b.unwrap() + c.unwrap(), 1);
    assert_eq!(w.tasks(BACKFILL_QUEUE).await, 1);
}

#[tokio::test]
async fn two_refreshes_of_identical_input_pay_for_one_provider_call() {
    let w = world().await;
    w.join_pool().await;
    let (started, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    w.fake.script_embed(EmbedStep::Gated {
        started: started.clone(),
        release: release.clone(),
    });

    let second = async {
        arrived(&started).await;
        w.refresh().await;
        release.notify_one();
    };
    tokio::join!(w.refresh(), second);

    assert_eq!(w.fake.embed_requests().len(), 1);
    assert_eq!(w.embeddings().await, 1);
}

#[tokio::test]
async fn the_export_says_whether_the_candidate_is_in_the_pool_and_what_they_prefer() {
    let w = world().await;
    w.join_pool().await;
    w.refresh().await;
    let mut raw = w.raw().await;
    sqlx::query(
        "UPDATE candidates SET desired_pay_min_cents = 900000, desired_pay_currency = 'BRL',
             desired_pay_period = 'month', desired_contract_types = ARRAY['pj']",
    )
    .execute(&mut *raw)
    .await
    .expect("preferences");
    raw.commit().await.expect("commit");
    let mut tx = testing::tenant_tx(&w.pool, w.org).await;
    let section = talent_export(&mut tx, &w).await;
    tx.commit().await.unwrap();

    assert_eq!(
        section,
        serde_json::json!({
            "talent_pool": {
                "in_talent_pool": true,
                "desired_pay": { "min_cents": 900000, "currency": "BRL", "period": "month" },
                "desired_contract_types": ["pj"],
            }
        })
    );
}

/// The section the talent provider writes, through the registry that owns the tables.
async fn talent_export(tx: &mut ats_core::tenancy::TenantTx, w: &World) -> serde_json::Value {
    let audience = w.staff().await;
    let provider = PROVIDERS
        .iter()
        .find(|provider| provider.tables().contains(&"talent_profiles"))
        .expect("the talent provider");
    let section = provider
        .export(tx, &w.reference(), &audience, &CurrentKeys::default())
        .await
        .expect("export");
    serde_json::Value::Object(section)
}

#[tokio::test]
async fn erasure_leaves_no_talent_row_of_the_candidate() {
    let w = world().await;
    w.join_pool().await;
    w.refresh().await;
    let mut raw = w.raw().await;
    sqlx::query(
        "INSERT INTO talent_refresh_claims (organization_id, business_unit_id, candidate_id,
             input_digest, claim_id, claimed_until)
         VALUES ($1, $2, $3, sha256('x'), gen_random_uuid(), now())",
    )
    .bind(w.org.as_uuid())
    .bind(w.unit.as_uuid())
    .bind(w.candidate.as_uuid())
    .execute(&mut *raw)
    .await
    .expect("a claim in flight");
    raw.commit().await.expect("commit");
    let mut tx = testing::tenant_tx(&w.pool, w.org).await;

    for provider in PROVIDERS
        .iter()
        .filter(|provider| provider.tables().contains(&"talent_profiles"))
    {
        provider
            .erase(&mut tx, &w.reference(), &CurrentKeys::default())
            .await
            .expect("erase");
    }
    tx.commit().await.unwrap();

    assert_eq!((w.profiles().await, w.embeddings().await), (0, 0));
    assert_eq!(
        w.count("SELECT count(*) FROM talent_refresh_claims").await,
        0
    );
}

#[tokio::test]
async fn a_refresh_after_a_new_grant_embeds_again_before_any_purge() {
    let w = world().await;
    w.join_pool().await;
    w.refresh().await;
    w.consent(Purpose::TalentPool, ConsentAction::Withdrawn)
        .await;
    w.join_pool().await;

    w.refresh().await;

    assert_eq!(w.fake.embed_requests().len(), 2, "never the old embedding");
    assert_eq!(
        w.count(
            "SELECT count(*) FROM talent_profile_embeddings e
             JOIN talent_profiles p ON p.id = e.talent_profile_id
             WHERE e.talent_pool_grant_id = p.talent_pool_grant_id
               AND p.talent_pool_grant_id = (SELECT id FROM privacy_consents
                   WHERE purpose = 'talent_pool' ORDER BY occurred_at DESC LIMIT 1)"
        )
        .await,
        1
    );
}

/// Two refreshes of one candidate, the first reading the older parse and finishing last.
#[tokio::test]
async fn an_older_refresh_that_finishes_last_is_discarded_and_runs_again() {
    let w = world().await;
    w.join_pool().await;
    let (started, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    w.fake.script_embed(EmbedStep::Gated {
        started: started.clone(),
        release: release.clone(),
    });
    let refreshes = w.tasks(REFRESH_QUEUE).await;

    let newer = async {
        arrived(&started).await;
        let grant = w
            .single_id("SELECT consent_grant_id FROM resume_parses")
            .await;
        let parse = w
            .insert_parse(grant, &PARSED.replace("PostgreSQL", "Kubernetes"))
            .await;
        w.refresh().await;
        release.notify_one();
        parse
    };
    let ((), parse) = tokio::join!(w.refresh(), newer);

    assert_eq!(
        w.single_id("SELECT resume_parse_id FROM talent_profiles")
            .await,
        parse
    );
    assert_eq!((w.profiles().await, w.embeddings().await), (1, 1));
    assert_eq!(w.tasks(REFRESH_QUEUE).await, refreshes + 1);
}

/// An adapter without embeddings, such as Anthropic's.
#[tokio::test]
async fn a_provider_without_embeddings_still_gives_a_profile() {
    let w = world_with(FakeProvider::new().without_embeddings(), None).await;
    w.join_pool().await;

    w.refresh().await;

    assert_eq!((w.profiles().await, w.embeddings().await), (1, 0));
    assert_eq!(
        w.count(
            "SELECT count(*) FROM talent_profiles
             WHERE search_document @@ plainto_tsquery(text_config::regconfig, 'postgresql')"
        )
        .await,
        1,
        "found by full text"
    );
}

#[tokio::test]
async fn an_account_change_during_the_call_stores_no_embedding_of_the_old_account() {
    let keys =
        Arc::new(SecretKeys::parse(&Secret::new(test_key_entry(1, 7))).expect("a secret key"));
    let fake = FakeProvider::new().answering_as(ProviderKind::OpenAiCompatible);
    let w = world_with(fake, Some(keys.clone())).await;
    w.save_account(&keys, "first-account").await;
    w.join_pool().await;
    let (started, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    w.fake.script_embed(EmbedStep::Gated {
        started: started.clone(),
        release: release.clone(),
    });
    let refreshes = w.tasks(REFRESH_QUEUE).await;

    let change = async {
        arrived(&started).await;
        w.save_account(&keys, "second-account").await;
        release.notify_one();
    };
    tokio::join!(w.refresh(), change);

    assert_eq!(w.embeddings().await, 0);
    assert_eq!(w.tasks(REFRESH_QUEUE).await, refreshes + 1);
}

#[tokio::test]
async fn a_backfill_refreshes_the_pool_once_and_marks_the_version() {
    let w = world().await;
    w.join_pool().await;
    assert_eq!(w.jobs.start_backfills().await.expect("start"), 1);
    let refreshes = w.tasks(REFRESH_QUEUE).await;

    w.backfill().await;
    // Delivered twice.
    w.backfill().await;

    assert_eq!(w.tasks(REFRESH_QUEUE).await, refreshes + 1);
    assert_eq!(w.jobs.start_backfills().await.expect("start"), 0);
}

#[tokio::test]
async fn the_repair_refreshes_a_missing_embedding_and_purges_an_ended_grant() {
    let w = world().await;
    w.join_pool().await;
    w.refresh().await;
    w.finish_backfill().await;
    let mut raw = w.raw().await;
    sqlx::query("DELETE FROM talent_profile_embeddings")
        .execute(&mut *raw)
        .await
        .expect("lose the embedding");
    raw.commit().await.expect("commit");
    let refreshes = w.tasks(REFRESH_QUEUE).await;

    w.maintain().await;
    assert_eq!(w.tasks(REFRESH_QUEUE).await, refreshes + 1);
    assert_eq!(w.tasks(PURGE_QUEUE).await, 0);

    w.consent(Purpose::AiScoring, ConsentAction::Withdrawn)
        .await;
    let purges = w.tasks(PURGE_QUEUE).await;
    w.maintain().await;
    assert_eq!(w.tasks(PURGE_QUEUE).await, purges + 1);
}

#[tokio::test]
async fn erasure_keeps_the_ai_audit_chain_whole_and_without_payloads() {
    let w = world().await;
    w.join_pool().await;
    w.refresh().await;
    let mut tx = testing::tenant_tx(&w.pool, w.org).await;
    for provider in PROVIDERS {
        provider
            .erase(&mut tx, &w.reference(), &CurrentKeys::default())
            .await
            .expect("erase");
    }
    tx.commit().await.unwrap();

    let mut tx = testing::tenant_tx(&w.pool, w.org).await;
    let report = ai_audit::verify(&mut tx).await.expect("verify");
    tx.commit().await.unwrap();

    assert!(report.verified);
    assert_eq!((report.entries, report.erased_entries), (1, 1));
}

#[tokio::test]
async fn a_task_of_another_organization_reads_and_changes_nothing() {
    let w = world().await;
    w.join_pool().await;
    let (other, _) = testing::create_organization(&w.pool, "globex").await;
    let foreign = RefreshInput {
        organization_id: other.as_uuid(),
        business_unit_id: w.unit.as_uuid(),
        candidate_id: w.candidate.as_uuid(),
        attempt: 0,
        refused: 0,
    };

    w.jobs.refresh(foreign).await.expect("refresh");
    assert_eq!(w.profiles().await, 0);
    assert!(w.fake.embed_requests().is_empty());

    w.refresh().await;
    w.consent(Purpose::TalentPool, ConsentAction::Withdrawn)
        .await;
    w.jobs
        .purge(PurgeTalentInput {
            organization_id: other.as_uuid(),
            business_unit_id: w.unit.as_uuid(),
            candidate_id: w.candidate.as_uuid(),
        })
        .await
        .expect("purge");
    assert_eq!(w.profiles().await, 1);
}

impl World {
    async fn execute(&self, sql: &'static str) {
        let mut tx = self.raw().await;
        sqlx::query(sql).execute(&mut *tx).await.expect(sql);
        tx.commit().await.expect("commit");
    }

    /// The parse the profile is built from.
    async fn indexed_parse(&self) -> Uuid {
        self.single_id("SELECT resume_parse_id FROM talent_profiles")
            .await
    }

    /// Changes the candidate as `change` says, then commits or rolls back.
    async fn update_candidate(&self, change: fn(&mut ValidCandidate), commit: bool) {
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        let found = repo::candidates::get_for_update(&mut tx, self.unit, self.candidate)
            .await
            .expect("read")
            .expect("the candidate");
        let mut valid = ValidCandidate {
            full_name: found.full_name.clone().expect("a name"),
            email: found.email.clone(),
            phone: found.phone.clone(),
            tax_id: None,
            linkedin_url: found.linkedin_url.clone(),
            postal_code: found.postal_code.clone(),
            country: found.country,
            locale: found.locale,
        };
        change(&mut valid);
        repo::candidates::update(
            &mut tx,
            &testing::digest_keys(),
            self.unit,
            self.candidate,
            &valid,
            self.clock.now(),
            self.clock.now() + SignedDuration::from_hours(24),
        )
        .await
        .expect("update")
        .expect("the candidate");
        if commit {
            tx.commit().await.expect("commit");
        } else {
            drop(tx);
        }
    }
}

#[tokio::test]
async fn the_latest_succeeded_parse_by_receipt_is_indexed() {
    let w = world().await;
    w.join_pool().await;
    w.refresh().await;
    let first = w.indexed_parse().await;
    let grant = w
        .single_id("SELECT consent_grant_id FROM resume_parses")
        .await;

    for status in ["pending", "failed"] {
        let newer = w.insert_parse(grant, PARSED).await;
        let mut tx = w.raw().await;
        sqlx::query(
            "UPDATE resume_parses SET status = $2, parsed_profile_json = NULL,
                 failure_code = CASE WHEN $2 = 'failed' THEN 'provider_error' END
             WHERE id = $1",
        )
        .bind(newer)
        .bind(status)
        .execute(&mut *tx)
        .await
        .expect(status);
        tx.commit().await.expect("commit");
        w.refresh().await;
        assert_eq!(w.indexed_parse().await, first, "a newer {status} parse");
    }
    // Created later, received earlier.
    let older = w.insert_parse(grant, PARSED).await;
    let mut tx = w.raw().await;
    sqlx::query("UPDATE resume_parses SET received_on = '2026-06-01' WHERE id = $1")
        .bind(older)
        .execute(&mut *tx)
        .await
        .expect("an older receipt");
    tx.commit().await.expect("commit");
    w.refresh().await;
    assert_eq!(w.indexed_parse().await, first);

    w.execute(
        "UPDATE resume_parses SET status = 'failed', parsed_profile_json = NULL,
             failure_code = 'provider_error'",
    )
    .await;
    w.refresh().await;
    assert_eq!((w.profiles().await, w.embeddings().await), (0, 0));
}

#[tokio::test]
async fn a_key_change_enqueues_a_refresh() {
    let w = world().await;
    let refreshes = w.tasks(REFRESH_QUEUE).await;
    let keys = testing::digest_keys();
    let queue = RecordingResumeQueue::default();
    let mut tx = testing::tenant_tx(&w.pool, w.org).await;
    repo::candidates::get_for_update(&mut tx, w.unit, w.candidate)
        .await
        .expect("lock");

    Hooks {
        keys: &keys,
        queue: &queue,
    }
    .key_changed(&mut tx, w.unit, w.candidate, w.clock.now())
    .await
    .expect("the hook");
    tx.commit().await.expect("commit");

    assert_eq!(w.tasks(REFRESH_QUEUE).await, refreshes + 1);
}

#[tokio::test]
async fn a_provider_error_after_dispatch_leaves_one_record_and_no_embedding() {
    let w = world().await;
    w.join_pool().await;
    w.fake.script_embed_failure(LlmError::AuthenticationFailed);

    w.refresh().await;

    assert_eq!((w.profiles().await, w.embeddings().await), (1, 0));
    assert_eq!(
        w.count("SELECT count(*) FROM audit_logs WHERE action = 'ai.failed_after_call'")
            .await,
        1
    );
}

#[tokio::test]
async fn a_commit_that_fails_once_keeps_the_call_and_its_one_outcome() {
    let w = world().await;
    w.join_pool().await;
    // A sequence is not rolled back, so only the first insert is refused.
    for statement in [
        "CREATE SEQUENCE refused_once",
        "CREATE FUNCTION refuse_once() RETURNS trigger LANGUAGE plpgsql SECURITY DEFINER AS $$
         BEGIN
             IF nextval('refused_once') = 1 THEN RAISE EXCEPTION 'refused'; END IF;
             RETURN NEW;
         END $$",
        "CREATE TRIGGER refuse_once BEFORE INSERT ON talent_profiles
         FOR EACH ROW EXECUTE FUNCTION refuse_once()",
    ] {
        sqlx::query(statement)
            .execute(&w.pool)
            .await
            .expect(statement);
    }

    w.refresh().await;

    assert_eq!(w.fake.embed_requests().len(), 1);
    assert_eq!((w.profiles().await, w.embeddings().await), (1, 1));
    assert_eq!(
        w.count("SELECT count(*) FROM ai_call_finalizations").await,
        1
    );
    assert_eq!(
        w.count("SELECT count(*) FROM ai_scoring_audit_logs").await,
        1
    );
}

/// The candidate's own postal code, with no country of their own, and then the resume's.
#[tokio::test]
async fn a_postal_code_without_a_country_is_read_in_the_units_country() {
    let mut w = world().await;
    let unit_country = {
        let mut tx = w.raw().await;
        sqlx::query_scalar::<_, String>("SELECT country_code FROM business_units WHERE id = $1")
            .bind(w.unit.as_uuid())
            .fetch_one(&mut *tx)
            .await
            .expect("the unit")
    };
    let rows = [("10001", "1.5"), ("20002", "2.5")]
        .map(|(code, latitude)| {
            format!("{unit_country}\t{code}\ta\tb\tc\td\te\tf\tg\t{latitude}\t3.0\n")
        })
        .concat();
    w.jobs.geocoder = Arc::new(TsvPostalGeocoder::read(rows.as_bytes()).expect("rows"));
    w.execute(
        r#"UPDATE resume_parses SET parsed_profile_json =
               jsonb_set(parsed_profile_json, '{location}', '{"postal_code":"20002"}')"#,
    )
    .await;
    w.execute("UPDATE candidates SET country_code = NULL, postal_code = '10001'")
        .await;
    w.join_pool().await;

    w.refresh().await;
    assert_eq!(
        w.count(
            "SELECT count(*) FROM talent_profiles
             WHERE latitude = 1.5 AND location_source = 'candidate' AND country_code IS NULL"
        )
        .await,
        1
    );

    w.execute("UPDATE candidates SET postal_code = NULL").await;
    w.refresh().await;
    assert_eq!(
        w.count(
            "SELECT count(*) FROM talent_profiles
             WHERE latitude = 2.5 AND location_source = 'resume'"
        )
        .await,
        1
    );
}

#[tokio::test]
async fn a_change_of_location_or_locale_enqueues_a_refresh_on_commit_only() {
    let w = world().await;
    let changes: [fn(&mut ValidCandidate); 3] = [
        |c| c.country = CountryCode::parse("BR"),
        |c| c.postal_code = Some("01310100".to_owned()),
        |c| c.locale = NoticeLocale::PtBr,
    ];
    for change in changes {
        let refreshes = w.tasks(REFRESH_QUEUE).await;
        w.update_candidate(change, false).await;
        assert_eq!(w.tasks(REFRESH_QUEUE).await, refreshes, "rolled back");
        w.update_candidate(change, true).await;
        assert_eq!(w.tasks(REFRESH_QUEUE).await, refreshes + 1);
    }
    let refreshes = w.tasks(REFRESH_QUEUE).await;
    w.update_candidate(|c| c.full_name = "Ana S.".to_owned(), true)
        .await;
    assert_eq!(w.tasks(REFRESH_QUEUE).await, refreshes);
}

#[tokio::test]
async fn an_expired_ledger_row_enqueues_a_purge_on_commit_only() {
    let w = world().await;
    w.join_pool().await;
    let purges = w.tasks(PURGE_QUEUE).await;
    for commit in [false, true] {
        let mut tx = testing::tenant_tx(&w.pool, w.org).await;
        repo::candidates::get_for_update(&mut tx, w.unit, w.candidate)
            .await
            .expect("lock");
        let mut record =
            repo::privacy_consents::latest(&mut tx, w.unit, w.candidate, Purpose::TalentPool)
                .await
                .expect("read")
                .expect("a grant");
        record.id = ats_core::ids::ConsentId::new();
        record.action = ConsentAction::Expired;
        record.evidence_message_id = None;
        record.expires_at = None;
        record.occurred_at = w.clock.now() + SignedDuration::from_secs(1);
        repo::privacy_consents::append(&mut tx, &record)
            .await
            .expect("expire");
        if commit {
            tx.commit().await.expect("commit");
        } else {
            drop(tx);
        }
        assert_eq!(w.tasks(PURGE_QUEUE).await, purges + i64::from(commit));
    }
}

#[tokio::test]
async fn a_scheduled_erasure_enqueues_a_purge_on_commit_only() {
    let w = world().await;
    let request = Uuid::new_v4();
    let mut tx = w.raw().await;
    sqlx::query(
        "INSERT INTO privacy_requests (id, organization_id, business_unit_id, candidate_id,
             kind, status, requested_by, due_at, created_at)
         VALUES ($1, $2, $3, $4, 'erasure', 'open', 'candidate', now(), now())",
    )
    .bind(request)
    .bind(w.org.as_uuid())
    .bind(w.unit.as_uuid())
    .bind(w.candidate.as_uuid())
    .execute(&mut *tx)
    .await
    .expect("an erasure request");
    tx.commit().await.expect("commit");

    for commit in [false, true] {
        let mut tx = testing::tenant_tx(&w.pool, w.org).await;
        repo::privacy_requests::schedule_erasure(&mut tx, w.unit, request, w.clock.now())
            .await
            .expect("schedule")
            .expect("an open request");
        if commit {
            tx.commit().await.expect("commit");
        } else {
            drop(tx);
        }
        assert_eq!(w.tasks(PURGE_QUEUE).await, i64::from(commit));
    }
}

/// More candidates than one batch: the enqueue rate, the second batch and a lost task.
#[tokio::test]
async fn a_backfill_enqueues_one_batch_at_a_time_and_resumes_a_stale_claim() {
    let mut w = world().await;
    let grant = w
        .single_id("SELECT consent_grant_id FROM resume_parses")
        .await;
    w.join_pool().await;
    let extra = BACKFILL_BATCH + 4;
    for n in 0..extra {
        w.candidate = testing::insert_candidate(
            &w.pool,
            w.org,
            w.unit,
            w.owner,
            "Bulk",
            &format!("bulk{n}@acme.test"),
            start(),
        )
        .await;
        w.insert_parse(grant, PARSED).await;
        w.join_pool().await;
    }
    let pool_size = extra + 1;
    assert_eq!(w.jobs.start_backfills().await.expect("start"), 1);
    let (refreshes, batches) = (w.tasks(REFRESH_QUEUE).await, w.tasks(BACKFILL_QUEUE).await);

    w.backfill().await;
    // Delivered twice.
    w.backfill().await;

    assert_eq!(w.tasks(REFRESH_QUEUE).await, refreshes + BACKFILL_BATCH);
    assert_eq!(w.tasks(BACKFILL_QUEUE).await, batches + 1);
    let delayed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM underway.task
         WHERE task_queue_name = $1 AND delay = make_interval(secs => $2)",
    )
    .bind(BACKFILL_QUEUE)
    .bind(BACKFILL_DELAY.as_secs_f64())
    .fetch_one(&w.pool)
    .await
    .expect("the delay");
    assert_eq!(delayed, 1);
    let cursor = w.single_id("SELECT cursor FROM talent_index_state").await;

    // The next batch's task is lost: a day later the claim starts again from its cursor.
    w.clock.advance(Duration::from_secs(25 * 3600));
    assert_eq!(w.jobs.start_backfills().await.expect("start again"), 1);
    let resumed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM underway.task
         WHERE task_queue_name = $1 AND input #>> '{step_input,after}' = $2",
    )
    .bind(BACKFILL_QUEUE)
    .bind(cursor.to_string())
    .fetch_one(&w.pool)
    .await
    .expect("the input");
    assert_eq!(resumed, 2, "the lost batch and its replacement");

    let refreshes = w.tasks(REFRESH_QUEUE).await;
    w.jobs
        .backfill(BackfillInput {
            organization_id: w.org.as_uuid(),
            index_version: INDEX_VERSION,
            after: Some(cursor),
        })
        .await
        .expect("the last batch");
    assert_eq!(
        w.tasks(REFRESH_QUEUE).await,
        refreshes + pool_size - BACKFILL_BATCH
    );
    assert_eq!(
        w.count(
            "SELECT count(*) FROM talent_index_state
             WHERE index_version = claimed_version AND backfilled_at IS NOT NULL"
        )
        .await,
        1
    );
}

const UNEMBEDDABLE: &str = r#"{"version":1,"positions":[],"skills":[]}"#;

/// Copies the world's candidate `copies` times, each with a parse and a profile without an
/// embedding, the profiles one second apart from `oldest_seconds_ago`.
async fn seed_profiles(w: &World, copies: i32) {
    let mut tx = w.raw().await;
    sqlx::query(
        "CREATE TEMP TABLE seeded ON COMMIT DROP AS
         SELECT n, gen_random_uuid() AS candidate, gen_random_uuid() AS document,
             gen_random_uuid() AS parse, gen_random_uuid() AS profile
         FROM generate_series(1, $1) n",
    )
    .bind(copies)
    .execute(&mut *tx)
    .await
    .expect("the IDs");
    for (table, template, changes) in [
        (
            "candidates",
            "(SELECT * FROM candidates WHERE id = '{of}')",
            "'id', s.candidate, 'email', s.candidate || '@acme.test'",
        ),
        (
            "candidate_documents",
            "(SELECT * FROM candidate_documents WHERE candidate_id = '{of}' LIMIT 1)",
            "'id', s.document, 'candidate_id', s.candidate, 'object_key', 'key/' || s.document",
        ),
        (
            "resume_parses",
            "(SELECT * FROM resume_parses WHERE candidate_id = '{of}' LIMIT 1)",
            "'id', s.parse, 'candidate_id', s.candidate, 'document_id', s.document",
        ),
    ] {
        // Generated columns cannot be written.
        let columns: String = sqlx::query_scalar(
            "SELECT string_agg(quote_ident(column_name), ', ') FROM information_schema.columns
             WHERE table_schema = current_schema() AND table_name = $1
               AND is_generated = 'NEVER'",
        )
        .bind(table)
        .fetch_one(&mut *tx)
        .await
        .expect("the columns");
        let template = template.replace("{of}", &w.candidate.as_uuid().to_string());
        let picked = columns.replace(", ", ", copied.");
        sqlx::query(&format!(
            "INSERT INTO {table} ({columns})
             SELECT copied.{picked} FROM {template} t, seeded s,
                 LATERAL jsonb_populate_record(NULL::{table}, to_jsonb(t) || jsonb_build_object({changes})) copied"
        ))
        .execute(&mut *tx)
        .await
        .expect("copy the rows");
    }
    for statement in [
        "INSERT INTO talent_profiles (id, organization_id, business_unit_id, candidate_id,
             resume_parse_id, ai_scoring_grant_id, talent_pool_grant_id, text_config,
             search_document, skill_keys, experience_months, index_version, built_from_digest,
             refreshed_at)
         SELECT s.profile, c.organization_id, c.business_unit_id, s.candidate, s.parse,
             gen_random_uuid(), gen_random_uuid(), 'simple', ''::tsvector, '{}', 0, 1,
             sha256('seeded'), now() - make_interval(days => 1)
         FROM seeded s JOIN candidates c ON c.id = s.candidate",
    ] {
        sqlx::query(statement)
            .execute(&mut *tx)
            .await
            .expect("seed");
    }
    tx.commit().await.expect("commit");
}

/// The delays of the pending tasks of `queue`, shortest first.
async fn delays(w: &World, queue: &str) -> Vec<Duration> {
    let micros: Vec<i64> = sqlx::query_scalar(
        "SELECT (extract(epoch FROM delay) * 1000000)::bigint FROM underway.task
         WHERE task_queue_name = $1 ORDER BY 1",
    )
    .bind(queue)
    .fetch_all(&w.pool)
    .await
    .expect("the delays");
    micros
        .into_iter()
        .map(|m| Duration::from_micros(u64::try_from(m).expect("a delay")))
        .collect()
}

async fn take_tasks(w: &World) {
    sqlx::query("DELETE FROM underway.task")
        .execute(&w.pool)
        .await
        .expect("take the tasks");
}

/// No minute holds more than `limit` of the times, which are sorted.
fn assert_paced(times: &[Duration], limit: usize) {
    for window in times.windows(limit + 1) {
        assert!(
            window[limit] - window[0] >= Duration::from_secs(60),
            "more than {limit} refreshes in the minute from {:?}",
            window[0]
        );
    }
}

async fn paced_world(rate: u32) -> World {
    let (w, _) = world_limited(FakeProvider::new(), None, rate, u64::MAX / 4).await;
    w.join_pool().await;
    w
}

/// Runs a backfill to its end and returns when each refresh is scheduled.
async fn backfill_schedule(w: &World) -> Vec<Duration> {
    take_tasks(w).await;
    w.jobs.start_backfills().await.expect("start");
    let (mut at, mut times, mut after) = (Duration::ZERO, Vec::new(), None);
    loop {
        take_tasks(w).await;
        w.jobs
            .backfill(BackfillInput {
                organization_id: w.org.as_uuid(),
                index_version: INDEX_VERSION,
                after,
            })
            .await
            .expect("backfill");
        times.extend(delays(w, REFRESH_QUEUE).await.into_iter().map(|d| at + d));
        let Some(next) = delays(w, BACKFILL_QUEUE).await.first().copied() else {
            times.sort();
            return times;
        };
        at += next;
        w.clock.advance(next);
        after = Some(
            w.single_id("SELECT cursor FROM talent_index_state WHERE cursor IS NOT NULL")
                .await,
        );
    }
}

async fn join_copies(w: &World, copies: i32) {
    seed_profiles(w, copies).await;
    let others: Vec<Uuid> = {
        let mut tx = w.raw().await;
        sqlx::query_scalar("SELECT id FROM candidates WHERE id <> $1")
            .bind(w.candidate.as_uuid())
            .fetch_all(&mut *tx)
            .await
            .expect("the copies")
    };
    for id in others {
        append_consent(
            &w.pool,
            w.org,
            w.unit,
            CandidateId::from_uuid(id),
            Purpose::TalentPool,
            ConsentAction::Granted,
            1,
            Some(start() + SignedDuration::from_hours(24 * 365)),
            w.clock.now(),
        )
        .await;
    }
}

#[tokio::test]
async fn a_backfill_takes_at_most_half_of_the_rate_limit() {
    let w = paced_world(60).await;
    join_copies(&w, 249).await;

    let times = backfill_schedule(&w).await;

    assert_eq!(times.len(), 250);
    assert_paced(&times, 30);
}

#[tokio::test]
async fn a_rate_limit_of_one_paces_one_refresh_a_minute() {
    let w = paced_world(1).await;
    join_copies(&w, 2).await;

    let times = backfill_schedule(&w).await;

    assert_eq!(times.len(), 3);
    assert_paced(&times, 1);
}

#[tokio::test]
async fn without_an_embedding_configuration_a_batch_is_not_spread() {
    let mut w = paced_world(60).await;
    w.jobs.ai = None;
    join_copies(&w, 200).await;
    take_tasks(&w).await;
    w.jobs.start_backfills().await.expect("start");
    take_tasks(&w).await;

    w.backfill().await;

    let refreshes = delays(&w, REFRESH_QUEUE).await;
    assert_eq!(refreshes, vec![Duration::ZERO; 200]);
    assert_eq!(delays(&w, BACKFILL_QUEUE).await, vec![BACKFILL_DELAY]);
}

#[tokio::test]
async fn a_repair_is_paced_for_each_organization_on_its_own() {
    let mut w = paced_world(60).await;
    w.finish_backfill().await;
    seed_profiles(&w, 2_000).await;
    let first = w.org;

    let (org, unit) = testing::create_organization(&w.pool, "globex").await;
    w.owner = testing::insert_user(&w.pool, org, "owner@globex.test", OrgRole::Owner, None).await;
    (w.org, w.unit) = (org, unit);
    w.candidate = testing::insert_candidate(
        &w.pool,
        org,
        unit,
        w.owner,
        "Bo Lima",
        "bo@globex.test",
        start(),
    )
    .await;
    w.parse().await;
    w.join_pool().await;
    w.finish_backfill().await;
    seed_profiles(&w, 100).await;
    take_tasks(&w).await;

    w.maintain().await;
    w.org = first;
    w.maintain().await;

    for (organization, profiles) in [(first, 2_000), (org, 100)] {
        let micros: Vec<i64> = sqlx::query_scalar(
            "SELECT (extract(epoch FROM delay) * 1000000)::bigint FROM underway.task
             WHERE task_queue_name = $1 AND input->'step_input'->>'organization_id' = $2
             ORDER BY 1",
        )
        .bind(REFRESH_QUEUE)
        .bind(organization.as_uuid().to_string())
        .fetch_all(&w.pool)
        .await
        .expect("the delays");
        let times: Vec<Duration> = micros
            .into_iter()
            .map(|m| Duration::from_micros(u64::try_from(m).expect("a delay")))
            .collect();
        assert_eq!(times.len(), profiles);
        assert_eq!(times.first(), Some(&Duration::ZERO));
        assert_paced(&times, 30);
    }
}

#[tokio::test]
async fn a_repair_enqueues_no_refresh_before_the_backfill_is_done_but_still_purges() {
    let w = paced_world(60).await;
    seed_profiles(&w, 40).await;
    w.jobs.start_backfills().await.expect("start");
    take_tasks(&w).await;

    w.maintain().await;
    assert_eq!(w.tasks(REFRESH_QUEUE).await, 0);
    assert_eq!(w.tasks(PURGE_QUEUE).await, 40);

    // The last batch is marked, but its refresh is still spread.
    w.backfill().await;
    take_tasks(&w).await;
    w.maintain().await;
    assert_eq!(w.tasks(REFRESH_QUEUE).await, 0);

    w.clock.advance(Duration::from_secs(60));
    w.maintain().await;
    assert_eq!(w.tasks(REFRESH_QUEUE).await, 40);
}

#[tokio::test]
async fn profiles_without_embeddable_text_do_not_block_the_repair_of_the_others() {
    let mut w = world().await;
    w.jobs.repair_batch = 2;
    w.join_pool().await;
    w.finish_backfill().await;
    let grant = w
        .single_id("SELECT id FROM privacy_consents WHERE purpose = 'ai_scoring'")
        .await;
    w.insert_parse(grant, UNEMBEDDABLE).await;
    w.refresh().await;
    assert_eq!((w.profiles().await, w.embeddings().await), (1, 0));
    for email in ["bo@acme.test", "cy@acme.test"] {
        w.candidate =
            testing::insert_candidate(&w.pool, w.org, w.unit, w.owner, "Bo Lima", email, start())
                .await;
        let grant = w.consent(Purpose::AiScoring, ConsentAction::Granted).await;
        let last = email.starts_with("cy");
        w.insert_parse(grant, if last { PARSED } else { UNEMBEDDABLE })
            .await;
        w.join_pool().await;
        // Each profile is strictly younger than the ones before it.
        w.clock.advance(Duration::from_secs(1));
        w.refresh().await;
    }
    let third = w.candidate;
    let mut raw = w.raw().await;
    sqlx::query("DELETE FROM talent_profile_embeddings")
        .execute(&mut *raw)
        .await
        .expect("lose the embedding");
    raw.commit().await.expect("commit");

    let mut enqueued = Vec::new();
    for _ in 0..2 {
        take_tasks(&w).await;
        w.clock.advance(Duration::from_secs(24 * 3600));
        w.maintain().await;
        let batch: Vec<Uuid> = sqlx::query_scalar(
            "SELECT (input->'step_input'->>'candidate_id')::uuid FROM underway.task
             WHERE task_queue_name = $1",
        )
        .bind(REFRESH_QUEUE)
        .fetch_all(&w.pool)
        .await
        .expect("the batch");
        for id in &batch {
            w.candidate = CandidateId::from_uuid(*id);
            w.refresh().await;
        }
        enqueued.extend(batch);
    }

    assert!(enqueued.contains(&third.as_uuid()));
}

#[tokio::test]
async fn a_refresh_the_rate_limit_refused_is_enqueued_again_after_the_window() {
    let (w, usage) = world_limited(FakeProvider::new(), None, 1, u64::MAX / 4).await;
    w.join_pool().await;
    // Another AI call of the organization takes the minute's only slot.
    use ats_core::ai::UsageStore as _;
    let (window, _) = ats_core::ai::usage::rate_window(w.clock.now());
    assert!(
        usage
            .take_rate_slot(w.org.as_uuid(), window, 1)
            .await
            .expect("a slot")
    );
    take_tasks(&w).await;

    w.refresh().await;

    assert_eq!((w.profiles().await, w.embeddings().await), (1, 0));
    assert_eq!(w.count(AUDIT_ROWS).await, 0);
    assert!(usage.records().is_empty());
    let pending = delays(&w, REFRESH_QUEUE).await;
    assert_eq!(pending.len(), 1);
    let retry_after = Duration::from_secs(60 - (w.clock.now().as_second() % 60) as u64);
    assert!(pending[0] >= retry_after && pending[0] <= retry_after + Duration::from_secs(60));

    w.clock.advance(pending[0]);
    w.refresh().await;
    assert_eq!(w.embeddings().await, 1);
}

#[tokio::test]
async fn a_refresh_the_budget_refused_is_left_to_the_repair() {
    let (w, _) = world_limited(FakeProvider::new(), None, 60, 0).await;
    w.join_pool().await;
    take_tasks(&w).await;

    w.refresh().await;

    assert_eq!((w.profiles().await, w.embeddings().await), (1, 0));
    assert_eq!(w.tasks(REFRESH_QUEUE).await, 0);
}

/// The candidates of the pending tasks of `queue`, in the order they are due.
async fn due_candidates(w: &World, queue: &str) -> Vec<Uuid> {
    sqlx::query_scalar(
        "SELECT (input->'step_input'->>'candidate_id')::uuid FROM underway.task
         WHERE task_queue_name = $1 ORDER BY delay",
    )
    .bind(queue)
    .fetch_all(&w.pool)
    .await
    .expect("the candidates")
}

async fn pending_inputs(w: &World, queue: &str) -> Vec<serde_json::Value> {
    sqlx::query_scalar("SELECT input->'step_input' FROM underway.task WHERE task_queue_name = $1")
        .bind(queue)
        .fetch_all(&w.pool)
        .await
        .expect("the inputs")
}

/// Makes the profiles those of the release before this one.
const AGE_PROFILES: &str =
    "UPDATE talent_profiles SET index_version = 0, built_from_digest = sha256('older')";

const CURRENT_PROFILES: &str = "SELECT count(*) FROM talent_profiles WHERE index_version = ";

/// A rolling deployment: the marker is claimed by a newer release, whose batch this process takes.
#[tokio::test]
async fn a_backfill_batch_of_a_newer_version_is_left_for_a_newer_process() {
    let w = world().await;
    w.join_pool().await;
    w.jobs.start_backfills().await.expect("start");
    w.execute("UPDATE talent_index_state SET claimed_version = claimed_version + 1")
        .await;
    take_tasks(&w).await;
    const MARKER: &str = "SELECT count(*) FROM talent_index_state
         WHERE index_version = 0 AND claimed_version = 3 AND cursor IS NULL
           AND backfilled_at IS NULL";
    assert_eq!(w.count(MARKER).await, 1);
    let input = BackfillInput {
        organization_id: w.org.as_uuid(),
        index_version: INDEX_VERSION + 1,
        after: None,
    };

    w.jobs.backfill(input).await.expect("a success");

    assert_eq!(w.count(MARKER).await, 1);
    assert_eq!(w.tasks(REFRESH_QUEUE).await, 0);
    assert_eq!(
        pending_inputs(&w, BACKFILL_QUEUE).await,
        vec![serde_json::to_value(input).expect("JSON")]
    );
    assert_eq!(delays(&w, BACKFILL_QUEUE).await, vec![BACKFILL_DELAY]);
}

async fn an_older_profile_is_refreshed_once(w: World) {
    w.join_pool().await;
    w.refresh().await;
    w.finish_backfill().await;
    w.execute(AGE_PROFILES).await;
    take_tasks(&w).await;

    w.maintain().await;

    assert_eq!(
        due_candidates(&w, REFRESH_QUEUE).await,
        vec![w.candidate.as_uuid()]
    );
    w.refresh().await;
    let current = format!("{CURRENT_PROFILES}{INDEX_VERSION}");
    let mut tx = w.raw().await;
    let count: i64 = sqlx::query_scalar(&current)
        .fetch_one(&mut *tx)
        .await
        .expect("count");
    drop(tx);
    assert_eq!(count, 1);
    take_tasks(&w).await;
    w.maintain().await;
    assert_eq!(w.tasks(REFRESH_QUEUE).await, 0, "it is up to date");
}

#[tokio::test]
async fn the_repair_refreshes_a_profile_of_an_older_version() {
    an_older_profile_is_refreshed_once(world().await).await;
}

#[tokio::test]
async fn the_repair_refreshes_an_older_profile_without_an_embedding_configuration() {
    let mut w = world().await;
    w.jobs.ai = None;
    an_older_profile_is_refreshed_once(w).await;
}

#[tokio::test]
async fn older_profiles_and_missing_embeddings_share_one_pace_and_one_limit() {
    let mut w = paced_world(2).await;
    w.jobs.repair_batch = 3;
    w.refresh().await;
    w.finish_backfill().await;
    // The embedding of this one is current, and it was looked at before the seeded ones.
    w.execute(AGE_PROFILES).await;
    seed_profiles(&w, 5).await;
    take_tasks(&w).await;

    w.maintain().await;

    let minute = Duration::from_secs(60);
    assert_eq!(
        delays(&w, REFRESH_QUEUE).await,
        vec![Duration::ZERO, minute, minute * 2]
    );
    assert_eq!(
        due_candidates(&w, REFRESH_QUEUE).await.first(),
        Some(&w.candidate.as_uuid())
    );
}

/// Whether the search document of a resume with `text` matches `query`, as the text branch of a
/// search matches it (spec §6.2).
async fn resume_matches(
    tx: &mut Transaction<'_, Postgres>,
    cfg: &str,
    text: &str,
    query: &str,
) -> bool {
    let parse =
        serde_json::from_str(r#"{"version":1,"positions":[],"skills":[]}"#).expect("a parse");
    let received = Month::parse("2026-07").expect("a month");
    sqlx::query_scalar(
        "SELECT to_tsvector($1::regconfig, $2) @@ talvoro_or_tsquery($1::regconfig, $3)",
    )
    .bind(cfg)
    .bind(sanitize::profile(&parse, text, received).source_text)
    .bind(query)
    .fetch_one(&mut **tx)
    .await
    .expect("a match")
}

#[tokio::test]
async fn a_word_for_sex_or_age_in_a_resume_is_not_a_text_match_for_a_word_that_stems_like_it() {
    let w = world().await;
    let mut tx = w.raw().await;
    for (cfg, text, query, matches) in [
        ("portuguese", "Sou um homem organizado", "home care", false),
        ("portuguese", "Experiência em home care", "home care", true),
        ("english", "A youthful team player", "youth worker", false),
        (
            "english",
            "Youth worker for a charity",
            "youth worker",
            true,
        ),
        (
            "english",
            "Years spent with the elderly",
            "elder care",
            false,
        ),
        ("english", "Elder care at night", "elder care", true),
        ("english", "Nurse in women's health", "women's health", true),
        ("portuguese", "Saúde da mulher", "saúde da mulher", true),
    ] {
        assert_eq!(
            resume_matches(&mut tx, cfg, text, query).await,
            matches,
            "{text:?} for {query:?}"
        );
    }
}

#[tokio::test]
async fn a_version_1_profile_is_backfilled_once_and_no_embedding_is_paid_for_again() {
    let w = world().await;
    w.join_pool().await;
    w.refresh().await;
    w.finish_backfill().await;
    w.execute("UPDATE talent_profiles SET index_version = 1, built_from_digest = sha256('v1')")
        .await;
    w.execute("UPDATE talent_index_state SET index_version = 1, claimed_version = 1")
        .await;
    take_tasks(&w).await;

    assert_eq!(w.jobs.start_backfills().await.expect("start"), 1);
    w.backfill().await;
    assert_eq!(w.jobs.start_backfills().await.expect("start"), 0);
    w.refresh().await;

    assert_eq!(
        w.count("SELECT count(*) FROM talent_profiles WHERE index_version = 2")
            .await,
        1
    );
    assert_eq!(w.fake.embed_requests().len(), 1);
    assert_eq!(w.embeddings().await, 1);
}

async fn insert_claim(w: &World, candidate: CandidateId, until: Timestamp) {
    let mut tx = w.raw().await;
    sqlx::query(
        "INSERT INTO talent_refresh_claims (organization_id, business_unit_id, candidate_id,
             input_digest, claim_id, claimed_until)
         VALUES ($1, $2, $3, sha256('x'), gen_random_uuid(),
             to_timestamp($4::float8 / 1000000))",
    )
    .bind(w.org.as_uuid())
    .bind(w.unit.as_uuid())
    .bind(candidate.as_uuid())
    .bind(until.as_microsecond() as f64)
    .execute(&mut *tx)
    .await
    .expect("a claim");
    tx.commit().await.expect("commit");
}

async fn claimed(w: &World) -> Vec<Uuid> {
    let mut tx = w.raw().await;
    sqlx::query_scalar("SELECT candidate_id FROM talent_refresh_claims ORDER BY 1")
        .fetch_all(&mut *tx)
        .await
        .expect("the claims")
}

#[tokio::test]
async fn the_repair_deletes_the_expired_claims_of_an_organization_that_has_only_claims() {
    let mut w = world().await;
    let (first, expired) = (w.org, w.candidate);
    let held = testing::insert_candidate(
        &w.pool,
        w.org,
        w.unit,
        w.owner,
        "Bo Lima",
        "bo@acme.test",
        start(),
    )
    .await;
    let now = w.clock.now();
    insert_claim(&w, expired, now).await;
    insert_claim(&w, held, now + SignedDuration::from_secs(1)).await;
    let (org, unit) = testing::create_organization(&w.pool, "globex").await;
    let owner = testing::insert_user(&w.pool, org, "owner@globex.test", OrgRole::Owner, None).await;
    let other = testing::insert_candidate(
        &w.pool,
        org,
        unit,
        owner,
        "Cy Dias",
        "cy@globex.test",
        start(),
    )
    .await;
    (w.org, w.unit) = (org, unit);
    insert_claim(&w, other, now).await;
    w.org = first;
    take_tasks(&w).await;

    w.jobs.sweep().await.expect("sweep");

    assert!(
        pending_inputs(&w, MAINTAIN_QUEUE)
            .await
            .contains(&serde_json::json!({ "organization_id": first.as_uuid() }))
    );
    w.maintain().await;
    let mut left = vec![held.as_uuid(), other.as_uuid()];
    left.sort();
    assert_eq!(claimed(&w).await, left);
}

#[tokio::test]
async fn each_refusal_by_the_rate_limit_is_counted_and_widens_the_delay() {
    let (w, usage) = world_limited(FakeProvider::new(), None, 1, u64::MAX / 4).await;
    w.join_pool().await;
    use ats_core::ai::UsageStore as _;
    let (window, _) = ats_core::ai::usage::rate_window(w.clock.now());
    assert!(
        usage
            .take_rate_slot(w.org.as_uuid(), window, 1)
            .await
            .expect("a slot")
    );
    take_tasks(&w).await;

    w.jobs
        .refresh(RefreshInput {
            organization_id: w.org.as_uuid(),
            business_unit_id: w.unit.as_uuid(),
            candidate_id: w.candidate.as_uuid(),
            attempt: 1,
            refused: 2,
        })
        .await
        .expect("refresh");

    let inputs = pending_inputs(&w, REFRESH_QUEUE).await;
    assert_eq!(inputs.len(), 1);
    assert_eq!(
        (&inputs[0]["attempt"], &inputs[0]["refused"]),
        (&serde_json::json!(1), &serde_json::json!(3))
    );
    let retry_after = Duration::from_secs(60 - (w.clock.now().as_second() % 60) as u64);
    let delay = delays(&w, REFRESH_QUEUE).await[0];
    assert!(delay >= retry_after && delay <= retry_after + Duration::from_secs(240));
}

#[test]
fn a_task_of_an_older_release_counts_no_refusal() {
    let input: RefreshInput = serde_json::from_value(serde_json::json!({
        "organization_id": Uuid::nil(),
        "business_unit_id": Uuid::nil(),
        "candidate_id": Uuid::nil(),
        "attempt": 2,
    }))
    .expect("an input");
    assert_eq!((input.attempt, input.refused), (2, 0));
}

#[tokio::test]
async fn the_eighth_refusal_of_a_chain_leaves_the_candidate_to_the_repair() {
    let (w, usage) = world_limited(FakeProvider::new(), None, 1, u64::MAX / 4).await;
    w.join_pool().await;
    w.finish_backfill().await;
    use ats_core::ai::UsageStore as _;
    let (window, _) = ats_core::ai::usage::rate_window(w.clock.now());
    assert!(
        usage
            .take_rate_slot(w.org.as_uuid(), window, 1)
            .await
            .expect("a slot")
    );
    let refused = |refused| RefreshInput {
        organization_id: w.org.as_uuid(),
        business_unit_id: w.unit.as_uuid(),
        candidate_id: w.candidate.as_uuid(),
        attempt: 0,
        refused,
    };
    take_tasks(&w).await;

    w.jobs.refresh(refused(6)).await.expect("the seventh");

    let inputs = pending_inputs(&w, REFRESH_QUEUE).await;
    assert_eq!(inputs.len(), 1);
    assert_eq!(inputs[0]["refused"], serde_json::json!(7));
    take_tasks(&w).await;

    w.jobs.refresh(refused(7)).await.expect("the eighth");

    assert_eq!(w.tasks(REFRESH_QUEUE).await, 0);
    assert_eq!((w.profiles().await, w.embeddings().await), (1, 0));

    w.maintain().await;

    assert_eq!(
        due_candidates(&w, REFRESH_QUEUE).await,
        vec![w.candidate.as_uuid()]
    );
}

/// The first backfill refreshes every profile the repair of that day would have.
#[tokio::test]
async fn a_first_backfill_of_the_sweep_takes_the_place_of_that_days_refreshes() {
    let mut w = world().await;
    w.join_pool().await;
    w.refresh().await;
    let missing = w.candidate;
    w.candidate = testing::insert_candidate(
        &w.pool,
        w.org,
        w.unit,
        w.owner,
        "Bo Lima",
        "bo@acme.test",
        start(),
    )
    .await;
    let ended = w.candidate;
    w.parse().await;
    w.join_pool().await;
    w.refresh().await;
    w.consent(Purpose::TalentPool, ConsentAction::Withdrawn)
        .await;
    let mut raw = w.raw().await;
    sqlx::query(
        "DELETE FROM talent_profile_embeddings WHERE talent_profile_id IN
             (SELECT id FROM talent_profiles WHERE candidate_id = $1)",
    )
    .bind(missing.as_uuid())
    .execute(&mut *raw)
    .await
    .expect("lose the embedding");
    raw.commit().await.expect("commit");
    assert_eq!(w.count("SELECT count(*) FROM talent_index_state").await, 0);
    take_tasks(&w).await;

    w.jobs.sweep().await.expect("sweep");
    w.maintain().await;
    w.backfill().await;

    assert_eq!(
        due_candidates(&w, REFRESH_QUEUE).await,
        vec![missing.as_uuid()]
    );
    assert_eq!(due_candidates(&w, PURGE_QUEUE).await, vec![ended.as_uuid()]);
    w.purge().await;
    assert_eq!(w.profiles().await, 1);
}

/// The last batch's refreshes have not run yet, so only the daily repair can count them.
#[tokio::test]
async fn the_daily_repair_and_not_the_backfill_registers_a_dedicated_index() {
    let mut w = world().await;
    w.jobs.index_policy.exact_scan_limit = 0;
    w.join_pool().await;
    w.refresh().await;

    w.finish_backfill().await;
    assert_eq!(w.count("SELECT count(*) FROM talent_hnsw_indexes").await, 0);
    w.refresh().await;
    w.maintain().await;

    assert_eq!(w.count("SELECT count(*) FROM talent_hnsw_indexes").await, 1);
}
