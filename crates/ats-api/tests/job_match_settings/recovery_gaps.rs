//! A re-score under a key that cannot be used, a recovery pass that stalled, and a pass that runs
//! while re-score children wait (resume matching spec §6.8, job calibration spec §6.7).

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use ats_core::ai::{
    CredentialResolver, EmbeddingSupport, GatewaySettings, InMemoryUsageStore, LlmError,
    LlmGateway, ProviderConfig, StaticCredentialResolver,
};
use ats_core::calibration::recovery::recover;
use ats_core::calibration::rescore::enqueue_fanout;
use ats_core::queue::EvaluateFitInput;
use ats_core::talent::EmbeddingConfiguration;
use ats_core::tenancy::TenantTx;
use ats_core::testing;
use ats_workers::resume_jobs::ResumeQueues;
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use tokio::sync::Notify;
use uuid::Uuid;

use super::{Scored, execute, lost_children, rescore_races, scalar, settings};

/// A stored key that does not decrypt, under the embedding model named here.
pub(super) struct Undecryptable(pub(super) &'static str);

impl CredentialResolver for Undecryptable {
    fn resolve(&self, _: Uuid) -> BoxFuture<'_, Result<Option<ProviderConfig>, LlmError>> {
        Box::pin(async { Err(LlmError::NotConfigured) })
    }

    fn embedding_support<'a>(
        &'a self,
        _: &'a mut TenantTx,
        _: bool,
    ) -> BoxFuture<'a, Result<EmbeddingSupport, LlmError>> {
        Box::pin(async {
            let configuration = EmbeddingConfiguration::of(&rescore_races::provider(self.0))
                .expect("a configuration");
            Ok(EmbeddingSupport::Unusable(configuration))
        })
    }
}

pub(super) fn gateway(f: &Scored, resolver: impl CredentialResolver + 'static) -> LlmGateway {
    LlmGateway::new(
        GatewaySettings::default(),
        Arc::new(resolver),
        Arc::new(InMemoryUsageStore::new()),
        f.app.clock.clone(),
    )
    .with_provider(f.fake.clone())
    .with_authorization_pool(f.app.pool.clone())
}

const CLAIMS: &str = "SELECT count(*) FROM ai_fit_call_claims";
const AT_NEW_SETTINGS: &str = "SELECT count(*) FROM application_fit_evaluations e
    JOIN jobs j ON j.id = e.job_id AND j.match_settings_version = e.settings_version";

/// A saved job under a key that no longer decrypts, with the children of its fan-out.
async fn saved_with_an_unusable_key(model: &'static str) -> (Scored, Vec<EvaluateFitInput>) {
    let mut f = Scored::new().await;
    f.call(
        "PUT",
        "match-settings",
        Some(settings(50, 50, 0, Value::Null)),
    )
    .await;
    f.jobs.gateway = gateway(&f, Undecryptable(model));
    enqueue_fanout(&f.jobs, f.rescores().await[0])
        .await
        .expect("the fan-out");
    let children = f.queue.take_rescored_applications();
    assert_eq!(children.len(), 2);
    assert!(children.iter().all(|child| child.in_bulk));
    (f, children)
}

async fn run(f: &Scored, children: &[EvaluateFitInput]) {
    for &child in children {
        f.jobs.rescore(child).await.expect("the re-score");
    }
}

#[tokio::test]
async fn an_unusable_key_still_scores_again_from_the_stored_vectors() {
    let (f, children) = saved_with_an_unusable_key("fake-embed").await;
    let requests = f.fake.embed_requests().len();
    let claims = f.number(CLAIMS).await;

    run(&f, &children).await;

    assert_eq!(f.number(AT_NEW_SETTINGS).await, 2);
    assert_eq!(f.fake.embed_requests().len(), requests);
    assert_eq!(f.number(CLAIMS).await, claims);
    assert!(f.queue.take_evaluations().is_empty());
}

#[tokio::test]
async fn an_unusable_key_leaves_an_application_that_lacks_a_vector_as_it_is() {
    for table in ["candidate_skill_embeddings", "job_criterion_embeddings"] {
        let (f, children) = saved_with_an_unusable_key("fake-embed").await;
        execute(&f.app.pool, &format!("DELETE FROM {table}")).await;
        let stored = testing::snapshot(&f.app.pool, "application_fit_evaluations").await;

        run(&f, &children).await;

        assert_eq!(
            testing::snapshot(&f.app.pool, "application_fit_evaluations").await,
            stored,
            "{table}"
        );
        assert!(f.queue.take_evaluations().is_empty(), "{table}");
    }
}

