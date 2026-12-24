//! Shared by the tests that wait for a job to reach a terminal state.

use std::time::Duration;

use sqlx::postgres::PgListener;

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
