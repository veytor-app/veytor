//! `evaluate_application_fit_job`, `reevaluate_job_fit`, the current-evaluation rule, the purge and
//! the export of scores on a real PostgreSQL 17 (resume matching spec §§6.7, 7.6, 7.11), with the
//! fake provider. Interleavings are held by the provider's gates, never by time.

use std::sync::Arc;
use std::time::Duration;

use ats_core::ai::{BoxFuture, CredentialResolver, ImageFailure, ImageFormat, ImageSanitizer};
use ats_core::ai::{
    EmbedStep, EndpointSource, FakeProvider, GatewaySettings, InMemoryUsageStore, LlmError,
    LlmGateway, ManualClock, ProviderConfig, ProviderKind, StaticCredentialResolver,
};
use ats_core::auth::{OrgRole, sessions};
use ats_core::candidates::identity::ProofKind;
use ats_core::country_packs::Purpose;
use ats_core::db;
use ats_core::fit::job::FitJobs;
use ats_core::fit::read::{self, Reason, Standing};
use ats_core::ids::{BusinessUnitId, CandidateId, OrganizationId, UserId};
use ats_core::privacy::ai_audit::{self, AiAuditFilter};
use ats_core::privacy::consents::ConsentAction;
use ats_core::privacy::export;
use ats_core::privacy::registry::{self, CandidateRef};
use ats_core::privacy::{ExportAudience, audit::Actor};
use ats_core::queue::{EvaluateFitInput, ReevaluateFitInput};
use ats_core::resumes::job::{Extracted, ExtractionFailure, ResumeJobs, TextExtractor};
use ats_core::resumes::{Extractor, hooks::Hooks};
use ats_core::secret::Secret;
use ats_core::storage::{ContentKind, LocalFsObjectStore, ObjectKey, ObjectStore};
use ats_core::testing::ai_feature::append_consent;
use ats_core::testing::pipeline::insert_application;
use ats_core::testing::resumes::RecordingResumeQueue;
use ats_core::testing::{self, TestDatabase};
use jiff::Timestamp;
use proptest::test_runner::{Config, TestRunner};
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::sync::Notify;
use uuid::Uuid;

#[path = "fit_evaluation/board_events.rs"]
mod board_events;
#[path = "fit_evaluation/claims.rs"]
mod claims;

#[path = "fit_evaluation/explanation.rs"]
mod explanation;

#[path = "fit_evaluation/ranking_state.rs"]
mod ranking_state;
#[path = "fit_evaluation/refused_score.rs"]
mod refused_score;

/// A criterion name that must never reach the chain.
const CANARY: &str = "kubernetes canary-7f3a";

struct Fixture {
    _database: TestDatabase,
    pool: PgPool,
    org: OrganizationId,
    unit: BusinessUnitId,
    owner: UserId,
    candidate: CandidateId,
    job: Uuid,
    application: Uuid,
    fake: Arc<FakeProvider>,
    queue: RecordingResumeQueue,
    jobs: FitJobs,
    now: Timestamp,
}

fn config(embedding_model: Option<&str>) -> ProviderConfig {
    ProviderConfig {
        provider: ProviderKind::Fake,
        base_url: None,
        endpoint_source: EndpointSource::Operator,
        model: "fake-model".to_owned(),
        api_key: Secret::default(),
        embedding_model: embedding_model.map(str::to_owned),
        account_generation: None,
    }
}

fn gateway(
    pool: &PgPool,
    fake: Arc<FakeProvider>,
    clock: Arc<ManualClock>,
    resolver: impl CredentialResolver + 'static,
) -> LlmGateway {
    let settings = GatewaySettings {
        rate_per_minute: u32::MAX,
        monthly_token_budget: u64::MAX / 4,
        ..GatewaySettings::default()
    };
    LlmGateway::new(
        settings,
        Arc::new(resolver),
        Arc::new(InMemoryUsageStore::new()),
        clock,
    )
    .with_provider(fake)
    .with_authorization_pool(pool.clone())
}

async fn fixture_with(fake: FakeProvider) -> Fixture {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    let now: Timestamp = "2026-12-07T09:00:00Z".parse().unwrap();
    let (org, unit) = testing::create_organization(&pool, "acme").await;
    let owner = testing::insert_user(&pool, org, "owner@acme.test", OrgRole::Owner, None).await;
    let candidate =
        testing::insert_candidate(&pool, org, unit, owner, "Ana Souza", "ana@acme.test", now).await;
    let application = insert_application(&pool, org, unit, candidate, owner, now).await;
    let clock = Arc::new(ManualClock::new(now).holding(Duration::from_secs(60)));
    let fake = Arc::new(fake);
    let queue = RecordingResumeQueue::default();
    let jobs = FitJobs {
        pool: pool.clone(),
        keys: testing::digest_keys(),
        gateway: gateway(
            &pool,
            fake.clone(),
            clock.clone(),
            StaticCredentialResolver::new(config(Some("fake-embed"))),
        ),
        queue: Arc::new(queue.clone()),
        clock,
        lock_timeout: Duration::from_secs(10),
    };
    let fixture = Fixture {
        _database: database,
        pool,
        org,
        unit,
        owner,
        candidate,
        job: application.job_id,
        application: application.application_id,
        fake,
        queue,
        jobs,
        now,
    };
    fixture.criteria(&[("Rust", 60), (CANARY, 40)]).await;
    fixture.open_job().await;
    fixture
}

/// An open job with two criteria, and an application with nothing to score yet.
async fn fixture() -> Fixture {
    fixture_with(FakeProvider::new()).await
}

impl Fixture {
    async fn sql<T>(&self, sql: &str) -> T
    where
        T: for<'r> sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres> + Send + Unpin,
    {
        let mut tx = self.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
            .execute(&mut *tx)
            .await
            .unwrap();
        let value = sqlx::query_scalar(sql).fetch_one(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
        value
    }

    async fn run(&self, sql: &str) {
        let _: i64 = self
            .sql(&format!(
                "WITH c AS ({sql} RETURNING 1) SELECT count(*) FROM c"
            ))
            .await;
    }

    async fn count(&self, from: &str) -> i64 {
        self.sql(&format!("SELECT count(*) FROM {from}")).await
    }

    async fn events(&self, action: &str) -> i64 {
        self.count(&format!("audit_logs WHERE action = '{action}'"))
            .await
    }

    async fn criteria(&self, criteria: &[(&str, u8)]) {
        let criteria: Vec<Value> = criteria
            .iter()
            .enumerate()
            .map(|(index, (name, weight))| {
                json!({ "id": Uuid::from_u128(index as u128 + 1), "name": name, "weight": weight })
            })
            .collect();
        self.run(&format!(
            "UPDATE jobs SET requirements_json =
                 jsonb_set(requirements_json, '{{criteria}}', '{}'::jsonb) WHERE id = '{}'",
            Value::Array(criteria),
            self.job
        ))
        .await;
    }

    async fn open_job(&self) {
        self.run(&format!(
            "UPDATE jobs SET status = 'open', opened_at = now() WHERE id = '{}'",
            self.job
        ))
        .await;
    }

    async fn grant(&self, action: ConsentAction) -> Uuid {
        append_consent(
            &self.pool,
            self.org,
            self.unit,
            self.candidate,
            Purpose::AiScoring,
            action,
            1,
            None,
            self.now,
        )
        .await
        .id
        .as_uuid()
    }

    /// A resume of the application; `sender` makes it an inbound email document.
    async fn document(&self, application: Uuid, sender: Option<&str>) -> Uuid {
        let id = Uuid::new_v4();
        let (channel, digest) = match sender {
            Some(email) => {
                let digest = testing::digest_keys()
                    .proof_key_digest(self.org, ProofKind::Email, email)
                    .to_array();
                (
                    "inbound_email",
                    format!("decode('{}', 'hex')", hex::encode(digest)),
                )
            }
            None => ("staff_upload", "NULL".to_owned()),
        };
        self.run(&format!(
            "INSERT INTO candidate_documents (id, organization_id, business_unit_id,
                 candidate_id, application_id, kind, object_key, content_kind, size_bytes,
                 sha256, created_at, channel, review_status, sender_key_digest)
             VALUES ('{id}', '{org}', '{unit}', '{candidate}', '{application}', 'resume',
                 '{key}', 'pdf', 10,
                 encode(sha256(convert_to('{id}', 'UTF8')), 'hex'), clock_timestamp(),
                 '{channel}', 'accepted', {digest})",
            org = self.org.as_uuid(),
            unit = self.unit.as_uuid(),
            candidate = self.candidate.as_uuid(),
            key = self.object_key(id),
        ))
        .await;
        // As the intake of a document with an address does.
        if sender.is_some() {
            self.record_addresses().await;
        }
        id
    }

