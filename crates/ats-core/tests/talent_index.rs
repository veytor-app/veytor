//! The talent profile index (talent pool search spec §§6.1, 7.7 and 9 S1; ADR 0012 sections 1
//! and 5): the refresh and its triggers, the purge, the backfill, erasure and export.

use std::sync::Arc;
use std::time::Duration;

use ats_core::ai::{
    Clock, EnvCredentialResolver, FakeProvider, GatewaySettings, InMemoryUsageStore, LlmGateway,
    ManualClock, ProviderKind,
};
use ats_core::auth::{OrgRole, sessions};

use ats_core::country_packs::Purpose;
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
use ats_core::secret::Secret;
use ats_core::secrets::{SecretKeys, test_key_entry};
use ats_core::talent::jobs::{DEFAULT_REPAIR_BATCH, INDEX_VERSION, TalentAi, TalentJobs};
use ats_core::talent::queue::{
    BACKFILL_QUEUE, BackfillInput, MaintainInput, PURGE_QUEUE, PurgeTalentInput, REFRESH_QUEUE,
    RefreshInput,
};
use ats_core::testing::ai_feature::append_consent;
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
        rate_per_minute: u32::MAX,
        monthly_token_budget: u64::MAX / 4,
        ..GatewaySettings::default()
    };
    let gateway = LlmGateway::new(
        settings,
        credentials.clone(),
        Arc::new(InMemoryUsageStore::default()),
        clock.clone(),
    )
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
    w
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
    w.fake.gate_embed(started.clone(), release.clone());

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
    w.fake.gate_embed(started.clone(), release.clone());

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
    w.fake.gate_embed(started.clone(), release.clone());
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
    w.fake.gate_embed(started.clone(), release.clone());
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