#[tokio::test]
async fn an_unusable_key_of_another_configuration_scores_nothing_again() {
    let (f, children) = saved_with_an_unusable_key("another-embed").await;

    run(&f, &children).await;

    assert_eq!(f.number(AT_NEW_SETTINGS).await, 0);
    assert!(f.queue.take_evaluations().is_empty());
}

#[tokio::test]
async fn an_unusable_key_makes_a_full_evaluation_end_without_a_call_or_a_claim() {
    let (f, children) = saved_with_an_unusable_key("fake-embed").await;
    execute(&f.app.pool, "DELETE FROM candidate_skill_embeddings").await;
    let requests = f.fake.embed_requests().len();
    let claims = f.number(CLAIMS).await;

    for child in children {
        f.jobs.evaluate(child).await.expect("the job");
    }

    assert_eq!(f.number(AT_NEW_SETTINGS).await, 0);
    assert_eq!(f.fake.embed_requests().len(), requests);
    assert_eq!(f.number(CLAIMS).await, claims);
}

/// Stored vectors of two dimensions cannot make one score. With no key to embed them again,
/// deleting them would leave nothing to score from.
#[tokio::test]
async fn an_unusable_key_keeps_vectors_of_two_dimensions() {
    let (f, children) = saved_with_an_unusable_key("fake-embed").await;
    let other = EmbeddingConfiguration::of(&rescore_races::provider("fake-embed"))
        .expect("a configuration")
        .digest(8);
    execute(
        &f.app.pool,
        &format!(
            "UPDATE candidate_skill_embeddings SET dimensions = 8, config_digest = '{other}',
                 embedding = array_fill(0.5, ARRAY[8])::vector"
        ),
    )
    .await;
    let skills = testing::snapshot(&f.app.pool, "candidate_skill_embeddings").await;
    let criteria = testing::snapshot(&f.app.pool, "job_criterion_embeddings").await;
    let requests = f.fake.embed_requests().len();
    let claims = f.number(CLAIMS).await;

    run(&f, &children).await;

    assert_eq!(f.number(AT_NEW_SETTINGS).await, 0);
    assert_eq!(
        testing::snapshot(&f.app.pool, "candidate_skill_embeddings").await,
        skills
    );
    assert_eq!(
        testing::snapshot(&f.app.pool, "job_criterion_embeddings").await,
        criteria
    );
    assert!(f.queue.take_evaluations().is_empty());
    assert_eq!(f.fake.embed_requests().len(), requests);
    assert_eq!(f.number(CLAIMS).await, claims);
}

/// Holds one read of the embedding configuration until it is released, and may fail it then.
#[derive(Clone)]
struct Stall {
    reads: Arc<AtomicUsize>,
    at: usize,
    fails: bool,
    reached: Arc<Notify>,
    release: Arc<Notify>,
}

impl Stall {
    fn new(at: usize, fails: bool) -> Self {
        Self {
            reads: Arc::default(),
            at,
            fails,
            reached: Arc::default(),
            release: Arc::default(),
        }
    }
}

impl CredentialResolver for Stall {
    fn resolve(&self, _: Uuid) -> BoxFuture<'_, Result<Option<ProviderConfig>, LlmError>> {
        Box::pin(async { Ok(Some(rescore_races::provider("fake-embed"))) })
    }

    fn embedding_support<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        lock: bool,
    ) -> BoxFuture<'a, Result<EmbeddingSupport, LlmError>> {
        Box::pin(async move {
            if self.reads.fetch_add(1, Ordering::SeqCst) + 1 == self.at {
                self.reached.notify_one();
                self.release.notified().await;
                if self.fails {
                    return Err(LlmError::NotConfigured);
                }
            }
            StaticCredentialResolver::new(rescore_races::provider("fake-embed"))
                .embedding_support(tx, lock)
                .await
        })
    }
}

