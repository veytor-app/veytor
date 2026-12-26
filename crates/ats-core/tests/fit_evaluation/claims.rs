//! The claims on the paid calls of a score or an explanation (resume matching spec §§7.6, 7.7):
//! at most five per application, purpose and input hash, counted before the call, spaced, and
//! given back when nothing was sent. The clock is moved by hand.

use super::*;

use ats_core::ai::{EmbeddingSupport, FakeStep, TokenUsage};
use ats_core::calibration::configuration::rescore_organization;
use ats_core::fit::ExplanationStatus;
use ats_core::fit::job::reset_claims;
use ats_core::queue::RescoreOrganizationInput;
use ats_core::tenancy::TenantTx;

use super::explanation::one_real_quote;

const MINUTE: u64 = 60;

/// Gives the jobs a clock the test moves.
fn clock(f: &mut Fixture) -> Arc<ManualClock> {
    let clock = Arc::new(ManualClock::new(f.now).holding(Duration::from_secs(60)));
    f.jobs.clock = clock.clone();
    clock
}

fn minutes(clock: &ManualClock, count: u64) {
    clock.advance(Duration::from_secs(count * MINUTE));
}

/// The provider fails every attempt of one gateway call.
fn explain_outage(f: &Fixture, error: fn() -> LlmError) {
    for _ in 0..3 {
        f.fake.script(FakeStep::Fail(error()));
    }
}

fn answer(f: &Fixture) {
    f.fake.script(FakeStep::Respond(one_real_quote()));
}

impl Fixture {
    async fn calls(&self, purpose: &str) -> i64 {
        self.sql(&format!(
            "SELECT coalesce(sum(calls), 0)::bigint FROM ai_fit_call_claims
             WHERE purpose = '{purpose}'"
        ))
        .await
    }

    async fn sweep(&self) {
        let input = RescoreOrganizationInput {
            organization_id: self.org.as_uuid(),
            target: None,
        };
        rescore_organization(&self.jobs, input)
            .await
            .expect("the sweep");
    }

    async fn fail_writes_of(&self, table: &str) {
        sqlx::raw_sql(&format!(
            "CREATE FUNCTION refuse_write() RETURNS trigger LANGUAGE plpgsql AS
                 $$ BEGIN RAISE EXCEPTION 'refused'; END $$;
             CREATE TRIGGER refuse_writes BEFORE INSERT ON {table}
                 FOR EACH ROW EXECUTE FUNCTION refuse_write();"
        ))
        .execute(&self.pool)
        .await
        .unwrap();
    }

    async fn failed_inputs(&self) -> i64 {
        self.sql("SELECT cardinality(failed_inputs)::bigint FROM application_ranking_states")
            .await
    }
}

#[tokio::test]
async fn an_explanation_is_asked_for_again_after_an_outage_once_the_wait_is_over() {
    let mut f = fixture().await;
    let clock = clock(&mut f);
    f.scored().await;
    f.queue.take_explanations();
    explain_outage(&f, || LlmError::ProviderUnavailable);
    f.explain().await;
    assert_eq!(f.status().await, Some(ExplanationStatus::Pending));
    // A failed explanation leaves a scored row out of the not scored ones.
    assert_eq!(f.failed_inputs().await, 0);
    let sent = f.explain_requests();

    minutes(&clock, 49);
    f.sweep().await;
    assert!(f.queue.take_explanations().is_empty(), "still waiting");
    f.explain().await;
    assert_eq!(f.explain_requests(), sent);

    minutes(&clock, 1);
    f.sweep().await;
    assert_eq!(f.queue.take_explanations().len(), 1);
    answer(&f);
    f.explain().await;
    assert_eq!(f.status().await, Some(ExplanationStatus::Succeeded));
    assert_eq!(f.count("ai_fit_call_claims").await, 0);
}

#[tokio::test]
async fn a_score_is_asked_for_again_after_an_outage() {
    let mut f = fixture().await;
    let clock = clock(&mut f);
    f.ready(&["Rust"]).await;
    f.fake.script_embed(EmbedStep::Answer);
    for _ in 0..3 {
        f.fake
            .script_embed(EmbedStep::Fail(LlmError::ProviderUnavailable));
    }
    f.evaluate().await;
    assert_eq!(f.standing().await, Standing::Pending(Reason::Stale));
    assert_eq!(f.calls("fit.embed").await, 1);

    f.sweep().await;
    assert!(f.queue.take_evaluations().is_empty(), "still waiting");
    minutes(&clock, 50);
    f.sweep().await;
    assert_eq!(f.queue.take_evaluations().len(), 1);
    // The outage is over.
    f.jobs.gateway = gateway(
        &f.pool,
        Arc::new(FakeProvider::new()),
        clock.clone(),
        StaticCredentialResolver::new(config(Some("fake-embed"))),
    );
    f.evaluate().await;
    scored(f.standing().await);
    assert_eq!(f.count("ai_fit_call_claims").await, 0);
}