    fn object_key(&self, document: Uuid) -> ObjectKey {
        ObjectKey::for_organization(self.org.as_uuid(), "resumes", &document.to_string())
            .expect("an object key")
    }

    /// A succeeded parse of `document` with these skills, stored under `grant`.
    async fn parse(&self, document: Uuid, grant: Uuid, skills: &[&str]) -> Uuid {
        let id = Uuid::new_v4();
        let skills: Vec<Value> = skills
            .iter()
            .map(|name| json!({ "name": name, "windows": [{ "start": "2020-01" }] }))
            .collect();
        let profile = json!({ "version": 1, "positions": [], "skills": skills, "languages": [] });
        self.run(&format!(
            "INSERT INTO resume_parses (id, organization_id, business_unit_id, candidate_id,
                 document_id, status, extractor, parser_version, source_text,
                 source_text_sha256, parsed_profile_json, consent_grant_id, received_on,
                 created_at, completed_at)
             VALUES ('{id}', '{}', '{}', '{}', '{document}', 'succeeded', 'pdf_text', 'rp1',
                 'text', sha256(convert_to('text', 'UTF8')), '{profile}'::jsonb, '{grant}', '2026-12-01', clock_timestamp(),
                 clock_timestamp())",
            self.org.as_uuid(),
            self.unit.as_uuid(),
            self.candidate.as_uuid(),
        ))
        .await;
        id
    }

    /// A granted candidate with a parsed resume on the application.
    async fn ready(&self, skills: &[&str]) -> (Uuid, Uuid, Uuid) {
        let grant = self.grant(ConsentAction::Granted).await;
        let document = self.document(self.application, None).await;
        let parse = self.parse(document, grant, skills).await;
        (grant, document, parse)
    }

    fn input(&self, application: Uuid) -> EvaluateFitInput {
        EvaluateFitInput {
            organization_id: self.org.as_uuid(),
            business_unit_id: self.unit.as_uuid(),
            application_id: application,
            in_bulk: false,
        }
    }

    async fn evaluate(&self) {
        self.jobs
            .evaluate(self.input(self.application))
            .await
            .expect("the job");
    }

    async fn standing_of(&self, application: Uuid) -> Standing {
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        let support = self
            .jobs
            .gateway
            .embedding_support(&mut tx, false)
            .await
            .expect("support");
        read::standings(
            &mut tx,
            &self.jobs.keys,
            &support,
            self.unit,
            &[application],
            self.now,
        )
        .await
        .expect("standings")[&application]
    }

    async fn standing(&self) -> Standing {
        self.standing_of(self.application).await
    }

    /// Runs the job while its next candidate request is held, and `meanwhile` with it.
    async fn evaluate_while(&self, meanwhile: impl Future<Output = ()>) {
        self.evaluate_input_while(self.input(self.application), meanwhile)
            .await;
    }

    async fn evaluate_input_while(
        &self,
        input: EvaluateFitInput,
        meanwhile: impl Future<Output = ()>,
    ) {
        let (started, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        // The criterion vectors, which no run of these tests has stored yet, come first.
        self.fake.script_embed(EmbedStep::Answer);
        self.fake.script_embed(EmbedStep::Gated {
            started: started.clone(),
            release: release.clone(),
        });
        let run = async { self.jobs.evaluate(input).await.expect("the job") };
        tokio::join!(run, async {
            started.notified().await;
            meanwhile.await;
            release.notify_one();
        });
    }

    fn skill_requests(&self) -> usize {
        let requests = self.fake.embed_requests();
        requests.iter().filter(|r| r.purpose == "fit.embed").count()
    }

    async fn scores(&self) -> i64 {
        self.count("application_fit_evaluations").await
    }
}

fn scored(standing: Standing) -> u8 {
    match standing {
        Standing::Scored { score_halves, .. } => score_halves,
        other => panic!("not scored: {other:?}"),
    }
}

#[tokio::test]
async fn an_evaluation_stores_one_score_and_an_audit_row_without_recruiter_text() {
    let f = fixture().await;
    f.ready(&["Rust", "Kubernetes   Canary-7f3a"]).await;
    f.evaluate().await;

    // Equal normalized texts give equal vectors, so both criteria match fully.
    assert_eq!(scored(f.standing().await), 10);
    assert_eq!(f.fake.embed_requests().len(), 2);
    let weights: String = f
        .sql("SELECT weights FROM ai_scoring_audit_logs WHERE feature = 'fit.score'")
        .await;
    assert!(!weights.contains("canary"), "{weights}");
    assert!(weights.contains(&Uuid::from_u128(2).to_string()));
    let outcome: String = f.sql("SELECT outcome FROM ai_audit_payloads").await;
    assert!(outcome.contains(CANARY));
    assert!(outcome.contains("usage_record_ids"));
    assert_eq!(
        f.count("ai_call_finalizations WHERE subject_kind = 'application'")
            .await,
        1
    );
    let linked: bool = f
        .sql(
            "SELECT e.ai_audit_entry_id = l.id FROM application_fit_evaluations e,
             ai_scoring_audit_logs l",
        )
        .await;
    assert!(linked);

    // A current evaluation costs a read: no request, no row.
    f.evaluate().await;
    assert_eq!(f.fake.embed_requests().len(), 2);
    assert_eq!(f.count("ai_scoring_audit_logs").await, 1);
}

#[tokio::test]
async fn an_audit_read_names_a_criterion_until_the_payload_is_erased() {
    let f = fixture().await;
    f.ready(&["Rust"]).await;
    f.evaluate().await;
    let names = async || -> Vec<String> {
        let mut tx = testing::tenant_tx(&f.pool, f.org).await;
        let entries = ai_audit::list(&mut tx, AiAuditFilter::default(), None, 10)
            .await
            .expect("list");
        let criteria = &entries[0].weights.criteria;
        criteria.iter().map(|c| c.name.clone()).collect()
    };
    assert_eq!(names().await, ["Rust", CANARY]);
    f.run("DELETE FROM ai_audit_payloads").await;
    assert_eq!(
        names().await,
        [1_u128, 2].map(|id| Uuid::from_u128(id).to_string())
    );
}

/// One write is one refresh of the candidate's ranking state, inside the job gate that a
/// settings save waits for.
#[tokio::test]
async fn a_stored_score_writes_its_evaluation_once() {
    let f = fixture().await;
    sqlx::raw_sql(
        "CREATE TABLE evaluation_writes (op text NOT NULL);
         CREATE FUNCTION count_evaluation_write() RETURNS trigger LANGUAGE plpgsql AS
             $$ BEGIN INSERT INTO evaluation_writes VALUES (TG_OP); RETURN NULL; END $$;
         CREATE TRIGGER count_evaluation_writes AFTER INSERT OR UPDATE
             ON application_fit_evaluations
             FOR EACH ROW EXECUTE FUNCTION count_evaluation_write();",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    f.ready(&["Rust"]).await;

    f.evaluate().await;
    assert_eq!(f.count("evaluation_writes").await, 1);

    // A re-score replaces the row, and names the audit row of the new score.
    f.criteria(&[("Rust", 50), (CANARY, 50)]).await;
    f.evaluate().await;
    assert_eq!(f.count("evaluation_writes").await, 2);
    assert_eq!(f.count("ai_scoring_audit_logs").await, 2);
    let linked: bool = f
        .sql(
            "SELECT e.ai_audit_entry_id = (SELECT id FROM ai_scoring_audit_logs
                 ORDER BY chain_seq DESC LIMIT 1) FROM application_fit_evaluations e",
        )
        .await;
    assert!(linked);
}

#[tokio::test]
async fn without_consent_no_provider_is_called() {
    let f = fixture().await;
    f.evaluate().await;
    assert!(f.fake.embed_requests().is_empty());
    assert_eq!(f.events("ai.skipped_no_consent").await, 1);
    assert_eq!(f.standing().await, Standing::NotScored(Reason::NoConsent));
}