/// Runs a pass up to its `at`th read of the configuration, then a second pass of the same
/// evidence up to its first one, and then the first pass to its end. Returns the evaluations the
/// first pass asked for, and the run row before and after it.
async fn overtaken(at: usize, fails: bool) -> (usize, Value, Value) {
    let f = lost_children().await;
    if at > 1 {
        // Nothing left to charge: the first pass goes on to its snapshot.
        execute(&f.app.pool, "DELETE FROM application_fit_evaluations").await;
    }
    let due = f.due().await[0];
    let (older, newer) = (Stall::new(at, fails), Stall::new(1, false));
    let [mut first, mut second] = [f.jobs.clone(), f.jobs.clone()];
    first.gateway = gateway(&f, older.clone());
    second.gateway = gateway(&f, newer.clone());

    let first = tokio::spawn(async move { recover(&first, due).await });
    older.reached.notified().await;
    let asked = f.queue.take_evaluations().len();
    assert_eq!(asked, if at > 1 { 2 } else { 0 });
    f.app.clock.advance(Duration::from_secs(15 * 60));
    let second = tokio::spawn(async move { recover(&second, due).await });
    newer.reached.notified().await;
    let before = f.run_row().await;

    older.release.notify_one();
    assert_eq!(first.await.unwrap().is_err(), fails);
    let asked = f.queue.take_evaluations().len();
    let after = f.run_row().await;

    newer.release.notify_one();
    second.await.unwrap().expect("the newer pass");
    (asked, before, after)
}

#[tokio::test]
async fn a_stalled_pass_charges_no_page_once_a_newer_one_started() {
    let (asked, before, after) = overtaken(1, false).await;
    assert_eq!(asked, 0);
    assert_eq!(after, before);
}

#[tokio::test]
async fn a_stalled_pass_publishes_no_snapshot_once_a_newer_one_started() {
    // The third read is the one of the snapshot: after the page, and its charge.
    let (_, before, after) = overtaken(3, false).await;
    assert_eq!(after, before);
}

#[tokio::test]
async fn a_stalled_pass_counts_no_failure_once_a_newer_one_started() {
    let (_, before, after) = overtaken(1, true).await;
    assert_eq!(after, before);
}

const EVALUATIONS: &str = "SELECT count(*) FROM underway.task
    WHERE task_queue_name = 'fit.evaluate_application'";
const SPENT: &str = "SELECT coalesce(sum(attempts), 0)::bigint FROM job_rescore_recovery_attempts";

/// A saved job whose re-score children are on the queue, unrun.
async fn waiting_children() -> Scored {
    let mut f = Scored::new().await;
    f.jobs.queue = Arc::new(
        ResumeQueues::build(f.app.pool.clone())
            .await
            .expect("the queues"),
    );
    save_and_fan_out(&f, 50).await;
    let children = "SELECT count(*) FROM underway.task
        WHERE task_queue_name = 'fit.rescore_application' AND state = 'pending'";
    assert_eq!(f.number(children).await, 2);
    f
}

async fn save_and_fan_out(f: &Scored, overall: u8) {
    let body = settings(overall, 100 - overall, 0, json!(null));
    f.call("PUT", "match-settings", Some(body)).await;
    let task = *f.rescores().await.last().expect("a fan-out");
    enqueue_fanout(&f.jobs, task).await.expect("the fan-out");
}

/// Runs the pass of the latest save and checks that it left the waiting children to their work.
async fn pass_leaves_the_children(f: &Scored) {
    let due = *f.due().await.last().expect("a pass");
    recover(&f.jobs, due).await.expect("the pass");
    assert_eq!(f.number(EVALUATIONS).await, 0);
    assert_eq!(f.number(SPENT).await, 0);
    let row: String = scalar(
        &f.app.pool,
        "SELECT to_jsonb(r)::text FROM job_rescore_runs r
         ORDER BY match_settings_version DESC LIMIT 1",
    )
    .await;
    let row: Value = serde_json::from_str(&row).expect("the run");
    assert_eq!(row["outstanding_count"], 2);
    assert_eq!(row["incomplete_at"], Value::Null);
}

#[tokio::test]
async fn a_recovery_counts_a_waiting_rescore_child_as_live() {
    for state in [
        "state = 'pending'",
        "state = 'in_progress', last_attempt_at = now()",
        // Waits for a retry.
        "state = 'pending', last_attempt_at = now()",
    ] {
        let f = waiting_children().await;
        execute(
            &f.app.pool,
            &format!(
                "UPDATE underway.task SET {state}
                 WHERE task_queue_name = 'fit.rescore_application'"
            ),
        )
        .await;
        pass_leaves_the_children(&f).await;
    }
}