#[tokio::test]
async fn a_provider_that_never_recovers_gets_five_calls_with_doubling_waits() {
    let mut f = fixture().await;
    let clock = clock(&mut f);
    f.scored().await;
    f.queue.take_explanations();
    let mut sent = Vec::new();
    for (call, wait) in [50, 100, 200, 400, 800].into_iter().enumerate() {
        explain_outage(&f, || LlmError::Timeout);
        f.explain().await;
        assert_eq!(f.calls("fit.explain").await, call as i64 + 1);
        sent.push(f.explain_requests());
        minutes(&clock, wait - 1);
        f.explain().await;
        assert_eq!(f.explain_requests(), sent[call], "waits {wait} minutes");
        minutes(&clock, 1);
    }
    assert_eq!(f.status().await, Some(ExplanationStatus::Failed));
    f.sweep().await;
    assert!(f.queue.take_explanations().is_empty());
    f.explain().await;
    assert_eq!(f.explain_requests(), sent[4]);

    // Only a request by staff starts again.
    let mut tx = testing::tenant_tx(&f.pool, f.org).await;
    reset_claims(&mut tx, f.application).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(f.status().await, Some(ExplanationStatus::Pending));
    answer(&f);
    f.explain().await;
    assert_eq!(f.status().await, Some(ExplanationStatus::Succeeded));
}

#[tokio::test]
async fn a_final_cause_is_never_asked_for_again() {
    let mut f = fixture().await;
    let clock = clock(&mut f);
    f.scored().await;
    f.queue.take_explanations();
    explain_outage(&f, || LlmError::AuthenticationFailed);
    f.explain().await;
    assert_eq!(f.status().await, Some(ExplanationStatus::Failed));
    minutes(&clock, 1_000);
    f.sweep().await;
    assert!(f.queue.take_explanations().is_empty());
}

#[tokio::test]
async fn an_explanation_that_cannot_be_saved_is_paid_for_five_times_at_most() {
    let mut f = fixture().await;
    let clock = clock(&mut f);
    f.scored().await;
    f.fail_writes_of("fit_explanations").await;
    for _ in 0..8 {
        answer(&f);
        f.explain().await;
        minutes(&clock, 1_000);
    }
    assert_eq!(f.explain_requests(), 5);
    assert_eq!(f.status().await, Some(ExplanationStatus::Failed));
}

#[tokio::test]
async fn a_score_that_cannot_be_saved_is_paid_for_five_times_at_most() {
    let mut f = fixture().await;
    let clock = clock(&mut f);
    f.ready(&["Rust"]).await;
    f.fail_writes_of("application_fit_evaluations").await;
    for _ in 0..8 {
        f.evaluate().await;
        minutes(&clock, 1_000);
    }
    assert_eq!(f.skill_requests(), 5);
    assert_eq!(
        f.standing().await,
        Standing::NotScored(Reason::EvaluationFailed)
    );
    // The spent claim alone puts the row among the not scored.
    assert_eq!(f.failed_inputs().await, 1);
}

#[tokio::test]
async fn a_refusal_before_anything_is_sent_uses_no_claim() {
    let mut f = fixture().await;
    f.scored().await;
    let settings = GatewaySettings {
        rate_per_minute: u32::MAX,
        monthly_token_budget: 0,
        ..GatewaySettings::default()
    };
    f.jobs.gateway = LlmGateway::new(
        settings,
        Arc::new(StaticCredentialResolver::new(config(Some("fake-embed")))),
        Arc::new(InMemoryUsageStore::new()),
        Arc::new(ManualClock::new(f.now)),
    )
    .with_provider(f.fake.clone())
    .with_authorization_pool(f.pool.clone());
    for _ in 0..7 {
        f.explain().await;
    }
    assert_eq!(f.explain_requests(), 0);
    assert_eq!(f.calls("fit.explain").await, 0);
}