#[tokio::test]
async fn each_reason_is_reported_and_none_calls_the_provider() {
    let f = fixture().await;
    let grant = f.grant(ConsentAction::Granted).await;
    assert_eq!(f.standing().await, Standing::NotScored(Reason::NoResume));
    let document = f.document(f.application, None).await;
    assert_eq!(f.standing().await, Standing::Pending(Reason::ParsePending));
    f.run(&format!(
        "INSERT INTO resume_parses (id, organization_id, business_unit_id, candidate_id,
             document_id, status, extractor, parser_version, failure_code, received_on,
             created_at)
         VALUES (gen_random_uuid(), '{}', '{}', '{}', '{document}', 'failed', 'pdf_text', 'rp1',
             'unreadable', '2026-12-01', now())",
        f.org.as_uuid(),
        f.unit.as_uuid(),
        f.candidate.as_uuid()
    ))
    .await;
    assert_eq!(f.standing().await, Standing::NotScored(Reason::ParseFailed));
    f.parse(document, grant, &["Rust"]).await;
    assert_eq!(f.standing().await, Standing::Pending(Reason::Stale));
    f.criteria(&[]).await;
    assert_eq!(f.standing().await, Standing::NotScored(Reason::NoCriteria));
    f.evaluate().await;
    f.criteria(&[("Rust", 100)]).await;

    for (resolver, reason) in [
        (StaticCredentialResolver::none(), Reason::AiNotConfigured),
        // A provider with no embedding model, as Anthropic.
        (
            StaticCredentialResolver::new(config(None)),
            Reason::CapabilityUnsupported,
        ),
    ] {
        let mut jobs = f.jobs.clone();
        let clock = Arc::new(ManualClock::new(f.now));
        jobs.gateway = gateway(&f.pool, f.fake.clone(), clock, resolver);
        jobs.evaluate(f.input(f.application))
            .await
            .expect("the job");
        let mut tx = testing::tenant_tx(&f.pool, f.org).await;
        let support = jobs
            .gateway
            .embedding_support(&mut tx, false)
            .await
            .unwrap();
        let standing = read::standings(
            &mut tx,
            &jobs.keys,
            &support,
            f.unit,
            &[f.application],
            f.now,
        )
        .await
        .unwrap()[&f.application];
        assert_eq!(standing, Standing::NotScored(reason));
    }
    assert!(f.fake.embed_requests().is_empty());
}

#[tokio::test]
async fn a_failed_candidate_call_leaves_one_record_until_its_inputs_change() {
    let f = fixture().await;
    f.ready(&["Rust"]).await;
    f.fake.script_embed(EmbedStep::Answer);
    f.fake.script_embed_failure(LlmError::AuthenticationFailed);
    f.evaluate().await;

    assert_eq!(f.scores().await, 0);
    assert_eq!(f.count("candidate_skill_embeddings").await, 0);
    assert_eq!(f.events("ai.failed_after_call").await, 1);
    assert_eq!(
        f.standing().await,
        Standing::NotScored(Reason::EvaluationFailed)
    );
    f.criteria(&[("Go", 100)]).await;
    assert_eq!(f.standing().await, Standing::Pending(Reason::Stale));
}

#[tokio::test]
async fn settings_that_change_during_the_call_give_no_stale_score() {
    let f = fixture().await;
    f.ready(&["Rust"]).await;
    f.evaluate_while(async {
        f.run(&format!(
            "UPDATE jobs SET match_settings_version = 2 WHERE id = '{}'",
            f.job
        ))
        .await;
    })
    .await;
    assert_eq!(f.scores().await, 0);
    assert_eq!(f.events("ai.discarded_superseded").await, 1);
    assert_eq!(f.queue.take_evaluations(), [f.input(f.application)]);

    f.evaluate().await;
    let version: i32 = f
        .sql("SELECT settings_version FROM application_fit_evaluations")
        .await;
    assert_eq!(version, 2);

    // A run that reused every vector sent nothing, so it leaves no record.
    f.run(&format!(
        "UPDATE jobs SET match_settings_version = 3 WHERE id = '{}'",
        f.job
    ))
    .await;
    f.evaluate().await;
    assert_eq!(f.events("ai.discarded_superseded").await, 1);
    let cache_only: i64 = f
        .count("ai_scoring_audit_logs WHERE usage_record_id IS NULL")
        .await;
    assert_eq!(cache_only, 1);
}

#[tokio::test]
async fn an_older_run_never_replaces_the_score_a_newer_one_committed() {
    let f = fixture().await;
    f.ready(&["Rust"]).await;
    // The older run is held at its candidate call; a second run of the same inputs commits.
    f.evaluate_while(async {
        // As if the wait between claims on these inputs were over.
        f.run("UPDATE ai_fit_call_claims SET claimed_at = NULL")
            .await;
        f.evaluate().await;
    })
    .await;
    assert_eq!(f.scores().await, 1);
    let revision: i64 = f
        .sql("SELECT revision FROM application_fit_evaluations")
        .await;
    assert_eq!(revision, 1);
    assert_eq!(f.events("ai.discarded_superseded").await, 1);
    assert_eq!(f.count("ai_scoring_audit_logs").await, 1);
}

#[tokio::test]
async fn a_newer_parse_or_a_selected_document_supersedes_the_run() {
    let f = fixture().await;
    let (grant, document, _) = f.ready(&["Rust"]).await;
    f.evaluate_while(async {
        f.parse(document, grant, &["Go"]).await;
    })
    .await;
    assert_eq!(f.scores().await, 0);

    // The first run kept the criterion vectors, so the next request is the candidate one.
    let (started, release) = f.hold_skill_request(0);
    tokio::join!(f.evaluate(), async {
        started.notified().await;
        let other = f.document(f.application, None).await;
        f.parse(other, grant, &["SQL"]).await;
        f.run(&format!(
            "UPDATE applications SET resume_document_id = '{other}' WHERE id = '{}'",
            f.application
        ))
        .await;
        release.notify_one();
    });
    assert_eq!(f.scores().await, 0);
    assert_eq!(f.events("ai.discarded_superseded").await, 2);
}

#[tokio::test]
async fn a_withdrawal_reaches_no_later_request_and_stores_nothing() {
    let f = fixture().await;
    f.ready(&["Rust"]).await;
    // Held on the criterion vectors, which carry no candidate data.
    let (started, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    f.fake.script_embed(EmbedStep::Gated {
        started: started.clone(),
        release: release.clone(),
    });
    tokio::join!(f.evaluate(), async {
        started.notified().await;
        f.grant(ConsentAction::Withdrawn).await;
        release.notify_one();
    });
    assert_eq!(f.skill_requests(), 0);
    assert_eq!(f.events("ai.skipped_no_consent").await, 1);

    let f = fixture().await;
    f.ready(&["Rust"]).await;
    f.evaluate_while(async {
        f.grant(ConsentAction::Withdrawn).await;
    })
    .await;
    assert_eq!(f.scores().await, 0);
    assert_eq!(f.count("candidate_skill_embeddings").await, 0);
    assert_eq!(f.events("ai.discarded_consent_changed").await, 1);
}

#[tokio::test]
async fn a_split_batch_is_one_call_with_one_outcome() {
    let skills: Vec<String> = (0..100).map(|n| format!("skill {n}")).collect();
    let skills: Vec<&str> = skills.iter().map(String::as_str).collect();

    let f = fixture_with(FakeProvider::new().with_embed_batch_limit(40)).await;
    f.ready(&skills).await;
    f.evaluate().await;
    assert_eq!(f.skill_requests(), 3);
    let outcome: String = f.sql("SELECT outcome FROM ai_audit_payloads").await;
    let outcome: Value = serde_json::from_str(&outcome).unwrap();
    assert_eq!(outcome["usage_record_ids"].as_array().unwrap().len(), 3);
    assert_eq!(f.count("ai_scoring_audit_logs").await, 1);

    let f = fixture_with(FakeProvider::new().with_embed_batch_limit(40)).await;
    f.ready(&skills).await;
    f.evaluate_while(async {
        f.grant(ConsentAction::Withdrawn).await;
        f.grant(ConsentAction::Granted).await;
    })
    .await;
    assert_eq!(f.skill_requests(), 1);
    assert_eq!(f.scores().await, 0);
    let listed: i32 = f
        .sql(
            "SELECT jsonb_array_length(details -> 'usage_record_ids') FROM audit_logs
             WHERE action = 'ai.discarded_consent_changed'",
        )
        .await;
    assert_eq!(listed, 1);
}

impl Fixture {
    /// Runs the queued evaluations until none is left, with a bound that a loop would pass.
    async fn drain(&self) {
        let mut runs = 0;
        loop {
            let queued = self.queue.take_evaluations();
            if queued.is_empty() {
                return;
            }
            for input in queued {
                runs += 1;
                assert!(runs <= 5, "the evaluation enqueues itself without end");
                self.jobs.evaluate(input).await.expect("the job");
            }
        }
    }
}

#[tokio::test]
async fn a_changed_vector_size_is_embedded_again_once() {
    let mut f = fixture().await;
    f.ready(&["Rust"]).await;
    f.evaluate().await;
    // The model behind the same provider, endpoint and name now answers in another size.
    let fake = Arc::new(FakeProvider::new().with_dimensions(8));
    f.jobs.gateway = gateway(
        &f.pool,
        fake.clone(),
        Arc::new(ManualClock::new(f.now)),
        StaticCredentialResolver::new(config(Some("fake-embed"))),
    );
    f.fake = fake;
    f.criteria(&[("Rust", 60), ("Go", 40)]).await;
    f.evaluate().await;
    f.drain().await;

    // One run finds the old space; the next one embeds the criteria and the skills in the new.
    assert_eq!(f.fake.embed_requests().len(), 3);
    assert_eq!(f.scores().await, 1);
    scored(f.standing().await);
    assert_eq!(
        f.count("candidate_skill_embeddings WHERE dimensions <> 8")
            .await,
        0
    );
    assert_eq!(
        f.count("job_criterion_embeddings WHERE dimensions <> 8")
            .await,
        0
    );
}

#[tokio::test]
async fn replies_of_two_sizes_in_one_run_end_it_as_failed() {
    let f = fixture().await;
    f.ready(&["Rust"]).await;
    f.fake.script_embed(EmbedStep::Answer);
    f.fake.script_embed(EmbedStep::Resized(8));
    f.evaluate().await;

    assert!(f.queue.take_evaluations().is_empty());
    assert_eq!(f.scores().await, 0);
    assert_eq!(f.events("ai.failed_after_call").await, 1);
    assert_eq!(
        f.standing().await,
        Standing::NotScored(Reason::EvaluationFailed)
    );
}

/// The purge reads no image.
struct NoImage;

impl ImageSanitizer for NoImage {
    fn sanitize<'a>(
        &'a self,
        _format: ImageFormat,
        _image: &'a [u8],
    ) -> BoxFuture<'a, Result<Vec<u8>, ImageFailure>> {
        Box::pin(async { Err(ImageFailure::Operator) })
    }
}

