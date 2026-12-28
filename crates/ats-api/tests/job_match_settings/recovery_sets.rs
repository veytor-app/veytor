//! A recovery page reads and charges in sets (job calibration spec §6.7): its statements do not
//! grow with its applications, and its rules hold for each of them.

use std::sync::Arc;

use ats_core::calibration::recovery::recover;
use ats_core::calibration::rescore::enqueue_fanout;
use ats_core::country_packs::Purpose;
use ats_core::privacy::consents::ConsentAction;
use ats_core::talent::EmbeddingConfiguration;
use ats_core::testing::ai_feature::append_consent;
use ats_workers::resume_jobs::ResumeQueues;
use serde_json::{Value, json};
use uuid::Uuid;

use super::recovery_gaps::{Undecryptable, gateway};
use super::{Scored, execute, rescore_races, scalar, settings};

thread_local! {
    /// The statements this test's thread has run (a test runs on one thread).
    static STATEMENTS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

struct StatementCounter;

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for StatementCounter {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        if event.metadata().target() == "sqlx::query" {
            STATEMENTS.with(|count| count.set(count.get() + 1));
        }
    }
}

/// Counts every statement sqlx runs, whichever module wrote it.
fn count_statements() {
    use tracing_subscriber::Layer as _;
    use tracing_subscriber::layer::SubscriberExt as _;
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let counter = StatementCounter.with_filter(
            tracing_subscriber::filter::Targets::new()
                .with_target("sqlx::query", tracing::Level::DEBUG),
        );
        tracing::subscriber::set_global_default(tracing_subscriber::registry().with(counter))
            .expect("one global subscriber");
    });
}

const SPENT: &str = "SELECT coalesce(sum(attempts), 0)::bigint FROM job_rescore_recovery_attempts";
const TASKS: &str = "SELECT count(*) FROM underway.task
    WHERE task_queue_name IN ('fit.evaluate_application', 'fit.rescore_application')";
const DROP_TASKS: &str = "DELETE FROM underway.task
    WHERE task_queue_name IN ('fit.evaluate_application', 'fit.rescore_application')";

/// A saved job of `count` applications whose re-score children were all lost, with the real
/// queue behind the recovery.
async fn lost(count: usize) -> Scored {
    let mut f = Scored::with_applicants(count).await;
    let body = settings(50, 50, 0, Value::Null);
    f.call("PUT", "match-settings", Some(body)).await;
    let task = f.rescores().await[0];
    enqueue_fanout(&f.jobs, task).await.expect("the fan-out");
    f.queue.take_rescored_applications();
    f.jobs.queue = Arc::new(
        ResumeQueues::build(f.app.pool.clone())
            .await
            .expect("the queues"),
    );
    f
}

fn unreadable(f: &mut Scored) {
    f.jobs.gateway = gateway(f, Undecryptable("fake-embed"));
}

async fn pass(f: &Scored) {
    let due = *f.due().await.last().expect("a pass");
    recover(&f.jobs, due).await.expect("the pass");
}

/// The statements of one pass over `count` applications, on one connection that an earlier pass
/// warmed up: SQLx looks types up once per connection, and the counter would see that.
async fn statements_of_a_pass(count: usize, readable: bool) -> u64 {
    count_statements();
    let mut f = lost(count).await;
    if !readable {
        unreadable(&mut f);
    }
    let mut one = f.app.test_db.settings();
    one.max_connections = 1;
    f.jobs.pool = ats_core::db::connect(&one).await.expect("connect");
    pass(&f).await;
    execute(&f.app.pool, DROP_TASKS).await;

    let due = *f.due().await.last().expect("a pass");
    let before = STATEMENTS.with(std::cell::Cell::get);
    recover(&f.jobs, due).await.expect("the pass");
    let statements = STATEMENTS.with(std::cell::Cell::get) - before;

    let count = i64::try_from(count).unwrap();
    assert_eq!(f.number(TASKS).await, count);
    assert_eq!(f.number(SPENT).await, 2 * count);
    statements
}

#[tokio::test]
async fn a_recovery_page_runs_as_many_statements_for_100_applications_as_for_2() {
    for readable in [true, false] {
        let two = statements_of_a_pass(2, readable).await;
        let hundred = statements_of_a_pass(100, readable).await;
        println!("statements of a pass, readable {readable}: {two} for 2, {hundred} for 100");
        assert_eq!(two, hundred, "readable {readable}");
    }
}

async fn application_of(f: &Scored, email: &str) -> (Uuid, Uuid) {
    rescore_races::candidate_of(f, email).await
}