#[tokio::test]
async fn a_budget_refusal_after_a_sent_request_is_asked_for_again() {
    let mut f = fixture().await;
    f.scored().await;
    let settings = GatewaySettings {
        rate_per_minute: u32::MAX,
        monthly_token_budget: 100_000,
        ..GatewaySettings::default()
    };
    f.jobs.gateway = LlmGateway::new(
        settings,
        Arc::new(StaticCredentialResolver::new(config(Some("fake-embed")))),
        Arc::new(InMemoryUsageStore::new()),
        Arc::new(ManualClock::new(f.now)),
    )
    .with_provider(f.fake.clone())
    .with_authorization_pool(f.pool.clone());
    // The first answer fails the schema and uses the budget up, so the repair is refused.
    let usage = TokenUsage {
        input: 1_000_000,
        output: 0,
    };
    f.fake
        .script(FakeStep::RespondBilled("{}".to_owned(), usage));
    f.explain().await;
    assert_eq!(f.explain_requests(), 1);
    assert_eq!(
        f.count("audit_logs WHERE details ->> 'failure_code' = 'provider_unavailable'")
            .await,
        1
    );
    assert_eq!(f.status().await, Some(ExplanationStatus::Pending));
}

#[tokio::test]
async fn a_run_that_asks_for_itself_again_does_not_wait() {
    let f = fixture().await;
    f.ready(&["Rust"]).await;
    f.fake.script_embed(EmbedStep::Answer);
    // The criteria answer in one space and the skills in another.
    f.fake.script_embed(EmbedStep::Resized(8));
    f.evaluate().await;
    assert_eq!(f.calls("fit.embed").await, 1);
    f.evaluate().await;
    assert_eq!(f.skill_requests(), 1, "a disagreement is final");

    let f = fixture().await;
    f.ready(&["Rust"]).await;
    let (started, release) = f.hold_skill_request(1);
    tokio::join!(f.evaluate(), async {
        started.notified().await;
        f.criteria(&[("Rust", 50), (CANARY, 50)]).await;
        release.notify_one();
    });
    assert_eq!(f.scores().await, 0);
    let waiting = "ai_fit_call_claims WHERE claimed_at IS NOT NULL";
    assert_eq!(f.count(waiting).await, 0);
    assert_eq!(f.count("ai_fit_call_claims").await, 1);
}

#[tokio::test]
async fn two_runs_at_once_cannot_pass_the_limit() {
    let f = fixture().await;
    f.scored().await;
    explain_outage(&f, || LlmError::Timeout);
    f.explain().await;
    f.run("UPDATE ai_fit_call_claims SET calls = 4, claimed_at = NULL")
        .await;
    let before = f.explain_requests();
    let (started, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    f.fake.script(FakeStep::Gated {
        output: one_real_quote(),
        started: started.clone(),
        release: release.clone(),
    });
    tokio::join!(f.explain(), async {
        started.notified().await;
        f.explain().await;
        release.notify_one();
    });
    assert_eq!(f.explain_requests(), before + 1);
}

/// ADR 0008 §3: a claim is locked before the ranking state, so the run that takes claim 5 and
/// the run that stores a score cannot deadlock.
#[tokio::test]
async fn taking_the_last_claim_and_storing_a_score_do_not_deadlock() {
    let f = fixture().await;
    f.ready(&["Rust"]).await;
    f.fail_writes_of("application_fit_evaluations").await;
    f.evaluate().await;
    f.run("UPDATE ai_fit_call_claims SET calls = 3, claimed_at = NULL")
        .await;
    sqlx::raw_sql("DROP TRIGGER refuse_writes ON application_fit_evaluations")
        .execute(&f.pool)
        .await
        .unwrap();

    // The first run kept the criterion vectors. The candidate request is held: the claim is taken.
    let (started, release) = f.hold_skill_request(0);
    let second_ended = std::sync::atomic::AtomicBool::new(false);
    let second_may_start = Notify::new();
    let waiting = async |count: i64| {
        // Readiness is what the database reports, never a wait for a time.
        while f
            .sql::<i64>(
                "SELECT count(*) FROM pg_stat_activity
                 WHERE datname = current_database() AND wait_event_type = 'Lock'",
            )
            .await
            < count
        {
            assert!(
                !second_ended.load(std::sync::atomic::Ordering::SeqCst),
                "the second run ended without waiting for a lock"
            );
            tokio::task::yield_now().await;
        }
    };
    tokio::join!(
        f.evaluate(),
        async {
            second_may_start.notified().await;
            f.evaluate().await;
            second_ended.store(true, std::sync::atomic::Ordering::SeqCst);
        },
        async {
            started.notified().await;
            f.run("UPDATE ai_fit_call_claims SET claimed_at = NULL")
                .await;
            let mut holder = f.pool.begin().await.unwrap();
            sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
                .execute(&mut *holder)
                .await
                .unwrap();
            sqlx::query("SELECT 1 FROM application_ranking_states FOR UPDATE")
                .execute(&mut *holder)
                .await
                .unwrap();
            release.notify_one();
            waiting(1).await;
            second_may_start.notify_one();
            waiting(2).await;
            holder.rollback().await.unwrap();
        }
    );
    scored(f.standing().await);
    let deadlocks: i64 = f
        .sql("SELECT deadlocks FROM pg_stat_database WHERE datname = current_database()")
        .await;
    assert_eq!(deadlocks, 0);
    assert_eq!(f.skill_requests(), 3, "both runs made their call");
}

/// A stored key that stops decrypting.
#[derive(Clone, Default)]
struct Breakable(Arc<std::sync::atomic::AtomicBool>);

impl CredentialResolver for Breakable {
    fn resolve(
        &self,
        organization_id: Uuid,
    ) -> BoxFuture<'_, Result<Option<ProviderConfig>, LlmError>> {
        Box::pin(async move {
            StaticCredentialResolver::new(config(Some("fake-embed")))
                .resolve(organization_id)
                .await
        })
    }

    fn embedding_support<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        lock: bool,
    ) -> BoxFuture<'a, Result<EmbeddingSupport, LlmError>> {
        Box::pin(async move {
            let support = StaticCredentialResolver::new(config(Some("fake-embed")))
                .embedding_support(tx, lock)
                .await?;
            Ok(match support {
                EmbeddingSupport::Configured(configuration)
                    if self.0.load(std::sync::atomic::Ordering::SeqCst) =>
                {
                    EmbeddingSupport::Unusable(configuration)
                }
                other => other,
            })
        })
    }
}