/// Reads a resume's bytes as nothing: the purge reads no document.
struct NoText;

impl TextExtractor for NoText {
    fn extract<'a>(
        &'a self,
        _extractor: Extractor,
        _document: &'a [u8],
    ) -> ats_core::ai::BoxFuture<'a, Result<Extracted, ExtractionFailure>> {
        Box::pin(async { Err(ExtractionFailure::Operator) })
    }
}

#[tokio::test]
async fn a_new_grant_shows_no_earlier_score_and_the_purge_scores_again() {
    let f = fixture().await;
    let (_, document, _) = f.ready(&["Rust"]).await;
    f.evaluate().await;
    f.grant(ConsentAction::Withdrawn).await;
    assert_eq!(f.standing().await, Standing::NotScored(Reason::NoConsent));
    let second = f.grant(ConsentAction::Granted).await;
    assert_eq!(f.standing().await, Standing::Pending(Reason::Stale));
    let requests = f.fake.embed_requests().len();
    f.evaluate().await;
    assert_eq!(f.fake.embed_requests().len(), requests);

    let purge = ResumeJobs {
        pool: f.pool.clone(),
        keys: f.jobs.keys.clone(),
        gateway: f.jobs.gateway.clone(),
        store: None,
        extractor: Arc::new(NoText),
        images: Arc::new(NoImage),
        queue: f.jobs.queue.clone(),
        clock: f.jobs.clock.clone(),
        lock_timeout: f.jobs.lock_timeout,
    };
    purge
        .purge(ats_core::queue::PurgeAiDerivedInput {
            organization_id: f.org.as_uuid(),
            business_unit_id: f.unit.as_uuid(),
            candidate_id: f.candidate.as_uuid(),
        })
        .await
        .expect("purge");
    assert_eq!(f.scores().await, 0);
    assert_eq!(f.count("candidate_skill_embeddings").await, 0);
    assert_eq!(f.queue.take_evaluations(), [f.input(f.application)]);

    f.parse(document, second, &["Rust"]).await;
    f.evaluate().await;
    scored(f.standing().await);
    assert_eq!(f.skill_requests(), 2);
}

#[tokio::test]
async fn a_changed_endpoint_reuses_no_vector_and_shows_no_old_score() {
    let f = fixture().await;
    f.ready(&["Rust"]).await;
    f.evaluate().await;
    let mut changed = config(Some("fake-embed"));
    changed.base_url = Some("https://other.example.test".to_owned());
    let mut jobs = f.jobs.clone();
    let clock = Arc::new(ManualClock::new(f.now));
    jobs.gateway = gateway(
        &f.pool,
        f.fake.clone(),
        clock,
        StaticCredentialResolver::new(changed),
    );
    let mut tx = testing::tenant_tx(&f.pool, f.org).await;
    let support = jobs
        .gateway
        .embedding_support(&mut tx, false)
        .await
        .unwrap();
    let standing = read::standings(
        &mut tx,
        &jobs.keys,
        &support,
        f.unit,
        &[f.application],
        f.now,
    )
    .await
    .unwrap()[&f.application];
    assert_eq!(standing, Standing::Pending(Reason::Stale));
    drop(tx);
    jobs.evaluate(f.input(f.application))
        .await
        .expect("the job");
    assert_eq!(f.fake.embed_requests().len(), 4);
}

#[tokio::test]
async fn reevaluation_and_the_hooks_ask_only_for_open_jobs() {
    let f = fixture().await;
    let (_, _, _) = f.ready(&["Rust"]).await;
    let input = ReevaluateFitInput {
        organization_id: f.org.as_uuid(),
        business_unit_id: f.unit.as_uuid(),
        job_id: f.job,
    };
    let hooks = async || {
        let keys = testing::digest_keys();
        let hooks = Hooks {
            keys: &keys,
            queue: &f.queue,
        };
        let mut tx = testing::tenant_tx(&f.pool, f.org).await;
        hooks
            .consent_granted(&mut tx, f.unit, f.candidate)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    };
    f.jobs.reevaluate(input).await.expect("the job");
    let in_bulk = EvaluateFitInput {
        in_bulk: true,
        ..f.input(f.application)
    };
    assert_eq!(f.queue.take_evaluations(), [in_bulk]);
    hooks().await;
    assert_eq!(f.queue.take_evaluations(), [f.input(f.application)]);
    f.evaluate().await;
    f.jobs.reevaluate(input).await.expect("the job");
    assert!(f.queue.take_evaluations().is_empty());

    // Unpublished, edited: every read is pending, and nothing is asked until it opens again.
    f.run(&format!(
        "UPDATE jobs SET status = 'draft' WHERE id = '{}'",
        f.job
    ))
    .await;
    f.criteria(&[("Rust", 100)]).await;
    assert_eq!(f.standing().await, Standing::Pending(Reason::Stale));
    f.jobs.reevaluate(input).await.expect("the job");
    hooks().await;
    assert!(f.queue.take_evaluations().is_empty());
    f.open_job().await;
    f.jobs.reevaluate(input).await.expect("the job");
    assert_eq!(f.queue.take_evaluations().len(), 1);
}

impl Fixture {
    /// A store holding each mailed file, which an export signs a link to. The directory lives
    /// as long as the store is read.
    async fn mailed_files(&self) -> (tempfile::TempDir, LocalFsObjectStore) {
        let files = tempfile::tempdir().expect("a directory");
        let store = LocalFsObjectStore::new(
            files.path().to_owned(),
            Secret::new(vec![7; 32]),
            1 << 20,
            self.jobs.clock.clone(),
        );
        // The export signs a link to each mailed file, so the file must be in the store.
        let mailed: Vec<Uuid> = self
            .sql(
                "SELECT coalesce(array_agg(id), '{}') FROM candidate_documents
                 WHERE channel = 'inbound_email'",
            )
            .await;
        for document in mailed {
            store
                .put(
                    &self.object_key(document),
                    b"%PDF-1.7\n%%EOF\n",
                    ContentKind::Pdf,
                )
                .await
                .expect("stored");
        }
        (files, store)
    }

