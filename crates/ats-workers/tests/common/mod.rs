//! Shared by the tests that wait for a job to reach a terminal state.

#![allow(dead_code)] // Each test binary uses its own part.

use std::time::Duration;

use ats_core::queue::{
    EVALUATE_FIT_QUEUE, EXPLAIN_FIT_QUEUE, PARSE_RESUME_QUEUE, PURGE_AI_DERIVED_QUEUE,
    RECOVER_RESCORE_QUEUE, REEVALUATE_FIT_QUEUE, RESCORE_APPLICATION_QUEUE, RESCORE_JOB_QUEUE,
    RESCORE_ORGANIZATION_QUEUE,
};
use ats_workers::Workers;
use sqlx::PgPool;
use sqlx::postgres::PgListener;

pub const DONE_CHANNEL: &str = "talvoro_test_task_done";

/// Test-only trigger: notifies `DONE_CHANNEL` with the final state when a task reaches a terminal
/// state, so the test waits on the queue's own committed state change instead of a timer. A
/// failed or cancelled task also ends the wait, so a broken job fails the test instead of
/// hanging it.
pub const DONE_TRIGGER: &str = r#"
CREATE FUNCTION public.test_task_done() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  PERFORM pg_notify('talvoro_test_task_done', NEW.task_queue_name || ':' || NEW.state::text);
  RETURN NEW;
END $$;
CREATE TRIGGER test_task_done AFTER UPDATE OF state ON underway.task
  FOR EACH ROW WHEN (NEW.state IN ('succeeded', 'failed', 'cancelled'))
  EXECUTE FUNCTION public.test_task_done();
"#;

/// The longest a test waits for its job's completion notification. It is a bound on the wait,
/// not a delay: the notification normally arrives in milliseconds.
const DONE_WAIT: Duration = Duration::from_secs(60);

/// The first `<queue>:<state>` notification of `queue`. The scheduled jobs of the workers finish
/// whenever their minute comes, so the notifications of other queues are passed over.
pub async fn done_of(done: &mut PgListener, queue: &str) -> String {
    let own = format!("{queue}:");
    tokio::time::timeout(DONE_WAIT, async {
        loop {
            let notification = done.recv().await.expect("task completion notification");
            if notification.payload().starts_with(&own) {
                break notification.payload().to_owned();
            }
        }
    })
    .await
    .expect("the job finishes within the wait bound")
}

const DISPATCH_QUEUE: &str = "webhooks.dispatch";

/// Every queue has a supervised worker, and every queue with a schedule a supervised scheduler.
pub async fn assert_every_queue_is_supervised(pool: &PgPool, workers: &Workers) {
    let mut queues: Vec<(String, bool)> = sqlx::query_as(
        "SELECT q.name, s.task_queue_name IS NOT NULL
         FROM underway.task_queue q
         LEFT JOIN underway.task_schedule s ON s.task_queue_name = q.name
         ORDER BY q.name COLLATE \"C\"",
    )
    .fetch_all(pool)
    .await
    .expect("queues");
    let mut jobs: Vec<(String, bool)> = workers
        .jobs()
        .iter()
        .map(|(name, scheduled)| ((*name).to_owned(), *scheduled))
        .collect();
    jobs.sort();
    // Without its settings a producer's queue only takes new work: nothing delivers it. That is
    // the dispatch queue without webhook settings, the invitation and confirmation queues without
    // email, the calendar sync queue without calendar settings, and the resume queues without a
    // gateway.
    for queue in [
        ats_core::assessments::jobs::INVITATION,
        DISPATCH_QUEUE,
        ats_workers::scheduling::INVITATION_JOB,
        ats_core::scheduling::booking::jobs::CALENDAR_SYNC_JOB,
        ats_core::scheduling::booking::jobs::CONFIRMATION_JOB,
        ats_core::scheduling::booking::jobs::REMINDER_JOB,
        ats_core::interviews::synthesis::JOB,
        PARSE_RESUME_QUEUE,
        PURGE_AI_DERIVED_QUEUE,
        EVALUATE_FIT_QUEUE,
        EXPLAIN_FIT_QUEUE,
        REEVALUATE_FIT_QUEUE,
        RESCORE_JOB_QUEUE,
        RESCORE_APPLICATION_QUEUE,
        RECOVER_RESCORE_QUEUE,
        RESCORE_ORGANIZATION_QUEUE,
    ] {
        if !jobs.iter().any(|(name, _)| name == queue) {
            queues.retain(|(name, _)| name != queue);
        }
    }
    assert_eq!(jobs, queues);
}