#[tokio::test]
async fn a_key_that_cannot_be_used_asks_for_nothing_and_keeps_what_is_stored() {
    let mut f = fixture().await;
    let key = Breakable::default();
    f.jobs.gateway = gateway(
        &f.pool,
        f.fake.clone(),
        Arc::new(ManualClock::new(f.now).holding(Duration::from_secs(60))),
        key.clone(),
    );
    f.scored().await;
    f.queue.take_explanations();
    key.0.store(true, std::sync::atomic::Ordering::SeqCst);
    scored(f.standing().await);
    assert_eq!(
        f.status().await,
        None,
        "a missing explanation is not pending"
    );
    f.sweep().await;
    assert!(f.queue.take_explanations().is_empty());

    key.0.store(false, std::sync::atomic::Ordering::SeqCst);
    answer(&f);
    f.explain().await;
    key.0.store(true, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(f.status().await, Some(ExplanationStatus::Succeeded));

    f.criteria(&[("Rust", 50), (CANARY, 50)]).await;
    assert_eq!(
        f.standing().await,
        Standing::NotScored(Reason::AiNotConfigured)
    );
    f.queue.take_evaluations();
    f.sweep().await;
    assert!(f.queue.take_evaluations().is_empty());
}

#[tokio::test]
async fn criterion_vectors_are_paid_for_once_when_the_skill_call_is_refused() {
    let mut f = fixture().await;
    let skills = many_skills();
    f.ready(&skills.iter().map(String::as_str).collect::<Vec<_>>())
        .await;
    // Room for the two criteria, none for the hundred skills.
    let settings = GatewaySettings {
        rate_per_minute: u32::MAX,
        monthly_token_budget: 100,
        ..GatewaySettings::default()
    };
    f.jobs.gateway = LlmGateway::new(
        settings,
        Arc::new(StaticCredentialResolver::new(config(Some("fake-embed")))),
        Arc::new(InMemoryUsageStore::new()),
        Arc::new(ManualClock::new(f.now).holding(Duration::from_secs(60))),
    )
    .with_provider(f.fake.clone())
    .with_authorization_pool(f.pool.clone());
    f.evaluate().await;
    for _ in 0..2 {
        f.sweep().await;
        assert_eq!(f.queue.take_evaluations().len(), 1);
        f.evaluate().await;
    }
    let requests = f.fake.embed_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].purpose, "job.embed");
    assert_eq!(f.calls("fit.embed").await, 0);
}