    /// The staff export as text.
    async fn export(&self) -> String {
        let token = testing::insert_session(&self.pool, self.org, self.owner, self.now).await;
        let staff = sessions::resolve(&self.pool, &token, self.now)
            .await
            .unwrap()
            .unwrap()
            .1
            .unwrap();
        let (_files, store) = self.mailed_files().await;
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        let exported = testing::export_document(
            &mut tx,
            &CandidateRef {
                business_unit_id: self.unit,
                candidate_id: self.candidate,
                at: self.now,
            },
            &export::Caller {
                audience: &ExportAudience::Staff(staff),
                actor: Actor::User(self.owner),
                trace_id: None,
            },
            export::ExportFor::NewRequest,
            &registry::ExportContext {
                white_label_rpo: false,
                share_grant: None,
                keys: &testing::digest_keys(),
                store: Some(&store as &dyn ObjectStore),
                clock: self.jobs.clock.as_ref(),
            },
        )
        .await
        .expect("export");
        tx.commit().await.unwrap();
        exported.to_string()
    }

    /// The export the candidate downloads in the portal, as text.
    async fn candidate_export(&self) -> String {
        let (_files, store) = self.mailed_files().await;
        let (_, token) = testing::insert_portal_session(
            &self.pool,
            self.org,
            self.unit,
            self.candidate,
            "ana@acme.test",
            self.now,
        )
        .await;
        let clock = self.jobs.clock.as_ref();
        let principal = ats_core::portal::sessions::authenticate(
            &self.pool,
            &testing::digest_keys(),
            &token,
            clock,
        )
        .await
        .unwrap()
        .expect("a portal session");
        let mut tx = principal
            .begin(&self.pool, ats_core::portal::PortalAccess::Write, clock)
            .await
            .unwrap()
            .expect("a live session");
        let exported = testing::export_document(
            &mut tx,
            &CandidateRef {
                business_unit_id: self.unit,
                candidate_id: self.candidate,
                at: self.now,
            },
            &export::Caller {
                audience: &ExportAudience::Candidate(principal),
                actor: Actor::Candidate(self.candidate),
                trace_id: None,
            },
            export::ExportFor::NewRequest,
            &registry::ExportContext {
                white_label_rpo: false,
                share_grant: None,
                keys: &testing::digest_keys(),
                store: Some(&store as &dyn ObjectStore),
                clock,
            },
        )
        .await
        .expect("export");
        tx.commit().await.unwrap();
        exported.to_string()
    }
}

/// The `fit.score` and `fit.explain` entries name their criteria in both exports (ADR 0016 A6),
/// by ID once the payload is gone.
#[tokio::test]
async fn both_exports_name_the_criteria_of_scores_and_explanations() {
    let f = fixture().await;
    // A mailed resume: the export signs a link to it, and `export` stores the file.
    let grant = f.grant(ConsentAction::Granted).await;
    let document = f.document(f.application, Some("ana@acme.test")).await;
    f.parse(document, grant, &["Rust"]).await;
    f.evaluate().await;
    f.explain().await;

    let named = [json!("Rust"), json!(CANARY)];
    for export in [f.export().await, f.candidate_export().await] {
        assert_eq!(criterion_names(&export, "fit.score"), named, "{export}");
        assert_eq!(criterion_names(&export, "fit.explain"), named, "{export}");
    }

    f.run("DELETE FROM ai_audit_payloads").await;
    let ids = [1_u128, 2].map(|id| json!(Uuid::from_u128(id).to_string()));
    for export in [f.export().await, f.candidate_export().await] {
        assert_eq!(criterion_names(&export, "fit.score"), ids, "{export}");
        assert_eq!(criterion_names(&export, "fit.explain"), ids, "{export}");
    }
}

/// The criterion names of the export's one entry of `feature`.
fn criterion_names(export: &str, feature: &str) -> Vec<Value> {
    let export: Value = serde_json::from_str(export).expect("a JSON document");
    let entry = export["ai_evaluations"]
        .as_array()
        .expect("the AI evaluations")
        .iter()
        .find(|entry| entry["feature"] == feature)
        .unwrap_or_else(|| panic!("no {feature} entry: {export}"));
    entry["weights"]["criteria"]
        .as_array()
        .expect("criteria")
        .iter()
        .map(|criterion| criterion["name"].clone())
        .collect()
}

#[tokio::test]
async fn exports_withhold_the_score_of_another_grant_and_of_a_previous_address() {
    let f = fixture().await;
    let grant = f.grant(ConsentAction::Granted).await;
    let document = f.document(f.application, Some("ana@acme.test")).await;
    f.parse(document, grant, &["private-marker-5e1"]).await;
    // Scored twice: the second score comes from stored vectors alone.
    f.evaluate().await;
    f.run(&format!(
        "UPDATE jobs SET match_settings_version = 2 WHERE id = '{}'",
        f.job
    ))
    .await;
    f.evaluate().await;
    let export = f.export().await;
    assert!(export.contains("score_100"));
    assert!(export.contains("private-marker-5e1"));

    f.run(&format!(
        "UPDATE candidates SET email = 'new@acme.test' WHERE id = '{}'",
        f.candidate.as_uuid()
    ))
    .await;
    let export = f.export().await;
    assert!(!export.contains("private-marker-5e1"), "{export}");
    assert!(!export.contains("fit.score"), "{export}");
    assert!(export.contains("application_fit_evaluations"), "{export}");
    assert!(export.contains("partial"));

    f.run(&format!(
        "UPDATE candidates SET email = 'ana@acme.test' WHERE id = '{}'",
        f.candidate.as_uuid()
    ))
    .await;
    f.grant(ConsentAction::Withdrawn).await;
    f.grant(ConsentAction::Granted).await;
    let export = f.export().await;
    assert!(!export.contains("score_100"), "{export}");
}

/// §6.7: with stored vectors for 20 criteria and 100 skills, an evaluation (no provider call)
/// stays under 150 ms at the 95th percentile over 200 evaluations.
#[tokio::test]
async fn an_evaluation_of_stored_vectors_meets_the_latency_budget() {
    let f = fixture().await;
    let names: Vec<String> = (0..20).map(|n| format!("criterion {n}")).collect();
    let criteria: Vec<(&str, u8)> = names.iter().map(|name| (name.as_str(), 5)).collect();
    f.criteria(&criteria).await;
    let skills: Vec<String> = (0..100).map(|n| format!("skill {n}")).collect();
    let skills: Vec<&str> = skills.iter().map(String::as_str).collect();
    f.ready(&skills).await;
    f.evaluate().await;

    let mut taken = Vec::new();
    for version in 2..202 {
        f.run(&format!(
            "UPDATE jobs SET match_settings_version = {version} WHERE id = '{}'",
            f.job
        ))
        .await;
        let started = std::time::Instant::now();
        f.evaluate().await;
        taken.push(started.elapsed());
    }
    assert_eq!(f.fake.embed_requests().len(), 2);
    assert_eq!(f.count("ai_scoring_audit_logs").await, 201);
    taken.sort_unstable();
    let p95 = taken[189];
    assert!(p95 < Duration::from_millis(150), "p95 {p95:?}");
}

#[test]
fn another_organization_reaches_no_score_and_no_application() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (f, other) = runtime.block_on(async {
        let f = fixture().await;
        f.ready(&["Rust"]).await;
        f.evaluate().await;
        let other = testing::create_organization(&f.pool, "globex").await;
        (f, other)
    });
    let mut runner = TestRunner::new(Config {
        cases: 16,
        ..Config::default()
    });
    let ids = (
        proptest::bool::ANY,
        proptest::bool::ANY,
        proptest::bool::ANY,
    );
    runner
        .run(&ids, |(own_organization, own_unit, own_ids)| {
            if own_organization && own_unit && own_ids {
                return Ok(());
            }
            runtime.block_on(async {
                let organization = if own_organization { f.org } else { other.0 };
                let unit = if own_unit { f.unit } else { other.1 };
                let pick = |own: Uuid| if own_ids { own } else { Uuid::new_v4() };
                let requests = f.fake.embed_requests().len();
                let rows = f.count("ai_scoring_audit_logs").await;
                f.jobs
                    .evaluate(EvaluateFitInput {
                        organization_id: organization.as_uuid(),
                        business_unit_id: unit.as_uuid(),
                        application_id: pick(f.application),
                        in_bulk: false,
                    })
                    .await
                    .expect("the job");
                f.jobs
                    .reevaluate(ReevaluateFitInput {
                        organization_id: organization.as_uuid(),
                        business_unit_id: unit.as_uuid(),
                        job_id: pick(f.job),
                    })
                    .await
                    .expect("the job");
                let mut tx = testing::tenant_tx(&f.pool, organization).await;
                let support = f
                    .jobs
                    .gateway
                    .embedding_support(&mut tx, false)
                    .await
                    .unwrap();
                let standings = read::standings(
                    &mut tx,
                    &f.jobs.keys,
                    &support,
                    unit,
                    &[pick(f.application)],
                    f.now,
                )
                .await
                .unwrap();
                assert!(standings.is_empty());
                assert_eq!(f.fake.embed_requests().len(), requests);
                assert_eq!(f.count("ai_scoring_audit_logs").await, rows);
                assert!(f.queue.take_evaluations().is_empty());
            });
            Ok(())
        })
        .unwrap();
}