/// A newer save writes no child while an older one never started: that one reads the new
/// settings.
#[tokio::test]
async fn a_recovery_counts_the_unstarted_child_of_an_older_save_as_live() {
    let f = waiting_children().await;
    save_and_fan_out(&f, 70).await;
    pass_leaves_the_children(&f).await;
}

#[tokio::test]
async fn a_run_with_spent_attempts_does_not_give_up_while_a_child_waits() {
    let f = waiting_children().await;
    pass_leaves_the_children(&f).await;
    execute(
        &f.app.pool,
        "UPDATE job_rescore_recovery_attempts SET attempts = 3",
    )
    .await;
    let due = *f.due().await.last().expect("a pass");
    recover(&f.jobs, due).await.expect("the pass");
    assert_eq!(f.run_row().await["incomplete_at"], Value::Null);
}

const INCOMPLETE: &str = "SELECT count(*) FROM job_rescore_runs WHERE incomplete_at IS NOT NULL";

/// Runs the next due pass and returns the re-score children and the evaluations it asked for.
async fn pass(f: &Scored) -> (Vec<EvaluateFitInput>, Vec<EvaluateFitInput>) {
    let due = f.due().await;
    assert_eq!(due.len(), 1, "the run is still due");
    recover(&f.jobs, due[0]).await.expect("the pass");
    (
        f.queue.take_rescored_applications(),
        f.queue.take_evaluations(),
    )
}

#[tokio::test]
async fn a_pass_under_an_unusable_key_charges_only_what_the_stored_vectors_can_score() {
    let mut f = lost_children().await;
    execute(
        &f.app.pool,
        "DELETE FROM candidate_skill_embeddings WHERE candidate_id =
             (SELECT candidate_id FROM candidate_skill_embeddings ORDER BY candidate_id LIMIT 1)",
    )
    .await;
    let readable = f.jobs.gateway.clone();
    f.jobs.gateway = gateway(&f, Undecryptable("fake-embed"));
    let requests = f.fake.embed_requests().len();

    let (children, evaluations) = pass(&f).await;
    assert_eq!((children.len(), evaluations.len()), (1, 0));
    assert!(children[0].in_bulk);
    assert_eq!(f.number(SPENT).await, 1);
    run(&f, &children).await;
    assert_eq!(f.number(AT_NEW_SETTINGS).await, 1);

    // More passes than there are attempts.
    for _ in 0..4 {
        let (children, evaluations) = pass(&f).await;
        assert!(children.is_empty() && evaluations.is_empty());
    }
    assert_eq!(f.number(SPENT).await, 1);
    assert_eq!(f.run_row().await["outstanding_count"], 1);
    assert_eq!(f.number(INCOMPLETE).await, 0);
    assert_eq!(f.fake.embed_requests().len(), requests);

    // The key is repaired.
    f.jobs.gateway = readable;
    let (children, evaluations) = pass(&f).await;
    assert_eq!((children.len(), evaluations.len()), (0, 1));
    f.jobs.evaluate(evaluations[0]).await.expect("the job");
    assert_eq!(f.number(AT_NEW_SETTINGS).await, 2);
}

#[tokio::test]
async fn a_pass_under_an_unusable_key_enqueues_nothing_that_needs_a_call() {
    for (model, table) in [
        ("fake-embed", Some("candidate_skill_embeddings")),
        ("fake-embed", Some("job_criterion_embeddings")),
        ("fake-embed", Some("application_fit_evaluations")),
        ("another-embed", None),
    ] {
        let mut f = lost_children().await;
        if let Some(table) = table {
            execute(&f.app.pool, &format!("DELETE FROM {table}")).await;
        }
        f.jobs.gateway = gateway(&f, Undecryptable(model));

        for _ in 0..4 {
            let (children, evaluations) = pass(&f).await;
            assert!(children.is_empty() && evaluations.is_empty(), "{table:?}");
        }
        assert_eq!(f.number(SPENT).await, 0, "{table:?}");
        assert_eq!(f.number(INCOMPLETE).await, 0, "{table:?}");
    }
}