#[tokio::test]
async fn one_page_charges_only_what_it_may_enqueue() {
    for readable in [true, false] {
        let mut f = lost(6).await;
        let (_, outstanding) = application_of(&f, "ana@example.com").await;
        let (_, running) = application_of(&f, "bia@example.com").await;
        let (_, used_up) = application_of(&f, "cai2@example.com").await;
        let (erased, _) = application_of(&f, "cai3@example.com").await;
        let (withdrawn, _) = application_of(&f, "cai4@example.com").await;
        let (lacking, needs_call) = application_of(&f, "cai5@example.com").await;

        // Every application has one attempt and no task, then each gets its own condition.
        pass(&f).await;
        execute(
            &f.app.pool,
            &format!(
                "DELETE FROM underway.task
                 WHERE task_queue_name = 'fit.evaluate_application'
                   AND input -> 'step_input' ->> 'application_id' <> '{running}'"
            ),
        )
        .await;
        execute(
            &f.app.pool,
            &format!(
                "UPDATE job_rescore_recovery_attempts SET attempts = 3
                 WHERE application_id = '{used_up}'"
            ),
        )
        .await;
        // No legal hold, and a file key the store mints: the erasure completes at once.
        execute(
            &f.app.pool,
            &format!(
                "UPDATE candidates SET created_at = '2016-01-01', last_activity_at = '2016-01-01'
                 WHERE id = '{erased}'"
            ),
        )
        .await;
        execute(
            &f.app.pool,
            "UPDATE candidate_documents SET object_key =
                 'orgs/' || organization_id || '/resumes/' || id",
        )
        .await;
        rescore_races::erase(&f, erased).await;
        let organization: Uuid = scalar(&f.app.pool, "SELECT organization_id FROM jobs").await;
        append_consent(
            &f.app.pool,
            ats_core::ids::OrganizationId::from_uuid(organization),
            f.unit,
            ats_core::ids::CandidateId::from_uuid(withdrawn),
            Purpose::AiScoring,
            ConsentAction::Withdrawn,
            1,
            None,
            "2026-12-07T09:00:01Z".parse().unwrap(),
        )
        .await;
        execute(
            &f.app.pool,
            &format!("DELETE FROM candidate_skill_embeddings WHERE candidate_id = '{lacking}'"),
        )
        .await;
        if !readable {
            unreadable(&mut f);
        }

        pass(&f).await;

        let attempts: String = scalar(
            &f.app.pool,
            "SELECT jsonb_object_agg(application_id, attempts)::text
             FROM job_rescore_recovery_attempts",
        )
        .await;
        let attempts: Value = serde_json::from_str(&attempts).unwrap();
        let spent = |application: Uuid| attempts[application.to_string()].clone();
        assert_eq!(spent(outstanding), json!(2), "readable {readable}");
        assert_eq!(spent(running), json!(1), "readable {readable}");
        assert_eq!(spent(used_up), json!(3), "readable {readable}");
        let needed = if readable { 2 } else { 1 };
        assert_eq!(spent(needs_call), json!(needed), "readable {readable}");
        // The withdrawn one keeps the attempt it had; the erased one has none left.
        assert_eq!(
            attempts.as_object().unwrap().len(),
            5,
            "readable {readable}"
        );
        assert_eq!(f.number(SPENT).await, 2 + 1 + 3 + i64::from(needed) + 1);
        // The running one's task, and one for each application that was charged.
        let tasks = if readable { 3 } else { 2 };
        assert_eq!(f.number(TASKS).await, tasks, "readable {readable}");
    }
}

#[tokio::test]
async fn an_unusable_key_spends_no_attempt_on_vectors_of_two_configurations() {
    let mut f = lost(2).await;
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
    unreadable(&mut f);

    pass(&f).await;

    assert_eq!(f.number(TASKS).await, 0);
    assert_eq!(f.number(SPENT).await, 0);
}

#[tokio::test]
async fn a_task_that_was_already_there_is_not_charged() {
    let f = lost(2).await;
    let (_, held) = application_of(&f, "ana@example.com").await;
    pass(&f).await;
    assert_eq!(f.number(SPENT).await, 2);
    // Its task stays under its key and names no application of the job, so only the queue sees it.
    execute(
        &f.app.pool,
        &format!(
            "DELETE FROM underway.task
             WHERE task_queue_name = 'fit.evaluate_application'
               AND input -> 'step_input' ->> 'application_id' <> '{held}'"
        ),
    )
    .await;
    execute(
        &f.app.pool,
        "UPDATE underway.task SET input = jsonb_set(input,
             '{step_input,application_id}', to_jsonb(gen_random_uuid()))
         WHERE task_queue_name = 'fit.evaluate_application'",
    )
    .await;

    pass(&f).await;

    assert_eq!(f.number(TASKS).await, 2);
    let own = format!(
        "SELECT attempts::bigint FROM job_rescore_recovery_attempts
         WHERE application_id = '{held}'"
    );
    assert_eq!(f.number(&own).await, 1);
    assert_eq!(f.number(SPENT).await, 3);
}