#[tokio::test]
async fn criteria_edited_during_their_embedding_store_no_vector() {
    let f = fixture().await;
    f.ready(&["Rust"]).await;
    let (started, release) = f.hold_skill_request(0);
    tokio::join!(f.evaluate(), async {
        started.notified().await;
        f.criteria(&[("Go", 60), (CANARY, 40)]).await;
        release.notify_one();
    });
    assert_eq!(f.count("job_criterion_embeddings").await, 0);
    assert_eq!(f.scores().await, 0);
}

#[tokio::test]
async fn an_application_of_an_incomplete_run_is_paid_for_five_times_at_most() {
    let mut f = fixture().await;
    let clock = clock(&mut f);
    f.ready(&["Rust"]).await;
    f.run(
        "INSERT INTO job_rescore_runs (organization_id, business_unit_id, job_id,
             calibration_version, match_settings_version, reason, created_at, incomplete_at,
             incomplete_reason)
         SELECT organization_id, business_unit_id, id, 0, match_settings_version,
             'match_settings', now(), now(), 'attempts_exhausted' FROM jobs",
    )
    .await;
    f.fail_writes_of("application_fit_evaluations").await;
    let mut asked = 0;
    for _ in 0..8 {
        f.sweep().await;
        for input in f.queue.take_evaluations() {
            asked += 1;
            f.jobs.evaluate(input).await.expect("the job");
        }
        minutes(&clock, 1_000);
    }
    assert_eq!(asked, 5);
    assert_eq!(f.skill_requests(), 5);
}

/// Holds the first call for its provider, and then refuses it before anything is sent.
#[derive(Clone, Default)]
struct RefusedLate {
    started: Arc<Notify>,
    release: Arc<Notify>,
}

impl CredentialResolver for RefusedLate {
    fn resolve(&self, _: Uuid) -> BoxFuture<'_, Result<Option<ProviderConfig>, LlmError>> {
        Box::pin(async move {
            self.started.notify_one();
            self.release.notified().await;
            Err(LlmError::NotConfigured)
        })
    }

    fn embedding_support<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        lock: bool,
    ) -> BoxFuture<'a, Result<EmbeddingSupport, LlmError>> {
        Box::pin(async move {
            StaticCredentialResolver::new(config(Some("fake-embed")))
                .embedding_support(tx, lock)
                .await
        })
    }
}

/// ADR 0008 §3: a give-back locks the candidate before the claim, so an erasure, which holds the
/// candidate, cannot deadlock with it.
#[tokio::test]
async fn a_give_back_waits_for_the_candidate_before_it_locks_the_claim() {
    let mut f = fixture().await;
    f.scored().await;
    let resolver = RefusedLate::default();
    f.jobs.gateway = gateway(
        &f.pool,
        f.fake.clone(),
        Arc::new(ManualClock::new(f.now).holding(Duration::from_secs(60))),
        resolver.clone(),
    );
    let ended = std::sync::atomic::AtomicBool::new(false);
    tokio::join!(
        async {
            f.explain().await;
            ended.store(true, std::sync::atomic::Ordering::SeqCst);
        },
        async {
            resolver.started.notified().await;
            f.run("UPDATE ai_fit_call_claims SET calls = 5").await;
            let mut holder = f.pool.begin().await.unwrap();
            sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
                .execute(&mut *holder)
                .await
                .unwrap();
            sqlx::query("SELECT 1 FROM candidates FOR UPDATE")
                .execute(&mut *holder)
                .await
                .unwrap();
            resolver.release.notify_one();
            // Readiness is what the database reports, never a wait for a time.
            while f
                .sql::<i64>(
                    "SELECT count(*) FROM pg_stat_activity
                     WHERE datname = current_database() AND wait_event_type = 'Lock'",
                )
                .await
                == 0
            {
                assert!(
                    !ended.load(std::sync::atomic::Ordering::SeqCst),
                    "the give-back did not wait for the candidate"
                );
                tokio::task::yield_now().await;
            }
            // The claim is still free for the erasure to delete.
            sqlx::query("SELECT 1 FROM ai_fit_call_claims FOR UPDATE NOWAIT")
                .execute(&mut *holder)
                .await
                .expect("the claim is not locked");
            holder.rollback().await.unwrap();
        }
    );
    assert_eq!(f.calls("fit.explain").await, 4);
}
