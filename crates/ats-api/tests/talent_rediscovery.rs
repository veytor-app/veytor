//! Automatic talent rediscovery (talent pool search spec §§6.6, 6.7 and 7.7, slice S3; ADR 0012
//! section 6): the run a job's opening records, who it suggests, and what ends it early.

mod common;
#[path = "../../ats-core/tests/talent_world/mod.rs"]
mod talent_world;

use std::sync::Arc;
use std::time::Duration;

use ats_api::app::{AppState, AuthConfig, LayerConfig};
use ats_core::ai::{
    Clock, EmbedStep, EnvCredentialResolver, FakeProvider, GatewaySettings, InMemoryUsageStore,
    LlmGateway, ManualClock,
};
use ats_core::auth::OrgRole;
use ats_core::country_packs::Purpose;
use ats_core::email::RecordingEmailSender;
use ats_core::geo::FixturePostalGeocoder;
use ats_core::ids::{BusinessUnitId, CandidateId, OrganizationId};
use ats_core::llm_credentials::{CredentialsFallback, DbCredentialResolver};
use ats_core::pipeline::automations::{Delivery, STAGE_ENTRY_JOB, run_transition};
use ats_core::privacy::ai_audit;
use ats_core::privacy::consents::ConsentAction;
use ats_core::privacy::registry::{CandidateRef, CurrentKeys, PROVIDERS};
use ats_core::storage::{
    ConfiguredStore, ContentKind, DEFAULT_MAX_OBJECT_BYTES, LocalFsObjectStore, ObjectKey,
    ObjectStore as _,
};
use ats_core::talent::hnsw::IndexPolicy;
use ats_core::talent::jobs::{DEFAULT_LEASE_RENEWAL, DEFAULT_REPAIR_BATCH, TalentAi, TalentJobs};
use ats_core::talent::queue::{
    MaintainInput, PurgeTalentInput, REDISCOVERY_QUEUE, RediscoveryInput,
};
use ats_core::talent::rediscovery::{REDISCOVERY_LIMIT, renew_lease};
use ats_core::talent::settings::DEFAULT_STATEMENT_TIMEOUT;
use ats_core::testing;
use axum::Router;
use serde_json::{Value, json};
use sqlx::Row;
use talent_world::{Profile, World};
use tokio::sync::Notify;
use uuid::Uuid;

use common::{AuthApp, call};

struct Org {
    app: AuthApp,
    id: OrganizationId,
    unit: BusinessUnitId,
    owner: String,
    pool: World,
    fake: Arc<FakeProvider>,
    jobs: TalentJobs,
}

async fn org() -> Org {
    org_with(FakeProvider::new()).await
}

async fn org_with(fake: FakeProvider) -> Org {
    let app = AuthApp::new().await;
    let (id, unit) = testing::create_organization(&app.pool, "acme").await;
    let owner_id =
        testing::insert_user(&app.pool, id, "owner@example.com", OrgRole::Owner, None).await;
    let owner = common::session_for(&app.pool, id, owner_id).await;
    let fake = Arc::new(fake);
    let env = EnvCredentialResolver::from_lookup(|name| match name {
        "LLM_PROVIDER" => Some("fake".to_owned()),
        "LLM_MODEL" => Some("fake-model".to_owned()),
        "LLM_EMBEDDING_MODEL" => Some("fake-embed".to_owned()),
        _ => None,
    })
    .expect("a fake provider");
    let credentials = Arc::new(
        DbCredentialResolver::new(app.pool.clone(), None)
            .with_fallback(CredentialsFallback::Env, env),
    );
    let gateway = LlmGateway::new(
        GatewaySettings::default(),
        credentials.clone(),
        Arc::new(InMemoryUsageStore::default()),
        // Holds the provider's timeout while a test holds the call.
        Arc::new(
            ManualClock::new(common::start_time())
                .holding(GatewaySettings::default().request_timeout),
        ),
    )
    .with_provider(fake.clone())
    .with_authorization_pool(app.pool.clone());
    let jobs = TalentJobs {
        pool: app.pool.clone(),
        keys: testing::digest_keys(),
        ai: Some(TalentAi {
            gateway,
            credentials,
        }),
        geocoder: Arc::new(FixturePostalGeocoder),
        clock: app.clock.clone(),
        lock_timeout: Duration::from_secs(5),
        repair_batch: DEFAULT_REPAIR_BATCH,
        index_policy: IndexPolicy::default(),
        audit_entries_per_minute: 6_000,
        lease_renewal: DEFAULT_LEASE_RENEWAL,
        statement_timeout: DEFAULT_STATEMENT_TIMEOUT,
    };
    let pool = World::attach(app.pool.clone(), id, unit, owner_id, common::start_time());
    Org {
        app,
        id,
        unit,
        owner,
        pool,
        fake,
        jobs,
    }
}

impl Org {
    /// A candidate in the talent pool whom the job of [`Org::job`] matches.
    async fn candidate(&self) -> CandidateId {
        self.pool
            .profile(Profile {
                words: "rust sql platform engineer",
                skill_keys: &["rust"],
                country: Some("US"),
                parsed: r#"{"version":1,"positions":[],
                    "skills":[{"name":"Rust","windows":[{"start":"2022-01"}]}],"languages":[]}"#,
                ..Profile::default()
            })
            .await
    }

    fn jobs_uri(&self) -> String {
        format!("/v1/business-units/{}/jobs", self.unit)
    }

    async fn post(&self, uri: &str, body: Option<Value>, status: u16) -> Value {
        let response = call(&self.app.router, "POST", uri, &self.owner, body).await;
        assert_eq!(response.status, status, "{uri}: {}", response.text);
        response.json()
    }

    /// A draft that can be submitted.
    async fn job(&self) -> Value {
        let body = json!({
            "title": "Platform Engineer",
            "description": "Build and run the services.",
            "contract_type": "full_time",
            "location_subdivision_code": "US-TX",
            "requirements_json": { "criteria": [
                { "name": "Rust", "weight": 60, "must_have": true },
                { "name": "SQL", "weight": 40 },
            ] },
            "openings": [{}],
        });
        self.post(&self.jobs_uri(), Some(body), 201).await
    }

    async fn op(&self, job: &Value, operation: &str, body: Option<Value>) -> Value {
        // Runs are ordered by when they were recorded.
        self.app.clock.advance(Duration::from_secs(1));
        let uri = format!("{}/{}/{operation}", self.jobs_uri(), id_of(job));
        self.post(&uri, body, 200).await
    }

    async fn publish(&self, job: &Value) {
        let submitted = self.op(job, "submit", None).await;
        let approval = submitted["pending_approval"]["id"].clone();
        self.op(job, "approve", Some(json!({ "approval_id": approval })))
            .await;
    }

    async fn open_job(&self) -> Value {
        let job = self.job().await;
        self.publish(&job).await;
        job
    }

    async fn rename(&self, job: &Value, title: &str) {
        self.sql(&format!(
            "UPDATE jobs SET title = '{title}' WHERE id = '{}'",
            id_of(job)
        ))
        .await;
    }

    async fn sql(&self, statement: &str) {
        let mut tx = self.pool.raw().await;
        sqlx::query(statement)
            .execute(&mut *tx)
            .await
            .expect("a statement");
        tx.commit().await.expect("commit");
    }

    async fn scalar<T>(&self, query: &str) -> T
    where
        T: Send + Unpin + sqlx::Type<sqlx::Postgres> + for<'r> sqlx::Decode<'r, sqlx::Postgres>,
    {
        let mut tx = self.pool.raw().await;
        sqlx::query_scalar(query)
            .fetch_one(&mut *tx)
            .await
            .expect("a value")
    }

    async fn count(&self, from: &str) -> i64 {
        self.scalar(&format!("SELECT count(*) FROM {from}")).await
    }

    /// The runs' tasks in the order they were enqueued, each taken once.
    async fn take_tasks(&self) -> Vec<RediscoveryInput> {
        let mut tx = self.pool.raw().await;
        let rows = sqlx::query(
            "WITH taken AS (
                 DELETE FROM underway.task WHERE task_queue_name = $1
                 RETURNING input, created_at
             )
             SELECT input -> 'step_input' AS input FROM taken ORDER BY created_at",
        )
        .bind(REDISCOVERY_QUEUE)
        .fetch_all(&mut *tx)
        .await
        .expect("tasks");
        tx.commit().await.expect("commit");
        rows.iter()
            .map(|row| serde_json::from_value(row.get("input")).expect("an input"))
            .collect()
    }

    async fn run(&self, input: RediscoveryInput) {
        self.jobs.rediscover(input).await.expect("a run");
    }

    async fn run_queued(&self) {
        for input in self.take_tasks().await {
            self.run(input).await;
        }
    }

    /// The candidates of the job's suggestions in `status`.
    async fn suggested(&self, status: &str) -> Vec<CandidateId> {
        let mut tx = self.pool.raw().await;
        let mut ids: Vec<Uuid> = sqlx::query_scalar(
            "SELECT candidate_id FROM rediscovery_suggestions WHERE status = $1",
        )
        .bind(status)
        .fetch_all(&mut *tx)
        .await
        .expect("suggestions");
        ids.sort();
        ids.into_iter().map(CandidateId::from_uuid).collect()
    }

    /// The runs' `status:failure_code`, oldest first.
    async fn outcomes(&self) -> Vec<String> {
        let mut tx = self.pool.raw().await;
        sqlx::query_scalar(
            "SELECT status || coalesce(':' || failure_code, '') FROM talent_rediscovery_runs
             ORDER BY created_at, ctid",
        )
        .fetch_all(&mut *tx)
        .await
        .expect("runs")
    }

    /// Every text sent to be embedded.
    fn sent(&self) -> String {
        let requests = self.fake.embed_requests();
        let inputs: Vec<&str> = requests
            .iter()
            .flat_map(|request| request.inputs.iter().map(String::as_str))
            .collect();
        inputs.join("\n")
    }

    /// Holds the next embedding call until the returned pair is used.
    fn gate(&self) -> (Arc<Notify>, Arc<Notify>) {
        let (started, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        self.fake.script_embed(EmbedStep::Gated {
            started: started.clone(),
            release: release.clone(),
        });
        (started, release)
    }
}