impl Fixture {
    /// Runs `run` while another transaction holds the row `lock` selects, and releases it once a
    /// waiter has timed out on it. The lock is taken once `ready` ends, and `release` then lets a
    /// held request answer.
    async fn against_a_lock(
        &self,
        lock: &str,
        ready: impl Future<Output = ()>,
        release: Option<Arc<Notify>>,
        run: impl Future<Output = ()>,
    ) {
        let waiting = async || -> i64 {
            self.sql(
                "SELECT count(*) FROM pg_stat_activity
                 WHERE datname = current_database() AND wait_event_type = 'Lock'",
            )
            .await
        };
        tokio::join!(run, async {
            ready.await;
            let mut holder = self.pool.begin().await.unwrap();
            sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
                .execute(&mut *holder)
                .await
                .unwrap();
            sqlx::query(lock).execute(&mut *holder).await.unwrap();
            if let Some(release) = release {
                release.notify_one();
            }
            // Readiness is what the database reports, never a wait for a time.
            while waiting().await == 0 {
                tokio::task::yield_now().await;
            }
            while waiting().await != 0 {
                tokio::task::yield_now().await;
            }
            holder.rollback().await.unwrap();
        });
    }

    /// Holds the `nth` candidate request: the next embedding requests are the criterion one and
    /// then the candidate ones.
    fn hold_skill_request(&self, nth: usize) -> (Arc<Notify>, Arc<Notify>) {
        let (started, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        for _ in 0..nth {
            self.fake.script_embed(EmbedStep::Answer);
        }
        self.fake.script_embed(EmbedStep::Gated {
            started: started.clone(),
            release: release.clone(),
        });
        (started, release)
    }

    /// The content-free records of candidate calls, and the scores' audit rows.
    async fn outcomes(&self) -> (i64, i64, i64) {
        (
            self.count("ai_scoring_audit_logs").await,
            self.events("ai.failed_after_call").await,
            self.events("ai.discarded_superseded").await,
        )
    }

    /// Turns `document` into a Fast Apply one, whose submission is not confirmed.
    async fn by_fast_apply(&self, document: Uuid) {
        self.run(&format!(
            "UPDATE candidate_documents SET channel = 'fast_apply' WHERE id = '{document}'"
        ))
        .await;
    }

    /// Confirms the submission of `document` under the candidate's address.
    async fn confirm(&self, document: Uuid) {
        let digest = testing::digest_keys()
            .proof_key_digest(self.org, ProofKind::Email, "ana@acme.test")
            .to_array();
        self.run(&format!(
            "INSERT INTO application_submissions (id, organization_id, business_unit_id, job_id,
                 reference, contact_key_kind, contact_key_digest, submitted_contact, upload,
                 knockout_answers, knockout_flagged, privacy_notice, form_revision, source,
                 pending_consents, created_at, confirmed_at, confirmed_via, kind, candidate_id,
                 application_id, document_id)
             VALUES (gen_random_uuid(), '{}', '{}', '{}', '0123ABCD', 'email',
                 decode('{}', 'hex'), '{{}}', '{{}}', '[]', false, '{{}}', 'r1', 'career_site',
                 '[]', now(), now(), 'email_link', 'initial', '{}', '{}', '{document}')",
            self.org.as_uuid(),
            self.unit.as_uuid(),
            self.job,
            hex::encode(digest),
            self.candidate.as_uuid(),
            self.application,
        ))
        .await;
        self.record_addresses().await;
    }

    async fn evaluation_row(&self) -> String {
        self.sql("SELECT row_to_json(e)::text FROM application_fit_evaluations e")
            .await
    }
}

fn many_skills() -> Vec<String> {
    (0..100).map(|n| format!("skill {n}")).collect()
}

#[tokio::test]
async fn a_lock_timeout_after_a_split_batch_dispatches_nothing_again() {
    let names = many_skills();
    let skills: Vec<&str> = names.iter().map(String::as_str).collect();
    let mut f = fixture_with(FakeProvider::new().with_embed_batch_limit(40)).await;
    f.jobs.lock_timeout = Duration::from_millis(500);
    f.ready(&skills).await;
    let (started, release) = f.hold_skill_request(3);

    let lock = format!(
        "SELECT 1 FROM candidates WHERE id = '{}' FOR UPDATE",
        f.candidate.as_uuid()
    );
    f.against_a_lock(
        &lock,
        started.notified(),
        Some(release.clone()),
        f.evaluate(),
    )
    .await;

    assert_eq!(f.skill_requests(), 3);
    assert_eq!(f.scores().await, 1);
    assert_eq!(f.outcomes().await, (1, 0, 0));
    let outcome: String = f.sql("SELECT outcome FROM ai_audit_payloads").await;
    let outcome: Value = serde_json::from_str(&outcome).unwrap();
    assert_eq!(outcome["usage_record_ids"].as_array().unwrap().len(), 3);
}