fn id_of(value: &Value) -> &str {
    value["id"].as_str().expect("an ID")
}

fn sorted(mut ids: Vec<CandidateId>) -> Vec<CandidateId> {
    ids.sort_by_key(|id| id.as_uuid());
    ids
}

async fn arrived(started: &Notify) {
    tokio::time::timeout(Duration::from_secs(30), started.notified())
        .await
        .expect("the provider call");
}

const AUDIT: &str = "ai_scoring_audit_logs WHERE feature = 'talent.rediscovery'";

#[tokio::test]
async fn approving_a_job_suggests_the_consenting_candidates_who_did_not_apply() {
    let org = org().await;
    let (first, second) = (org.candidate().await, org.candidate().await);
    let withdrawn = org.candidate().await;
    org.pool
        .consent(withdrawn, Purpose::TalentPool, ConsentAction::Withdrawn)
        .await;

    let applicant = org.candidate().await;
    let job = org.open_job().await;
    let uri = format!("{}/{}/applications", org.jobs_uri(), id_of(&job));
    org.post(
        &uri,
        Some(json!({ "candidate_id": applicant.as_uuid() })),
        201,
    )
    .await;
    let tasks = org.take_tasks().await;
    assert_eq!(tasks.len(), 1);
    org.run(tasks[0]).await;

    assert_eq!(
        org.suggested("suggested").await,
        sorted(vec![first, second])
    );
    assert_eq!(org.outcomes().await, ["succeeded"]);
    let semantic: String = org
        .scalar("SELECT semantic FROM talent_rediscovery_runs")
        .await;
    assert_eq!(semantic, "used");
    assert_eq!(org.count("talent_rediscovery_leases").await, 0);
    assert_eq!(org.count(AUDIT).await, 2);
    // The chained rows share the job's filter and hold no rank.
    let weights: i64 = org
        .scalar(&format!("SELECT count(DISTINCT weights) FROM {AUDIT}"))
        .await;
    assert_eq!(weights, 1);
    let weights: String = org
        .scalar(&format!("SELECT weights FROM {AUDIT} LIMIT 1"))
        .await;
    assert!(weights.contains(r#""kind":"rediscovery""#), "{weights}");
    assert!(weights.contains(r#""country_code":"US""#), "{weights}");
    assert!(!weights.contains("rank"), "{weights}");
    let payload: String = org
        .scalar("SELECT string_agg(outcome::text, ' ') FROM ai_audit_payloads")
        .await;
    assert!(
        payload.contains("rank") && !payload.contains("chip"),
        "{payload}"
    );
    let completed: Value = org
        .scalar("SELECT details FROM audit_logs WHERE action = 'talent_rediscovery.completed'")
        .await;
    assert_eq!(completed["status"], "succeeded");
    assert!(completed.get("count").is_none());

    // A second delivery of the same run does nothing.
    org.run(tasks[0]).await;
    assert_eq!(org.count("rediscovery_suggestions").await, 2);
    assert_eq!(org.count(AUDIT).await, 2);
}

#[tokio::test]
async fn a_run_suggests_at_most_twenty_ranked_from_one() {
    let org = org().await;
    for _ in 0..22 {
        org.candidate().await;
    }

    org.open_job().await;
    org.run_queued().await;

    let ranks: Vec<i32> = org
        .scalar("SELECT array_agg(rank ORDER BY rank) FROM rediscovery_suggestions")
        .await;
    assert_eq!(ranks, (1..=20).collect::<Vec<_>>());
}

#[tokio::test]
async fn two_concurrent_deliveries_of_a_run_commit_once() {
    let org = org().await;
    org.candidate().await;
    org.open_job().await;
    let input = org.take_tasks().await[0];

    tokio::join!(org.run(input), org.run(input));
    org.run_queued().await;

    assert_eq!(org.count("rediscovery_suggestions").await, 1);
    assert_eq!(org.count(AUDIT).await, 1);
    assert_eq!(org.outcomes().await, ["succeeded"]);
}

#[tokio::test]
async fn a_live_claim_defers_the_run_and_an_expired_one_is_taken_over() {
    let org = org().await;
    org.candidate().await;
    org.open_job().await;
    let input = org.take_tasks().await[0];
    org.sql(&format!(
        "INSERT INTO talent_rediscovery_leases VALUES
             ('{}', gen_random_uuid(), gen_random_uuid(), clock_timestamp() + interval '1 hour')",
        org.id.as_uuid()
    ))
    .await;

    org.run(input).await;
    assert_eq!(org.outcomes().await, ["pending"]);
    assert_eq!(org.count("rediscovery_suggestions").await, 0);

    org.sql("UPDATE talent_rediscovery_leases SET expires_at = clock_timestamp() - interval '1 s'")
        .await;
    org.run_queued().await;
    assert_eq!(org.outcomes().await, ["succeeded"]);
    assert_eq!(org.count("talent_rediscovery_leases").await, 0);
}

#[tokio::test]
async fn reopening_a_filled_job_runs_again_and_keeps_the_decisions() {
    let org = org().await;
    let (added, dismissed, kept) = (
        org.candidate().await,
        org.candidate().await,
        org.candidate().await,
    );
    let job = org.open_job().await;
    org.run_queued().await;
    for (candidate, status) in [(added, "added"), (dismissed, "dismissed")] {
        org.sql(&format!(
            "UPDATE rediscovery_suggestions SET status = '{status}' WHERE candidate_id = '{}'",
            candidate.as_uuid()
        ))
        .await;
    }

    let opening = job["openings"][0]["id"].as_str().expect("an opening");
    org.op(&job, &format!("openings/{opening}/fill"), None)
        .await;
    assert!(org.take_tasks().await.is_empty());
    org.op(&job, &format!("openings/{opening}/reopen"), None)
        .await;
    org.run_queued().await;

    assert_eq!(org.outcomes().await, ["succeeded", "succeeded"]);
    let trigger: i64 = org
        .count("talent_rediscovery_runs WHERE trigger = 'job_reopened'")
        .await;
    assert_eq!(trigger, 1);
    assert_eq!(org.suggested("suggested").await, [kept]);
    assert_eq!(org.suggested("superseded").await, [kept]);
    assert_eq!(org.suggested("added").await, [added]);
    assert_eq!(org.suggested("dismissed").await, [dismissed]);
}

#[tokio::test]
async fn a_job_closed_before_the_run_ends_it_with_no_suggestion() {
    let org = org().await;
    org.candidate().await;
    let job = org.open_job().await;
    org.op(&job, "close", None).await;

    org.run_queued().await;

    assert_eq!(org.outcomes().await, ["skipped:job_not_open"]);
    assert_eq!(org.count("rediscovery_suggestions").await, 0);
    assert!(org.fake.embed_requests().is_empty());
}

#[tokio::test]
async fn a_consent_withdrawn_during_the_embedding_drops_that_candidate() {
    let org = org().await;
    let (stays, leaves) = (org.candidate().await, org.candidate().await);
    org.open_job().await;
    let input = org.take_tasks().await[0];
    let (started, release) = org.gate();

    let withdraw = async {
        arrived(&started).await;
        org.pool
            .consent(leaves, Purpose::TalentPool, ConsentAction::Withdrawn)
            .await;
        release.notify_one();
    };
    tokio::join!(org.run(input), withdraw);

    assert_eq!(org.suggested("suggested").await, [stays]);
    assert_eq!(org.count(AUDIT).await, 1);
}

#[tokio::test]
async fn a_job_edited_and_approved_again_during_a_run_ends_that_run() {
    for edit in [
        "requirements_json = jsonb_set(requirements_json, '{criteria,1,name}', '\"Kafka\"')",
        "title = 'Data Engineer'",
        "salary_max_cents = 300",
        "location_postal_code = '99951'",
        // On a job with a postal code, only an on-site or hybrid one searches a radius.
        "workplace_type = 'remote'",
        "match_settings = jsonb_set(match_settings, '{seniority_level}', '\"entry\"')",
    ] {
        let org = org().await;
        org.candidate().await;
        let job = org.job().await;
        org.sql(&format!(
            "UPDATE jobs SET location_postal_code = '99950', salary_min_cents = 100,
                 salary_max_cents = 200, salary_period = 'year' WHERE id = '{}'",
            id_of(&job)
        ))
        .await;
        org.publish(&job).await;
        let input = org.take_tasks().await[0];
        let (started, release) = org.gate();

        let republish = async {
            arrived(&started).await;
            org.op(&job, "unpublish", None).await;
            org.sql(&format!(
                "UPDATE jobs SET {edit} WHERE id = '{}'",
                id_of(&job)
            ))
            .await;
            org.publish(&job).await;
            release.notify_one();
        };
        tokio::join!(org.run(input), republish);

        assert_eq!(
            org.outcomes().await,
            ["skipped:job_changed", "pending"],
            "{edit}"
        );
        assert_eq!(org.count("rediscovery_suggestions").await, 0, "{edit}");
        assert_eq!(org.count(AUDIT).await, 0, "{edit}");
        org.run_queued().await;
        assert_eq!(
            org.outcomes().await,
            ["skipped:job_changed", "succeeded"],
            "{edit}"
        );
        assert_eq!(org.count("rediscovery_suggestions").await, 1, "{edit}");
    }
}

#[tokio::test]
async fn a_job_closed_during_the_embedding_ends_the_run_with_no_suggestion() {
    let org = org().await;
    org.candidate().await;
    let job = org.open_job().await;
    let input = org.take_tasks().await[0];
    let (started, release) = org.gate();

    let close = async {
        arrived(&started).await;
        org.op(&job, "close", None).await;
        release.notify_one();
    };
    tokio::join!(org.run(input), close);

    assert_eq!(org.outcomes().await, ["skipped:job_not_open"]);
    assert_eq!(org.count("rediscovery_suggestions").await, 0);
    assert_eq!(org.count(AUDIT).await, 0);
}

#[tokio::test]
async fn the_text_of_a_draft_never_reaches_the_provider() {
    let org = org().await;
    org.candidate().await;
    let job = org.open_job().await;
    org.op(&job, "unpublish", None).await;
    org.rename(&job, "Secretcanary Engineer").await;
    let stale = org.take_tasks().await[0];

    org.run(stale).await;
    org.rename(&job, "Platform Engineer").await;
    org.publish(&job).await;
    org.run_queued().await;

    let sent = org.sent();
    assert!(!sent.contains("Secretcanary"), "{sent}");
    assert_eq!(org.count("rediscovery_suggestions").await, 1);
}

#[tokio::test]
async fn keys_and_numbers_in_job_text_reach_no_provider() {
    let org = org().await;
    let job = org.job().await;
    org.rename(&job, "Engineer 4821 write jobs@example.test")
        .await;
    org.publish(&job).await;
    org.run_queued().await;

    let sent = org.sent();
    assert!(sent.contains("Engineer"), "{sent}");
    assert!(
        !sent.contains("4821") && !sent.contains("example.test"),
        "{sent}"
    );
}

#[tokio::test]
async fn without_embeddings_a_run_ranks_by_words_and_filters() {
    let org = org_with(FakeProvider::new().without_embeddings()).await;
    let candidate = org.candidate().await;

    org.open_job().await;
    org.run_queued().await;

    assert_eq!(org.suggested("suggested").await, [candidate]);
    let semantic: String = org
        .scalar("SELECT semantic FROM talent_rediscovery_runs")
        .await;
    assert_eq!(semantic, "unavailable");
}

#[tokio::test]
async fn a_dismissal_that_commits_during_the_run_is_honoured() {
    let org = org().await;
    let (dismissed, other) = (org.candidate().await, org.candidate().await);
    let job = org.open_job().await;
    org.run_queued().await;
    let opening = job["openings"][0]["id"].as_str().expect("an opening");
    org.op(&job, &format!("openings/{opening}/fill"), None)
        .await;
    org.op(&job, &format!("openings/{opening}/reopen"), None)
        .await;
    let input = org.take_tasks().await[0];

    // As a dismissal does: the candidate first, then the suggestion.
    let mut dismissal = org.pool.raw().await;
    sqlx::query("SELECT 1 FROM candidates WHERE id = $1 FOR UPDATE")
        .bind(dismissed.as_uuid())
        .execute(&mut *dismissal)
        .await
        .expect("the candidate");
    sqlx::query("UPDATE rediscovery_suggestions SET status = 'dismissed' WHERE candidate_id = $1")
        .bind(dismissed.as_uuid())
        .execute(&mut *dismissal)
        .await
        .expect("the dismissal");
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *dismissal)
        .await
        .expect("a pid");
    let jobs = org.jobs.clone();
    let mut run = tokio::spawn(async move { jobs.rediscover(input).await.expect("a run") });
    testing::until_waiters_on_or_done(&org.app.pool, pid, 1, &mut run).await;
    dismissal.commit().await.expect("commit");
    run.await.expect("the run");

    assert_eq!(org.suggested("suggested").await, [other]);
    assert_eq!(org.suggested("dismissed").await, [dismissed]);
}

#[tokio::test]
async fn a_purge_after_a_new_grant_deletes_what_the_old_one_made() {
    let org = org().await;
    let (suggested, added) = (org.candidate().await, org.candidate().await);
    org.open_job().await;
    org.run_queued().await;
    org.sql(&format!(
        "UPDATE rediscovery_suggestions SET status = 'added' WHERE candidate_id = '{}'",
        added.as_uuid()
    ))
    .await;
    for candidate in [suggested, added] {
        for action in [ConsentAction::Withdrawn, ConsentAction::Granted] {
            org.pool
                .consent(candidate, Purpose::AiScoring, action)
                .await;
        }
        let input = PurgeTalentInput {
            organization_id: org.id.as_uuid(),
            business_unit_id: org.unit.as_uuid(),
            candidate_id: candidate.as_uuid(),
        };
        for _ in 0..2 {
            org.jobs.purge(input).await.expect("a purge");
        }
    }

    assert_eq!(org.count("rediscovery_suggestions").await, 1);
    let justification: Value = org
        .scalar("SELECT justification FROM rediscovery_suggestions")
        .await;
    assert_eq!(justification, json!({}));
}

/// The app over a store that holds the candidate's resume, which an export signs.
async fn router_with_files(org: &Org, directory: &std::path::Path) -> Router {
    let store = Arc::new(LocalFsObjectStore::new(
        directory.to_path_buf(),
        b"0123456789abcdef0123456789abcdef".to_vec().into(),
        DEFAULT_MAX_OBJECT_BYTES,
        org.app.clock.clone(),
    ));
    let documents: Vec<Uuid> = org
        .scalar("SELECT array_agg(id) FROM candidate_documents")
        .await;
    for id in documents {
        let key = ObjectKey::for_organization(org.id.as_uuid(), "resumes", &id.to_string())
            .expect("an object key");
        store
            .put(&key, b"%PDF-1.4\n%%EOF\n", ContentKind::Pdf)
            .await
            .expect("put");
        org.sql(&format!(
            "UPDATE candidate_documents SET object_key = '{}' WHERE id = '{id}'",
            key.as_str()
        ))
        .await;
    }
    let state = AppState::new(org.app.pool.clone(), testing::digest_keys())
        .with_clock(org.app.clock.clone())
        .with_auth(AuthConfig {
            public_origin: Some(common::ORIGIN.to_owned()),
            ..AuthConfig::default()
        })
        .with_storage(ConfiguredStore::Local(store));
    ats_api::app::router(state, LayerConfig::default())
}

#[tokio::test]
async fn a_candidates_export_of_an_unpublished_job_holds_none_of_its_data() {
    let org = org().await;
    let candidate = org
        .pool
        .profile(Profile {
            words: "rust engineer",
            months: 120,
            country: Some("US"),
            ..Profile::default()
        })
        .await;
    let job = org.job().await;
    org.sql(&format!(
        "UPDATE jobs SET location_postal_code = '99950', salary_min_cents = 100,
             salary_max_cents = 19876543, salary_period = 'year',
             match_settings = jsonb_set(match_settings, '{{seniority_level}}', '\"senior\"')
         WHERE id = '{}'",
        id_of(&job)
    ))
    .await;
    org.publish(&job).await;
    org.run_queued().await;
    assert_eq!(org.suggested("suggested").await, [candidate]);
    org.op(&job, "unpublish", None).await;
    org.rename(&job, "Draftcanary Engineer").await;

    let files = tempfile::tempdir().expect("temp dir");
    let router = router_with_files(&org, files.path()).await;
    let staff_uri = format!(
        "/v1/business-units/{}/candidates/{}/export",
        org.unit,
        candidate.as_uuid()
    );
    let staff = call(&router, "POST", &staff_uri, &org.owner, None).await;
    let (_, session) = common::portal::insert_portal_session(
        &org.app.pool,
        org.id,
        org.unit,
        candidate,
        "rediscovery-export@acme.test",
        org.app.clock.now(),
    )
    .await;
    let cookie = session.cookie_value();
    let me = common::portal::portal_call(&router, "GET", "/v1/portal/me", cookie, None).await;
    let mut request = common::portal::unbound_portal_request(
        "GET",
        "/v1/portal/export",
        Some(cookie),
        None,
        common::PEER,
    );
    let reference = me.json()["session_reference"]
        .as_str()
        .expect("a reference")
        .parse()
        .expect("a header");
    request
        .headers_mut()
        .insert("talvoro-portal-session-reference", reference);
    let own = common::send(&router, request).await;

    assert_eq!(own.status, 200, "{}", own.text);
    let body = own.json();
    let suggestion = &body["talent_pool"]["rediscovery_suggestions"][0];
    assert_eq!(suggestion["job_id"], job["id"], "{}", own.text);
    assert_eq!(suggestion["job_title"], Value::Null);
    assert_eq!(suggestion["status"], "suggested");
    assert_eq!(suggestion["justification"]["distance"], Value::Null);
    for secret in [
        "99950",
        "19876543",
        "min_years",
        "Platform Engineer",
        "Draftcanary",
        "chip",
    ] {
        assert!(!own.text.contains(secret), "{secret}: {}", own.text);
    }
    let evaluation = &body["ai_evaluations"][0];
    assert_eq!(evaluation["feature"], "talent.rediscovery");
    assert_eq!(
        evaluation["weights"]["talent_search"],
        json!({ "kind": "rediscovery", "rrf_k": 60 })
    );

    assert_eq!(staff.status, 200, "{}", staff.text);
    let body = staff.json();
    assert_eq!(
        body["talent_pool"]["rediscovery_suggestions"][0]["job_title"],
        "Draftcanary Engineer"
    );
    let filter = &body["ai_evaluations"][0]["weights"]["talent_search"]["filter"];
    assert_eq!(filter["location"]["postal_code"], "99950", "{}", staff.text);
}

#[tokio::test]
async fn erasure_deletes_the_suggestions_and_leaves_the_chain_whole() {
    let org = org().await;
    let candidate = org.candidate().await;
    org.open_job().await;
    org.run_queued().await;

    let mut tx = testing::tenant_tx(&org.app.pool, org.id).await;
    let reference = CandidateRef {
        business_unit_id: org.unit,
        candidate_id: candidate,
        at: org.app.clock.now(),
    };
    for provider in PROVIDERS {
        provider
            .erase(&mut tx, &reference, &CurrentKeys::default())
            .await
            .expect("erase");
    }
    tx.commit().await.expect("commit");

    assert_eq!(org.count("rediscovery_suggestions").await, 0);
    let chained: String = org.scalar(&format!("SELECT weights FROM {AUDIT}")).await;
    assert!(!chained.contains("rank"), "{chained}");
    let mut tx = testing::tenant_tx(&org.app.pool, org.id).await;
    let report = ai_audit::verify(&mut tx).await.expect("verify");
    assert!(report.verified);
    assert_eq!((report.entries, report.erased_entries), (1, 1));
}

#[tokio::test]
async fn a_run_whose_claim_was_taken_during_the_embedding_writes_nothing() {
    let org = org().await;
    org.candidate().await;
    org.open_job().await;
    let input = org.take_tasks().await[0];
    let (started, release) = org.gate();

    let take_over = async {
        arrived(&started).await;
        org.sql(
            "UPDATE talent_rediscovery_leases
             SET owner = '00000000-0000-0000-0000-000000000001',
                 expires_at = clock_timestamp() + interval '1 hour'",
        )
        .await;
        release.notify_one();
    };
    tokio::join!(org.run(input), take_over);

    assert_eq!(org.outcomes().await, ["pending"]);
    assert_eq!(org.count("rediscovery_suggestions").await, 0);
    assert_eq!(org.count(AUDIT).await, 0);
    // The stale worker's release leaves the new owner's claim, and the run waits again.
    assert_eq!(org.count("talent_rediscovery_leases").await, 1);
    assert_eq!(org.take_tasks().await, [input]);
}

#[tokio::test]
async fn runs_of_one_organization_follow_each_other_with_no_wait() {
    let org = org().await;
    org.candidate().await;
    org.open_job().await;
    org.open_job().await;

    org.run_queued().await;

    assert_eq!(org.outcomes().await, ["succeeded", "succeeded"]);
    assert!(org.take_tasks().await.is_empty());
}

#[tokio::test]
async fn a_run_without_audit_budget_waits_and_holds_nothing() {
    let mut org = org().await;
    org.candidate().await;
    org.open_job().await;
    let input = org.take_tasks().await[0];
    org.jobs.audit_entries_per_minute = 1;

    org.run(input).await;

    assert_eq!(org.outcomes().await, ["pending"]);
    assert_eq!(org.count("talent_rediscovery_leases").await, 0);
    assert_eq!(org.count("rediscovery_suggestions").await, 0);
    assert_eq!(org.take_tasks().await, [input]);
}

#[tokio::test]
async fn a_stale_budget_reservation_is_taken_again_before_the_commit() {
    let org = org().await;
    org.candidate().await;
    org.open_job().await;
    let input = org.take_tasks().await[0];
    let (started, release) = org.gate();

    let age = async {
        arrived(&started).await;
        org.sql(
            "UPDATE talent_rediscovery_runs
             SET budget_reserved_at = clock_timestamp() - interval '1 minute'",
        )
        .await;
        release.notify_one();
    };
    tokio::join!(org.run(input), age);

    assert_eq!(org.outcomes().await, ["succeeded"]);
    let fresh: bool = org
        .scalar(
            "SELECT budget_reserved_at > clock_timestamp() - interval '30 seconds'
             FROM talent_rediscovery_runs",
        )
        .await;
    assert!(fresh);
}

#[tokio::test]
async fn a_claim_is_renewed_while_the_provider_has_not_answered() {
    let mut org = org().await;
    org.jobs.lease_renewal = Duration::from_millis(50);
    org.candidate().await;
    org.open_job().await;
    let input = org.take_tasks().await[0];
    let (started, release) = org.gate();

    let watch = async {
        arrived(&started).await;
        let expiry = "SELECT expires_at::text FROM talent_rediscovery_leases";
        let first: String = org.scalar(expiry).await;
        tokio::time::timeout(Duration::from_secs(30), async {
            while org.scalar::<String>(expiry).await == first {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("a renewal during the call");
        release.notify_one();
    };
    tokio::join!(org.run(input), watch);

    assert_eq!(org.outcomes().await, ["succeeded"]);
}

/// A claim of the organization by another attempt, and who it belongs to.
async fn claimed_elsewhere(org: &Org, lasting: &str) -> Uuid {
    let owner = Uuid::new_v4();
    org.sql(&format!(
        "INSERT INTO talent_rediscovery_leases VALUES
             ('{}', gen_random_uuid(), '{owner}', clock_timestamp() + interval '{lasting}')",
        org.id.as_uuid()
    ))
    .await;
    owner
}

/// ADR 0012 section 6: two runs of one organization are never both live.
#[tokio::test]
async fn a_claim_waits_for_an_uncommitted_renewal_and_is_then_refused() {
    let org = org().await;
    org.candidate().await;
    org.open_job().await;
    let input = org.take_tasks().await[0];
    let owner = claimed_elsewhere(&org, "2 seconds").await;
    let old: String = org
        .scalar("SELECT expires_at::text FROM talent_rediscovery_leases")
        .await;

    let mut renewal = org.pool.raw().await;
    let renewed = renew_lease(&mut renewal, org.id, owner)
        .await
        .expect("a renewal");
    assert!(renewed);
    let passed = format!("SELECT clock_timestamp() > '{old}'::timestamptz");
    tokio::time::timeout(Duration::from_secs(30), async {
        while !org.scalar::<bool>(&passed).await {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the old expiry");
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *renewal)
        .await
        .expect("a pid");
    let jobs = org.jobs.clone();
    let mut run = tokio::spawn(async move { jobs.rediscover(input).await.expect("a run") });
    testing::until_waiters_on_or_done(&org.app.pool, pid, 1, &mut run).await;
    renewal.commit().await.expect("commit");
    run.await.expect("the run");

    assert_eq!(org.outcomes().await, ["pending"]);
    assert_eq!(org.count("rediscovery_suggestions").await, 0);
    let holder: Uuid = org
        .scalar("SELECT owner FROM talent_rediscovery_leases")
        .await;
    assert_eq!(holder, owner);
    assert_eq!(org.take_tasks().await, [input]);
}

#[tokio::test]
async fn a_renewal_after_another_run_claimed_touches_no_row() {
    let org = org().await;
    org.candidate().await;
    org.open_job().await;
    let input = org.take_tasks().await[0];
    let owner = claimed_elsewhere(&org, "-1 second").await;
    let (started, release) = org.gate();

    let late = async {
        arrived(&started).await;
        let mut renewal = org.pool.raw().await;
        let renewed = renew_lease(&mut renewal, org.id, owner)
            .await
            .expect("a renewal");
        renewal.commit().await.expect("commit");
        release.notify_one();
        renewed
    };
    let ((), renewed) = tokio::join!(org.run(input), late);

    assert!(!renewed);
    assert_eq!(org.outcomes().await, ["succeeded"]);
}

/// ADR 0012 section 5: the daily repair finds an ended consent without a profile.
#[tokio::test]
async fn the_repair_purges_a_suggestion_whose_candidate_has_no_profile() {
    let org = org().await;
    let (suggested, added) = (org.candidate().await, org.candidate().await);
    org.open_job().await;
    org.run_queued().await;
    org.sql(&format!(
        "UPDATE rediscovery_suggestions SET status = 'added' WHERE candidate_id = '{}'",
        added.as_uuid()
    ))
    .await;
    org.sql("DELETE FROM talent_profiles").await;
    org.sql(
        "INSERT INTO consent_notice_minimums (country_code, purpose, min_version)
         VALUES ('US', 'talent_pool', 99)
         ON CONFLICT (country_code, purpose) DO UPDATE SET min_version = 99",
    )
    .await;
    let maintain = MaintainInput {
        organization_id: org.id.as_uuid(),
    };
    let purges = "underway.task WHERE task_queue_name = 'talent.purge'";

    org.jobs.maintain(maintain).await.expect("a repair");
    assert_eq!(org.count(purges).await, 2);
    for candidate in [suggested, added] {
        let input = PurgeTalentInput {
            organization_id: org.id.as_uuid(),
            business_unit_id: org.unit.as_uuid(),
            candidate_id: candidate.as_uuid(),
        };
        org.jobs.purge(input).await.expect("a purge");
    }

    assert_eq!(org.count("rediscovery_suggestions").await, 1);
    let justification: Value = org
        .scalar("SELECT justification FROM rediscovery_suggestions")
        .await;
    assert_eq!(justification, json!({}));
    // The emptied `added` row is not repaired again.
    org.sql(&format!("DELETE FROM {purges}")).await;
    org.jobs.maintain(maintain).await.expect("a repair");
    assert_eq!(org.count(purges).await, 0);
}

#[tokio::test]
async fn the_audit_log_returns_a_runs_filter() {
    let org = org().await;
    org.candidate().await;
    org.open_job().await;
    org.run_queued().await;

    let response = call(
        &org.app.router,
        "GET",
        "/v1/ai-audit-logs",
        &org.owner,
        None,
    )
    .await;

    assert_eq!(response.status, 200, "{}", response.text);
    let body = response.json();
    let entry = body["items"]
        .as_array()
        .expect("entries")
        .iter()
        .find(|entry| entry["feature"] == "talent.rediscovery")
        .expect("the run's entry");
    let search = &entry["weights"]["talent_search"];
    assert_eq!(search["kind"], "rediscovery", "{search}");
    assert_eq!(
        search["filter"]["location"]["country_code"], "US",
        "{search}"
    );
    assert_eq!(search["filter"]["contract_types"], json!(["full_time"]));
}

// The staff operations (spec §7.5, slice S3 item 3).

impl Org {
    fn suggestion_uri(&self, suggestion: &str, operation: &str) -> String {
        format!(
            "/v1/business-units/{}/rediscovery-suggestions/{suggestion}/{operation}",
            self.unit
        )
    }

    async fn get(&self, uri: &str, status: u16) -> Value {
        let response = call(&self.app.router, "GET", uri, &self.owner, None).await;
        assert_eq!(response.status, status, "{uri}: {}", response.text);
        response.json()
    }

    /// An open job whose run has suggested the unit's pool.
    async fn suggested_job(&self) -> Value {
        let job = self.open_job().await;
        self.run_queued().await;
        job
    }

    async fn rediscovery(&self, job: &Value) -> Value {
        let uri = format!("{}/{}/rediscovery", self.jobs_uri(), id_of(job));
        self.get(&uri, 200).await
    }

    async fn suggestion_of(&self, candidate: CandidateId) -> String {
        let id: Uuid = self
            .scalar(&format!(
                "SELECT id FROM rediscovery_suggestions
                 WHERE candidate_id = '{}' AND status <> 'superseded'",
                candidate.as_uuid()
            ))
            .await;
        id.to_string()
    }

    async fn plan(&self, suggestion: &str) -> Value {
        self.get(&self.suggestion_uri(suggestion, "add-plan"), 200)
            .await
    }

    async fn add(&self, suggestion: &str, plan: &Value, status: u16) -> Value {
        let body = json!({ "plan_token": plan["plan_token"] });
        self.post(&self.suggestion_uri(suggestion, "add"), Some(body), status)
            .await
    }

    async fn dismiss(&self, suggestion: &str, status: u16) -> Value {
        self.post(&self.suggestion_uri(suggestion, "dismiss"), None, status)
            .await
    }

    async fn regrant(&self, candidate: CandidateId, purpose: Purpose) {
        for action in [ConsentAction::Withdrawn, ConsentAction::Granted] {
            self.pool.consent(candidate, purpose, action).await;
        }
    }

    /// Puts the automations on the job's first stage.
    async fn automate(&self, job: &Value, automations: Value) {
        self.automate_stage(job, 0, automations).await;
    }

    async fn automate_stage(&self, job: &Value, index: usize, automations: Value) {
        let stages = format!("{}/{}/stages", self.jobs_uri(), id_of(job));
        let found = self.get(&stages, 200).await;
        let uri = format!("{stages}/{}", id_of(&found["items"][index]));
        let response = call(
            &self.app.router,
            "PATCH",
            &uri,
            &self.owner,
            Some(json!({ "entry_automations": automations, "expected_entry_automations": [] })),
        )
        .await;
        assert_eq!(response.status, 200, "{}", response.text);
    }

    async fn status_of(&self, suggestion: &str) -> String {
        self.scalar(&format!(
            "SELECT status FROM rediscovery_suggestions WHERE id = '{suggestion}'"
        ))
        .await
    }
}

fn email_automation() -> Value {
    json!({ "type": "send_candidate_email", "subject": "Hello", "body": "We have a role." })
}

fn listed(body: &Value) -> Vec<(u64, String)> {
    body["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|item| {
            (
                item["rank"].as_u64().expect("a rank"),
                item["candidate"]["id"].as_str().expect("an ID").to_owned(),
            )
        })
        .collect()
}

/// A problem without what differs between any two requests.
fn problem(mut body: Value) -> Value {
    let members = body.as_object_mut().expect("a problem");
    members.remove("instance");
    members.remove("trace_id");
    body
}

#[tokio::test]
async fn the_list_is_ranked_over_what_it_shows() {
    let org = org().await;
    for _ in 0..3 {
        org.candidate().await;
    }
    let job = org.suggested_job().await;
    let before = org.rediscovery(&job).await;
    let ids: Vec<String> = listed(&before).into_iter().map(|(_, id)| id).collect();
    assert_eq!(
        listed(&before).iter().map(|(r, _)| *r).collect::<Vec<_>>(),
        [1, 2, 3]
    );
    assert_eq!(before["run"]["status"], "succeeded");
    assert!(before["run"].get("suggested_count").is_none());
    assert_eq!(before["items"][0]["source_channel"], "talent_rediscovery");

    let first = CandidateId::from_uuid(ids[0].parse().expect("an ID"));
    org.pool
        .consent(first, Purpose::TalentPool, ConsentAction::Withdrawn)
        .await;
    assert_eq!(
        listed(&org.rediscovery(&job).await),
        [(1, ids[1].clone()), (2, ids[2].clone())]
    );

    org.post(
        &format!("{}/{}/applications", org.jobs_uri(), id_of(&job)),
        Some(json!({ "candidate_id": ids[1] })),
        201,
    )
    .await;
    assert_eq!(listed(&org.rediscovery(&job).await), [(1, ids[2].clone())]);
}

#[tokio::test]
async fn a_suggestion_of_an_old_grant_does_not_exist_before_the_purge() {
    let org = org().await;
    let (with_email, without) = (org.candidate().await, org.candidate().await);
    org.sql(&format!(
        "UPDATE candidates SET email = NULL, linkedin_url = 'https://www.linkedin.com/in/ana'
         WHERE id = '{}'",
        without.as_uuid()
    ))
    .await;
    let job = org.suggested_job().await;
    let unknown = Uuid::new_v4().to_string();
    for (candidate, purpose) in [
        (with_email, Purpose::AiScoring),
        (without, Purpose::TalentPool),
    ] {
        let suggestion = org.suggestion_of(candidate).await;
        let plan = org.plan(&suggestion).await;
        org.regrant(candidate, purpose).await;

        let stale = org
            .get(&org.suggestion_uri(&suggestion, "add-plan"), 404)
            .await;
        let none = org
            .get(&org.suggestion_uri(&unknown, "add-plan"), 404)
            .await;
        assert_eq!(problem(stale), problem(none));
        let stale = org.dismiss(&suggestion, 404).await;
        assert_eq!(problem(stale), problem(org.dismiss(&unknown, 404).await));
        let refused = org.add(&suggestion, &plan, 409).await;
        assert_eq!(refused["type"], "urn:talvoro:problem:consent-required");
        assert_eq!(refused["code"], "ai_scoring");
        assert_eq!(org.status_of(&suggestion).await, "suggested");

        org.pool
            .consent(candidate, Purpose::TalentPool, ConsentAction::Withdrawn)
            .await;
        let refused = org.add(&suggestion, &plan, 409).await;
        assert_eq!(refused["code"], "talent_pool");
    }
    assert!(listed(&org.rediscovery(&job).await).is_empty());
    assert_eq!(org.count("applications").await, 0);
}

#[tokio::test]
async fn an_add_creates_the_application_and_decides_the_suggestion_once() {
    let org = org().await;
    let candidate = org.candidate().await;
    let job = org.suggested_job().await;
    org.automate(&job, json!([email_automation()])).await;
    let suggestion = org.suggestion_of(candidate).await;
    let plan = org.plan(&suggestion).await;
    assert_eq!(plan["automations"][0]["outcome"], "runs");
    assert_eq!(plan["automations"][0]["kind"], "send_candidate_email");

    let added = org.add(&suggestion, &plan, 201).await;

    assert_eq!(added["source"], "talent_rediscovery");
    assert_eq!(added["unconfirmed"], false);
    assert_eq!(added["stage_id"], plan["stage"]["id"]);
    assert_eq!(org.status_of(&suggestion).await, "added");
    assert_eq!(
        org.count("stage_automation_runs WHERE status = 'pending'")
            .await,
        1
    );
    assert_eq!(
        org.count("audit_logs WHERE action = 'rediscovery_suggestion.added'")
            .await,
        1
    );
    let board = org
        .get(&format!("{}/{}/pipeline", org.jobs_uri(), id_of(&job)), 200)
        .await;
    assert_eq!(
        board["stages"][0]["items"][0]["source"],
        "talent_rediscovery"
    );
    assert_eq!(
        org.add(&suggestion, &plan, 409).await["type"],
        "urn:talvoro:problem:conflict"
    );
    org.dismiss(&suggestion, 409).await;
    assert!(listed(&org.rediscovery(&job).await).is_empty());
}

#[tokio::test]
async fn an_add_plan_lists_an_assessment_that_runs_with_and_without_an_email() {
    for email in [true, false] {
        let org = org().await;
        let candidate = org.candidate().await;
        if !email {
            org.sql(&format!(
                "UPDATE candidates SET email = NULL,
                     linkedin_url = 'https://www.linkedin.com/in/ana' WHERE id = '{}'",
                candidate.as_uuid()
            ))
            .await;
        }
        let job = org.suggested_job().await;
        let template = call(
            &org.app.router,
            "POST",
            &org.jobs_uri().replace("/jobs", "/assessment-templates"),
            &org.owner,
            Some(
                json!({ "kind": "disc", "title": "Work style", "language": "en-US",
                "instructions": "Choose the closest answer." }),
            ),
        )
        .await;
        assert_eq!(template.status, 201, "{}", template.text);
        org.automate(
            &job,
            json!([{ "type": "send_assessment", "template_id": template.json()["id"],
                "expires_in_days": 7 }]),
        )
        .await;
        let suggestion = org.suggestion_of(candidate).await;
        let plan = org.plan(&suggestion).await;
        assert_eq!(plan["automations"][0]["kind"], "send_assessment");
        assert_eq!(plan["automations"][0]["outcome"], "runs");

        org.add(&suggestion, &plan, 201).await;

        assert_eq!(
            org.count("stage_automation_runs WHERE status = 'pending'")
                .await,
            1
        );
    }
}

#[tokio::test]
async fn a_candidate_without_an_email_is_added_and_is_sent_nothing() {
    let org = org().await;
    let candidate = org.candidate().await;
    org.sql(&format!(
        "UPDATE candidates SET email = NULL, linkedin_url = 'https://www.linkedin.com/in/ana'
         WHERE id = '{}'",
        candidate.as_uuid()
    ))
    .await;
    let job = org.suggested_job().await;
    let owner: Uuid = org.scalar("SELECT id FROM users").await;
    org.automate(
        &job,
        json!([email_automation(), { "type": "notify_users", "user_ids": [owner] }]),
    )
    .await;
    let list = org.rediscovery(&job).await;
    assert_eq!(list["items"][0]["candidate"]["email"], Value::Null);
    assert_eq!(
        list["items"][0]["candidate"]["linkedin_url"],
        "https://www.linkedin.com/in/ana"
    );
    let suggestion = org.suggestion_of(candidate).await;
    let plan = org.plan(&suggestion).await;
    assert_eq!(plan["automations"][0]["outcome"], "unavailable_no_email");
    assert_eq!(plan["automations"][1]["outcome"], "runs");

    org.add(&suggestion, &plan, 201).await;

    assert_eq!(
        org.count("stage_automation_runs WHERE status = 'skipped' AND outcome_code = 'no_email'")
            .await,
        1
    );
    assert_eq!(
        org.count("stage_automation_runs WHERE status = 'pending'")
            .await,
        1
    );
}

#[tokio::test]
async fn an_add_does_only_what_the_confirmed_plan_of_this_suggestion_and_actor_said() {
    let org = org().await;
    let (first, second) = (org.candidate().await, org.candidate().await);
    org.sql(
        "UPDATE candidates SET email = NULL,
             linkedin_url = 'https://www.linkedin.com/in/' || id::text",
    )
    .await;
    let job = org.suggested_job().await;
    org.automate(&job, json!([email_automation()])).await;
    let suggestion = org.suggestion_of(first).await;
    let other = org.suggestion_of(second).await;
    let stale = org.plan(&suggestion).await;

    // The same plan of another suggestion, and of another actor.
    let admin =
        testing::insert_user(&org.app.pool, org.id, "a@example.com", OrgRole::Admin, None).await;
    let admin = common::session_for(&org.app.pool, org.id, admin).await;
    let theirs = call(
        &org.app.router,
        "GET",
        &org.suggestion_uri(&suggestion, "add-plan"),
        &admin,
        None,
    )
    .await
    .json();
    for foreign in [org.plan(&other).await, theirs] {
        let refused = org.add(&suggestion, &foreign, 409).await;
        assert_eq!(refused["type"], "urn:talvoro:problem:add-plan-changed");
    }

    org.sql(&format!(
        "UPDATE candidates SET email = 'late@acme.test' WHERE id = '{}'",
        first.as_uuid()
    ))
    .await;
    let refused = org.add(&suggestion, &stale, 409).await;
    assert_eq!(refused["type"], "urn:talvoro:problem:add-plan-changed");
    assert_eq!(refused["add_plan"]["automations"][0]["outcome"], "runs");
    assert_eq!(org.count("applications").await, 0);
    assert_eq!(org.count("stage_automation_runs").await, 0);
    assert_eq!(org.status_of(&suggestion).await, "suggested");
    org.post(
        &org.suggestion_uri(&suggestion, "add"),
        Some(json!({})),
        422,
    )
    .await;

    org.add(&suggestion, &refused["add_plan"], 201).await;
    assert_eq!(
        org.count("stage_automation_runs WHERE status = 'pending'")
            .await,
        1
    );
}

#[tokio::test]
async fn a_dismissal_answers_the_listed_place_and_one_decision_wins() {
    let org = org().await;
    for _ in 0..3 {
        org.candidate().await;
    }
    let job = org.suggested_job().await;
    let list = org.rediscovery(&job).await;
    let second = list["items"][1]["id"].as_str().expect("an ID");

    let dismissed = org.dismiss(second, 200).await;

    assert_eq!(dismissed["rank"], 2);
    assert_eq!(dismissed["status"], "dismissed");
    assert_eq!(
        org.count("audit_logs WHERE action = 'rediscovery_suggestion.dismissed'")
            .await,
        1
    );
    org.dismiss(second, 409).await;

    let first = list["items"][0]["id"].as_str().expect("an ID");
    let plan = org.plan(first).await;
    let (add_uri, dismiss_uri) = (
        org.suggestion_uri(first, "add"),
        org.suggestion_uri(first, "dismiss"),
    );
    let (added, dropped) = tokio::join!(
        call(
            &org.app.router,
            "POST",
            &add_uri,
            &org.owner,
            Some(json!({ "plan_token": plan["plan_token"] })),
        ),
        call(&org.app.router, "POST", &dismiss_uri, &org.owner, None),
    );
    let mut statuses = [added.status.as_u16(), dropped.status.as_u16()];
    statuses.sort_unstable();
    assert!(
        statuses == [200, 409] || statuses == [201, 409],
        "{statuses:?}"
    );
}

#[tokio::test]
async fn a_job_that_changed_or_closed_takes_no_decision() {
    let org = org().await;
    let candidate = org.candidate().await;
    let job = org.suggested_job().await;
    let suggestion = org.suggestion_of(candidate).await;
    let plan = org.plan(&suggestion).await;

    org.rename(&job, "Data Engineer").await;
    assert!(listed(&org.rediscovery(&job).await).is_empty());
    org.dismiss(&suggestion, 409).await;
    org.add(&suggestion, &plan, 409).await;
    assert_eq!(org.status_of(&suggestion).await, "suggested");

    org.rename(&job, "Platform Engineer").await;
    org.op(&job, "close", None).await;
    let refused = org.add(&suggestion, &plan, 409).await;
    assert_eq!(refused["type"], "urn:talvoro:problem:job-state-conflict");
    assert_eq!(org.count("applications").await, 0);
}

#[tokio::test]
async fn an_api_key_and_another_organization_reach_nothing() {
    let org = org().await;
    let candidate = org.candidate().await;
    let job = org.suggested_job().await;
    let suggestion = org.suggestion_of(candidate).await;
    let requests = [
        (
            "GET",
            format!("{}/{}/rediscovery", org.jobs_uri(), id_of(&job)),
        ),
        ("GET", org.suggestion_uri(&suggestion, "add-plan")),
        ("POST", org.suggestion_uri(&suggestion, "add")),
        ("POST", org.suggestion_uri(&suggestion, "dismiss")),
    ];

    let key = org
        .post(
            "/v1/api-keys",
            Some(json!({ "name": "CI", "grant": { "role": "admin" } })),
            201,
        )
        .await;
    let key = key["key"].as_str().expect("a key");
    let (other, other_unit) = testing::create_organization(&org.app.pool, "globex").await;
    let owner = testing::insert_user(
        &org.app.pool,
        other,
        "owner@globex.test",
        OrgRole::Owner,
        None,
    )
    .await;
    let outsider = common::session_for(&org.app.pool, other, owner).await;

    for (method, uri) in &requests {
        let body = json!({ "plan_token": "any" }).to_string();
        let request = axum::http::Request::builder()
            .method(*method)
            .uri(uri)
            .header("authorization", format!("Bearer {key}"))
            .header("content-type", "application/json")
            .body(axum::body::Body::from(body.clone()))
            .expect("a request");
        let response = common::send(&org.app.router, request).await;
        assert_eq!(response.status, 403, "{uri}: {}", response.text);
        assert_eq!(
            response.json()["type"],
            "urn:talvoro:problem:forbidden",
            "{uri}"
        );

        let body = uri
            .ends_with("/add")
            .then(|| json!({ "plan_token": "any" }));
        let response = call(&org.app.router, method, uri, &outsider, body).await;
        assert_eq!(response.status, 404, "{uri}: {}", response.text);
        // The same ID under a unit the outsider does hold.
        let own = uri.replace(&org.unit.to_string(), &other_unit.to_string());
        let body = own
            .ends_with("/add")
            .then(|| json!({ "plan_token": "any" }));
        let response = call(&org.app.router, method, &own, &outsider, body).await;
        assert_eq!(response.status, 404, "{own}: {}", response.text);
    }
    assert_eq!(org.status_of(&suggestion).await, "suggested");
}

#[tokio::test]
async fn a_run_recovered_past_a_budget_window_commits_within_what_that_window_admitted() {
    let mut org = org().await;
    org.candidate().await;
    org.candidate().await;
    org.open_job().await;
    let input = org.take_tasks().await[0];
    // A ten-second window holds exactly one run's reservation.
    org.jobs.audit_entries_per_minute = 4 * REDISCOVERY_LIMIT;
    let (started, release) = org.gate();

    // The first worker stops at the provider, the window passes, its claim and its reservation
    // end, and a second delivery takes the run over.
    let recovery = async {
        arrived(&started).await;
        org.app.clock.advance(Duration::from_secs(61));
        org.sql(
            "UPDATE talent_rediscovery_leases
             SET expires_at = clock_timestamp() - interval '1 second'",
        )
        .await;
        org.sql(
            "UPDATE talent_rediscovery_runs
             SET budget_reserved_at = clock_timestamp() - interval '1 minute'",
        )
        .await;
        org.run(input).await;
        release.notify_one();
    };
    tokio::join!(org.run(input), recovery);

    assert_eq!(org.outcomes().await, ["succeeded"]);
    assert_eq!(org.count(AUDIT).await, 2);
    // The window of the commit, the latest one, holds one reservation, which covers the rows.
    let admitted: Vec<i32> = org
        .scalar(
            "SELECT array_agg(count ORDER BY window_start, count) FROM password_reset_windows
             WHERE window_start = (SELECT max(window_start) FROM password_reset_windows)",
        )
        .await;
    let limit = i32::try_from(REDISCOVERY_LIMIT).expect("a small limit");
    assert!(
        admitted.iter().all(|weight| *weight == limit),
        "{admitted:?}"
    );
    assert!(!admitted.is_empty());
}

/// A run whose task used its last retry is queued again by the daily repair.
#[tokio::test]
async fn the_repair_queues_a_stuck_run_again() {
    let org = org().await;
    org.candidate().await;
    org.open_job().await;
    let input = org.take_tasks().await[0];
    let maintain = MaintainInput {
        organization_id: org.id.as_uuid(),
    };

    // A run that is younger than an hour is left alone.
    org.jobs.maintain(maintain).await.expect("a repair");
    assert!(org.take_tasks().await.is_empty());

    org.sql("UPDATE talent_rediscovery_runs SET created_at = created_at - interval '2 hours'")
        .await;
    org.sql("DELETE FROM talent_profiles").await;
    org.jobs.sweep().await.expect("a sweep");
    let repairs = "underway.task WHERE task_queue_name = 'talent.maintain_organization'";
    assert_eq!(org.count(repairs).await, 1);
    let logs = common::CapturedLogs::default();
    let guard = logs.install();
    org.jobs.maintain(maintain).await.expect("a repair");
    drop(guard);

    assert_eq!(org.take_tasks().await, [input]);
    let logs = logs.contents();
    assert!(logs.contains("talent_rediscovery_run_requeued"), "{logs}");
    assert!(logs.contains(&input.run_id.to_string()), "{logs}");
    assert!(logs.contains(&org.id.as_uuid().to_string()), "{logs}");
}

/// The configured search timeout bounds the ranking, and the failed attempt is logged.
#[tokio::test]
async fn a_ranking_past_the_configured_timeout_fails_the_attempt_and_is_logged() {
    let mut org = org().await;
    org.jobs.statement_timeout = Duration::from_millis(100);
    org.jobs.lock_timeout = Duration::from_secs(60);
    org.candidate().await;
    org.open_job().await;
    let input = org.take_tasks().await[0];
    let (started, release) = org.gate();
    let logs = common::CapturedLogs::default();
    let _guard = logs.install();

    let blocked = async {
        arrived(&started).await;
        let mut lock = org.pool.raw().await;
        sqlx::query("LOCK TABLE talent_profiles IN ACCESS EXCLUSIVE MODE")
            .execute(&mut *lock)
            .await
            .expect("a lock");
        release.notify_one();
        lock
    };
    // Under the default of five seconds this bound passes first.
    let run = tokio::time::timeout(Duration::from_secs(4), org.jobs.rediscover(input));
    let (attempt, _lock) = tokio::join!(run, blocked);

    assert!(attempt.expect("the configured timeout").is_err());
    let logs = logs.contents();
    let line = logs
        .lines()
        .find(|line| line.contains("a rediscovery run failed on the database"))
        .expect("a warning");
    assert!(line.contains(&input.run_id.to_string()), "{line}");
    assert!(line.contains("57014"), "{line}");
}

#[tokio::test]
async fn the_repair_queues_no_second_task_for_a_run_with_a_live_one() {
    let org = org().await;
    org.candidate().await;
    org.open_job().await;
    org.sql("UPDATE talent_rediscovery_runs SET created_at = created_at - interval '2 hours'")
        .await;
    let maintain = MaintainInput {
        organization_id: org.id.as_uuid(),
    };
    let tasks = "underway.task WHERE task_queue_name = 'talent.rediscovery'";

    for state in ["pending", "in_progress"] {
        org.sql(&format!(
            "UPDATE underway.task SET state = '{state}'
             WHERE task_queue_name = 'talent.rediscovery'"
        ))
        .await;
        org.jobs.maintain(maintain).await.expect("a repair");
        assert_eq!(org.count(tasks).await, 1, "{state}");
    }

    // A task that used its last retry is not live.
    org.sql(
        "UPDATE underway.task SET state = 'failed'
         WHERE task_queue_name = 'talent.rediscovery'",
    )
    .await;
    org.jobs.maintain(maintain).await.expect("a repair");
    assert_eq!(org.count(tasks).await, 2);
}

#[tokio::test]
async fn an_automation_or_an_email_changed_after_the_plan_refuses_the_add() {
    let org = org().await;
    let candidate = org.candidate().await;
    org.sql(&format!(
        "UPDATE candidates SET linkedin_url = 'https://www.linkedin.com/in/ana' WHERE id = '{}'",
        candidate.as_uuid()
    ))
    .await;
    let job = org.suggested_job().await;
    org.automate(&job, json!([email_automation()])).await;
    let suggestion = org.suggestion_of(candidate).await;
    let plan = org.plan(&suggestion).await;

    // The same automation ID and outcome, with another stored text.
    org.sql(
        "UPDATE pipeline_stages
         SET entry_automations_json = jsonb_set(entry_automations_json, '{0,body}', '\"Changed\"')
         WHERE entry_automations_json <> '[]'::jsonb",
    )
    .await;
    let refused = org.add(&suggestion, &plan, 409).await;
    assert_eq!(refused["type"], "urn:talvoro:problem:add-plan-changed");
    assert_eq!(
        refused["add_plan"]["automations"][0]["id"],
        plan["automations"][0]["id"]
    );
    assert_eq!(refused["add_plan"]["automations"][0]["outcome"], "runs");

    let plan = org.plan(&suggestion).await;
    org.sql(&format!(
        "UPDATE candidates SET email = NULL WHERE id = '{}'",
        candidate.as_uuid()
    ))
    .await;
    let refused = org.add(&suggestion, &plan, 409).await;
    assert_eq!(refused["type"], "urn:talvoro:problem:add-plan-changed");
    assert_eq!(org.count("applications").await, 0);
    assert_eq!(org.count("stage_automation_runs").await, 0);
    assert_eq!(org.status_of(&suggestion).await, "suggested");
}

#[tokio::test]
async fn an_email_written_after_the_add_is_sent_nothing() {
    let org = org().await;
    let candidate = org.candidate().await;
    org.sql(&format!(
        "UPDATE candidates SET email = NULL, linkedin_url = 'https://www.linkedin.com/in/ana'
         WHERE id = '{}'",
        candidate.as_uuid()
    ))
    .await;
    let job = org.suggested_job().await;
    org.automate(&job, json!([email_automation()])).await;
    let suggestion = org.suggestion_of(candidate).await;
    let plan = org.plan(&suggestion).await;
    org.add(&suggestion, &plan, 201).await;
    org.sql(&format!(
        "UPDATE candidates SET email = 'late@acme.test' WHERE id = '{}'",
        candidate.as_uuid()
    ))
    .await;

    let sender = RecordingEmailSender::new();
    let delivery = Delivery {
        assessments: None,
        sender: Some(&sender),
        clock: org.app.clock.as_ref(),
        public_origin: Some("https://ats.example.test"),
        lock_timeout: Duration::from_secs(5),
        send_deadline: Duration::from_secs(30),
        monotonic: &std::time::Instant::now,
    };
    let transitions: Vec<Value> = org
        .scalar(&format!(
            "SELECT array_agg(input -> 'step_input') FROM underway.task
             WHERE task_queue_name = '{STAGE_ENTRY_JOB}'"
        ))
        .await;
    assert_eq!(transitions.len(), 1);
    for input in transitions {
        let input = serde_json::from_value(input).expect("an input");
        run_transition(&org.app.pool, &delivery, input)
            .await
            .expect("a delivery");
    }

    assert!(sender.sent().is_empty());
    assert_eq!(
        org.count("stage_automation_runs WHERE status = 'skipped' AND outcome_code = 'no_email'")
            .await,
        1
    );
}

#[tokio::test]
async fn an_added_application_never_holds_its_automations() {
    let org = org().await;
    let candidate = org.candidate().await;
    let job = org.suggested_job().await;
    org.automate(&job, json!([email_automation()])).await;
    org.automate_stage(&job, 1, json!([email_automation()]))
        .await;
    let suggestion = org.suggestion_of(candidate).await;
    let plan = org.plan(&suggestion).await;
    let added = org.add(&suggestion, &plan, 201).await;

    let written = "stage_automation_runs WHERE status = 'pending'";
    let queued = format!("underway.task WHERE task_queue_name = '{STAGE_ENTRY_JOB}'");
    assert_eq!(org.count(written).await, 1);
    assert_eq!(org.count(&queued).await, 1);

    let stages = format!("{}/{}/stages", org.jobs_uri(), id_of(&job));
    let stages = org.get(&stages, 200).await;
    org.post(
        &format!(
            "/v1/business-units/{}/applications/{}/move-stage",
            org.unit,
            id_of(&added)
        ),
        Some(json!({
            "from_stage_id": added["stage_id"],
            "to_stage_id": stages["items"][1]["id"],
            "expected_revision": 0,
        })),
        200,
    )
    .await;

    assert_eq!(org.count(written).await, 2);
    assert_eq!(org.count(&queued).await, 2);
    assert_eq!(org.count("applications WHERE automations_held").await, 0);
    let board = org
        .get(&format!("{}/{}/pipeline", org.jobs_uri(), id_of(&job)), 200)
        .await;
    assert_eq!(board["stages"][1]["items"][0]["unconfirmed"], false);
}

#[tokio::test]
async fn a_candidate_with_only_a_phone_is_listed_and_added() {
    let org = org().await;
    let candidate = org.candidate().await;
    let uri = format!(
        "/v1/business-units/{}/candidates/{}",
        org.unit,
        candidate.as_uuid()
    );
    let response = call(
        &org.app.router,
        "PATCH",
        &uri,
        &org.owner,
        Some(json!({ "email": null, "phone": "+15125550123" })),
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.text);
    let job = org.suggested_job().await;

    let list = org.rediscovery(&job).await;
    assert_eq!(list["items"][0]["candidate"]["email"], Value::Null);
    assert_eq!(list["items"][0]["candidate"]["phone"], "+15125550123");
    let suggestion = org.suggestion_of(candidate).await;
    let plan = org.plan(&suggestion).await;
    org.add(&suggestion, &plan, 201).await;
    assert_eq!(org.status_of(&suggestion).await, "added");
}

#[tokio::test]
async fn a_withdrawn_suggestion_cannot_be_dismissed() {
    let org = org().await;
    let candidate = org.candidate().await;
    org.suggested_job().await;
    let suggestion = org.suggestion_of(candidate).await;
    org.pool
        .consent(candidate, Purpose::TalentPool, ConsentAction::Withdrawn)
        .await;

    org.dismiss(&suggestion, 404).await;
    assert_eq!(org.status_of(&suggestion).await, "suggested");
}

#[tokio::test]
async fn a_stale_suggestion_answers_without_waiting_for_the_candidates_lock() {
    let org = org().await;
    let candidate = org.candidate().await;
    org.suggested_job().await;
    let suggestion = org.suggestion_of(candidate).await;
    let plan = org.plan(&suggestion).await;
    org.regrant(candidate, Purpose::TalentPool).await;

    let mut holder = org.pool.raw().await;
    sqlx::query("SELECT 1 FROM candidates WHERE id = $1 FOR UPDATE")
        .bind(candidate.as_uuid())
        .execute(&mut *holder)
        .await
        .expect("the candidate");

    let unknown = Uuid::new_v4().to_string();
    let stale = org
        .get(&org.suggestion_uri(&suggestion, "add-plan"), 404)
        .await;
    let none = org
        .get(&org.suggestion_uri(&unknown, "add-plan"), 404)
        .await;
    assert_eq!(problem(stale), problem(none));
    org.dismiss(&suggestion, 404).await;
    let refused = org.add(&suggestion, &plan, 409).await;
    assert_eq!(refused["type"], "urn:talvoro:problem:consent-required");
    holder.rollback().await.expect("rollback");
}