#[tokio::test]
async fn a_retried_finalization_leaves_one_record() {
    for branch in ["stored", "failed", "superseded"] {
        let mut f = fixture().await;
        f.jobs.lock_timeout = Duration::from_millis(500);
        f.ready(&["Rust"]).await;
        f.fake.script_embed(EmbedStep::Answer);
        match branch {
            "failed" => {
                for _ in 0..3 {
                    f.fake.script_embed_failure(LlmError::ProviderUnavailable);
                }
            }
            "superseded" => {
                let (started, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
                f.fake.script_embed(EmbedStep::Gated {
                    started: started.clone(),
                    release: release.clone(),
                });
                let changed = async {
                    started.notified().await;
                    f.run(&format!(
                        "UPDATE jobs SET match_settings_version = 2 WHERE id = '{}'",
                        f.job
                    ))
                    .await;
                };
                let held = release.clone();
                f.against_a_lock(&locked_application(&f), changed, Some(held), f.evaluate())
                    .await;
                assert_eq!(f.outcomes().await, (0, 0, 1), "{branch}");
                continue;
            }
            _ => {}
        }
        f.against_a_lock(&locked_application(&f), async {}, None, f.evaluate())
            .await;
        let expected = if branch == "stored" {
            (1, 0, 0)
        } else {
            (0, 1, 0)
        };
        assert_eq!(f.outcomes().await, expected, "{branch}");
        assert_eq!(f.skill_requests(), if branch == "stored" { 1 } else { 3 });
    }
}

fn locked_application(f: &Fixture) -> String {
    format!(
        // Blocks the finalization, and not the foreign key of a claim.
        "SELECT 1 FROM applications WHERE id = '{}' FOR NO KEY UPDATE",
        f.application
    )
}

#[tokio::test]
async fn a_key_correction_stops_a_split_batch_after_the_request_underway() {
    let names = many_skills();
    let skills: Vec<&str> = names.iter().map(String::as_str).collect();
    for channel in ["inbound_email", "fast_apply"] {
        let f = fixture_with(FakeProvider::new().with_embed_batch_limit(40)).await;
        let grant = f.grant(ConsentAction::Granted).await;
        let sender = (channel == "inbound_email").then_some("ana@acme.test");
        let document = f.document(f.application, sender).await;
        if channel == "fast_apply" {
            f.by_fast_apply(document).await;
            f.confirm(document).await;
        }
        f.parse(document, grant, &skills).await;
        let (started, release) = f.hold_skill_request(1);
        tokio::join!(f.evaluate(), async {
            started.notified().await;
            f.run(&format!(
                "UPDATE candidates SET email = 'new@acme.test' WHERE id = '{}'",
                f.candidate.as_uuid()
            ))
            .await;
            release.notify_one();
        });

        assert_eq!(f.skill_requests(), 1, "{channel}");
        assert_eq!(f.scores().await, 0, "{channel}");
        assert_eq!(f.outcomes().await, (0, 0, 1), "{channel}");
        let listed: i32 = f
            .sql(
                "SELECT jsonb_array_length(details -> 'usage_record_ids') FROM audit_logs
                 WHERE action = 'ai.discarded_superseded'",
            )
            .await;
        assert_eq!(listed, 1, "{channel}");
        f.drain().await;
        assert_eq!(f.skill_requests(), 1, "{channel}");
        assert_eq!(f.standing().await, Standing::NotScored(Reason::NoResume));
    }
}

#[tokio::test]
async fn a_new_grant_during_the_criterion_call_sends_nothing_of_the_old_one() {
    let f = fixture().await;
    f.ready(&["Rust"]).await;
    let (started, release) = f.hold_skill_request(0);
    tokio::join!(f.evaluate(), async {
        started.notified().await;
        f.grant(ConsentAction::Withdrawn).await;
        f.grant(ConsentAction::Granted).await;
        release.notify_one();
    });
    assert_eq!(f.fake.embed_requests().len(), 1);
    assert_eq!(f.skill_requests(), 0);
    assert_eq!(f.scores().await, 0);
    assert_eq!(f.count("candidate_skill_embeddings").await, 0);
}

#[tokio::test]
async fn an_unconfirmed_fast_apply_document_counts_only_once_confirmed() {
    let f = fixture().await;
    let (grant, _, first) = f.ready(&["Rust"]).await;
    f.evaluate().await;
    let stored = f.evaluation_row().await;
    let requests = f.fake.embed_requests().len();

    let newer = f.document(f.application, None).await;
    f.by_fast_apply(newer).await;
    let second = f.parse(newer, grant, &["Cobol"]).await;
    f.evaluate().await;
    assert_eq!(f.fake.embed_requests().len(), requests);
    assert_eq!(f.evaluation_row().await, stored);

    f.confirm(newer).await;
    f.evaluate().await;
    let row: Value = serde_json::from_str(&f.evaluation_row().await).unwrap();
    assert_eq!(row["resume_parse_id"], json!(second));
    assert_ne!(row["resume_parse_id"], json!(first));
    assert_eq!(row["revision"], json!(2));
}

#[tokio::test]
async fn changed_criteria_and_a_parse_in_draft_are_scored_after_the_approval() {
    let f = fixture().await;
    let (grant, document, _) = f.ready(&["Rust"]).await;
    f.evaluate().await;
    let before: Vec<u8> = f
        .sql("SELECT criteria_digest FROM application_fit_evaluations")
        .await;
    let requests = f.fake.embed_requests().len();

    f.run(&format!(
        "UPDATE jobs SET status = 'draft' WHERE id = '{}'",
        f.job
    ))
    .await;
    f.criteria(&[("Go", 100)]).await;
    let parsed = f.parse(document, grant, &["Go"]).await;
    let input = ReevaluateFitInput {
        organization_id: f.org.as_uuid(),
        business_unit_id: f.unit.as_uuid(),
        job_id: f.job,
    };
    f.jobs.reevaluate(input).await.expect("the job");
    f.drain().await;
    assert_eq!(f.fake.embed_requests().len(), requests);
    assert_eq!(f.standing().await, Standing::Pending(Reason::Stale));

    f.open_job().await;
    f.jobs.reevaluate(input).await.expect("the job");
    f.drain().await;
    assert_eq!(scored(f.standing().await), 10);
    let after: Vec<u8> = f
        .sql("SELECT criteria_digest FROM application_fit_evaluations")
        .await;
    assert_ne!(before, after);
    let of: Uuid = f
        .sql("SELECT resume_parse_id FROM application_fit_evaluations")
        .await;
    assert_eq!(of, parsed);
}

/// The ranked list of §§6.8 and 7.6.
mod ranking {
    use ats_core::fit::MatchWeights;
    use ats_core::fit::ranking::{self, RankCursor, Ranking, RankingQuery, UnscoredReason};
    use ats_core::fit::settings::SettingsIssue;
    use ats_core::ids::JobId;

    use super::*;

    const FIRST: RankingQuery = RankingQuery {
        weights: None,
        stage: None,
        cursor: None,
        not_scored_cursor: None,
        limit: 50,
    };

    async fn page(f: &Fixture, query: RankingQuery) -> Result<Ranking, SettingsIssue> {
        let mut tx = testing::tenant_tx(&f.pool, f.org).await;
        let support = f
            .jobs
            .gateway
            .embedding_support(&mut tx, false)
            .await
            .expect("support");
        ranking::ranking(
            &mut tx,
            &f.jobs.keys,
            &support,
            f.unit,
            JobId::from_uuid(f.job),
            &query,
            f.now,
        )
        .await
        .expect("the ranking")
        .expect("the job")
    }

    async fn reasons(f: &Fixture) -> (usize, Vec<UnscoredReason>, u64) {
        let ranked = page(f, FIRST).await.unwrap();
        let reasons = ranked.not_scored.iter().map(|row| row.reason).collect();
        (ranked.items.len(), reasons, ranked.pending_count)
    }

    /// The list says of an application what its card says, at each step.
    #[tokio::test]
    async fn each_standing_is_listed_as_the_card_reports_it() {
        let f = fixture().await;
        let none = |reason| (0, vec![UnscoredReason::Standing(reason)], 0);
        assert_eq!(reasons(&f).await, none(Reason::NoConsent));
        let grant = f.grant(ConsentAction::Granted).await;
        assert_eq!(reasons(&f).await, none(Reason::NoResume));
        let document = f.document(f.application, None).await;
        assert_eq!(reasons(&f).await, (0, vec![], 1));
        f.parse(document, grant, &["Rust"]).await;
        assert_eq!(reasons(&f).await, (0, vec![], 1));
        f.evaluate().await;
        assert_eq!(reasons(&f).await, (1, vec![], 0));
        let card = scored(f.standing().await);
        assert_eq!(page(&f, FIRST).await.unwrap().items[0].score_halves, card);
        // A criteria change makes the stored score stale: nothing of it is listed.
        f.criteria(&[("Go", 100)]).await;
        assert_eq!(reasons(&f).await, (0, vec![], 1));
        f.criteria(&[]).await;
        assert_eq!(reasons(&f).await, none(Reason::NoCriteria));
        f.grant(ConsentAction::Withdrawn).await;
        assert_eq!(reasons(&f).await, none(Reason::NoConsent));
    }

    #[tokio::test]
    async fn a_failed_call_is_listed_as_failed() {
        let f = fixture().await;
        f.ready(&["Rust"]).await;
        f.fake.script_embed(EmbedStep::Answer);
        f.fake.script_embed_failure(LlmError::AuthenticationFailed);
        f.evaluate().await;
        let failed = Standing::NotScored(Reason::EvaluationFailed);
        assert_eq!(f.standing().await, failed);
        let listed = vec![UnscoredReason::Standing(Reason::EvaluationFailed)];
        assert_eq!(reasons(&f).await, (0, listed, 0));
    }

    #[tokio::test]
    async fn a_document_under_a_previous_address_ranks_nothing() {
        let f = fixture().await;
        let grant = f.grant(ConsentAction::Granted).await;
        let document = f.document(f.application, Some("ana@acme.test")).await;
        f.parse(document, grant, &["Rust"]).await;
        f.evaluate().await;
        assert_eq!(reasons(&f).await, (1, vec![], 0));
        f.run(&format!(
            "UPDATE candidates SET email = 'new@acme.test' WHERE id = '{}'",
            f.candidate.as_uuid()
        ))
        .await;
        let listed = vec![UnscoredReason::Standing(Reason::NoResume)];
        assert_eq!(reasons(&f).await, (0, listed, 0));
    }

    /// Three applications of the job, scored: one matches fully, two tie below it.
    async fn three(f: &mut Fixture) -> [Uuid; 3] {
        let (grant, ..) = f.ready(&["Cobol"]).await;
        f.evaluate().await;
        let mut applications = vec![f.application];
        for (index, skills) in [["Rust"], ["Cobol"]].into_iter().enumerate() {
            let email = format!("p{index}@acme.test");
            let candidate =
                testing::insert_candidate(&f.pool, f.org, f.unit, f.owner, "Bia", &email, f.now)
                    .await;
            let other = Uuid::new_v4();
            f.run(&format!(
                "INSERT INTO applications
                 SELECT (jsonb_populate_record(a, jsonb_build_object('id', '{other}',
                     'candidate_id', '{}', 'created_at', a.created_at + interval '{} second'))).*
                 FROM applications a WHERE a.id = '{}'",
                candidate.as_uuid(),
                index + 1,
                f.application
            ))
            .await;
            let grant_of = append_consent(
                &f.pool,
                f.org,
                f.unit,
                candidate,
                Purpose::AiScoring,
                ConsentAction::Granted,
                1,
                None,
                f.now,
            )
            .await
            .id
            .as_uuid();
            assert_ne!(grant_of, grant);
            let first = std::mem::replace(&mut f.candidate, candidate);
            let document = f.document(other, None).await;
            f.parse(document, grant_of, &skills).await;
            f.candidate = first;
            f.jobs.evaluate(f.input(other)).await.expect("the job");
            applications.push(other);
        }
        applications.try_into().unwrap()
    }

    #[tokio::test]
    async fn pages_follow_the_score_then_age_and_a_preview_stores_nothing() {
        let mut f = fixture().await;
        let [first, strong, last] = three(&mut f).await;
        let order = async |query| -> (Vec<Uuid>, Option<RankCursor>) {
            let ranked = page(&f, query).await.unwrap();
            let ids = ranked.items.iter().map(|row| row.application).collect();
            (ids, ranked.next_cursor)
        };
        assert_eq!(order(FIRST).await.0, [strong, first, last]);
        let (one, cursor) = order(RankingQuery { limit: 2, ..FIRST }).await;
        assert_eq!(one, [strong, first]);
        let rest = RankingQuery {
            limit: 2,
            cursor,
            ..FIRST
        };
        assert_eq!(order(rest).await, (vec![last], None));

        let preview = |overall_skill, recent_skill, seniority| RankingQuery {
            weights: Some(MatchWeights {
                overall_skill,
                recent_skill,
                seniority,
            }),
            ..FIRST
        };
        let stored: String = f
            .sql("SELECT string_agg(e::text, ',' ORDER BY id) FROM application_fit_evaluations e")
            .await;
        assert_eq!(order(preview(100, 0, 0)).await.0, [strong, first, last]);
        for refused in [preview(50, 49, 0), preview(0, 0, 100)] {
            assert!(page(&f, refused).await.is_err());
        }
        let after: String = f
            .sql("SELECT string_agg(e::text, ',' ORDER BY id) FROM application_fit_evaluations e")
            .await;
        assert_eq!(stored, after);

        // A row none of the previewed weights is used by is listed apart, not divided by zero.
        f.run(&format!(
            "UPDATE jobs SET match_settings = jsonb_set(match_settings, '{{seniority_level}}',
                 '\"mid\"') WHERE id = '{}'",
            f.job
        ))
        .await;
        let ranked = page(&f, preview(0, 0, 100)).await.unwrap();
        assert!(ranked.items.is_empty());
        let reasons: Vec<_> = ranked.not_scored.iter().map(|row| row.reason).collect();
        assert_eq!(reasons, [UnscoredReason::NoActiveComponent; 3]);
    }

    /// Another candidate's application to the job, `seconds` after the first one.
    async fn applicant(f: &Fixture, seconds: usize, stage: Uuid) -> (CandidateId, Uuid) {
        let email = format!("w{seconds}@acme.test");
        let candidate =
            testing::insert_candidate(&f.pool, f.org, f.unit, f.owner, "Bia", &email, f.now).await;
        let application = Uuid::new_v4();
        f.run(&format!(
            "INSERT INTO applications
             SELECT (jsonb_populate_record(a, jsonb_build_object('id', '{application}',
                 'candidate_id', '{}', 'current_stage_id', '{stage}',
                 'created_at', a.created_at + interval '{seconds} second'))).*
             FROM applications a WHERE a.id = '{}'",
            candidate.as_uuid(),
            f.application
        ))
        .await;
        (candidate, application)
    }

    /// Every page of both lists, followed by its cursor.
    async fn walk(f: &Fixture, stage: Option<Uuid>) -> (Vec<Uuid>, Vec<Uuid>, u64) {
        let (mut items, mut not_scored) = (Vec::new(), Vec::new());
        let mut query = RankingQuery { stage, ..FIRST };
        let pending = loop {
            let ranked = page(f, query).await.unwrap();
            items.extend(ranked.items.iter().map(|row| row.application));
            query.cursor = ranked.next_cursor;
            if query.cursor.is_none() {
                break ranked.pending_count;
            }
        };
        query = RankingQuery { stage, ..FIRST };
        loop {
            let ranked = page(f, query).await.unwrap();
            not_scored.extend(ranked.not_scored.iter().map(|row| row.application));
            query.not_scored_cursor = ranked.not_scored_next_cursor;
            if query.not_scored_cursor.is_none() {
                break;
            }
        }
        (items, not_scored, pending)
    }

    #[tokio::test]
    async fn both_lists_are_walked_whole_and_a_stage_narrows_them() {
        let mut f = fixture().await;
        f.ready(&["Rust"]).await;
        f.evaluate().await;
        let applied: Uuid = f
            .sql(&format!(
                "SELECT current_stage_id FROM applications WHERE id = '{}'",
                f.application
            ))
            .await;
        let interview: Uuid = f
            .sql(&format!(
                "SELECT id FROM pipeline_stages WHERE job_id = '{}' AND default_key = 'interview'",
                f.job
            ))
            .await;
        let stage_of = |n: usize| {
            if n.is_multiple_of(4) {
                interview
            } else {
                applied
            }
        };
        let first = f.candidate;
        let mut scored = vec![(f.application, applied)];
        let mut unscored = Vec::new();
        let mut waiting = Vec::new();
        // 180 are scored and then 60 of the best withdraw, so a page reads past rows of the index
        // that are not current. With 60 that never granted, 120 are not scored.
        let mut withdrawn = Vec::new();
        for n in 1..=179 {
            let (candidate, application) = applicant(&f, n, stage_of(n)).await;
            f.candidate = candidate;
            let grant = f.grant(ConsentAction::Granted).await;
            let document = f.document(application, None).await;
            f.parse(document, grant, &["Rust"]).await;
            f.jobs
                .evaluate(f.input(application))
                .await
                .expect("the job");
            if n <= 60 {
                withdrawn.push(candidate);
                unscored.push((application, stage_of(n)));
            } else {
                scored.push((application, stage_of(n)));
            }
        }
        for n in 180..240 {
            unscored.push((applicant(&f, n, stage_of(n)).await.1, stage_of(n)));
        }
        for candidate in withdrawn {
            f.candidate = candidate;
            f.grant(ConsentAction::Withdrawn).await;
        }
        for n in 240..243 {
            let (candidate, application) = applicant(&f, n, stage_of(n)).await;
            f.candidate = candidate;
            f.grant(ConsentAction::Granted).await;
            f.document(application, None).await;
            waiting.push(stage_of(n));
        }
        f.candidate = first;

        for stage in [None, Some(interview)] {
            let within = |rows: &[(Uuid, Uuid)]| -> Vec<Uuid> {
                rows.iter()
                    .filter(|row| stage.is_none_or(|stage| row.1 == stage))
                    .map(|row| row.0)
                    .collect()
            };
            let (items, mut not_scored, pending) = walk(&f, stage).await;
            // All tie on the score, so age decides.
            assert_eq!(items, within(&scored));
            let mut expected = within(&unscored);
            expected.sort_unstable();
            not_scored.sort_unstable();
            assert_eq!(not_scored, expected);
            let waits = waiting
                .iter()
                .filter(|of| stage.is_none_or(|stage| **of == stage))
                .count();
            assert_eq!(pending, waits as u64);
        }
        assert_eq!((scored.len(), unscored.len()), (120, 120));
    }
}

/// Holds the gate of `job` as a writer does, under the key ADR 0005 §1 defines.
fn writer_at_the_gate(job: Uuid) -> String {
    format!(
        "SELECT pg_advisory_xact_lock(('x' || encode(substr(sha256(
             convert_to('veytor.job-gate.v1', 'UTF8') || '\\x00'::bytea
                 || uuid_send('{job}'::uuid)), 1, 8), 'hex'))::bit(64)::bigint)"
    )
}

#[tokio::test]
async fn a_commit_that_times_out_at_the_job_gate_retries_and_sends_nothing_again() {
    let mut f = fixture().await;
    f.jobs.lock_timeout = Duration::from_millis(500);
    f.ready(&["Rust"]).await;
    let gate = writer_at_the_gate(f.job);

    f.against_a_lock(&gate, async {}, None, f.evaluate()).await;

    assert_eq!(f.skill_requests(), 1);
    assert_eq!(f.scores().await, 1);
    assert_eq!(f.outcomes().await, (1, 0, 0));
}
