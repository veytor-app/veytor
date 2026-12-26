//! A settings fan-out writes no child for an application whose child of an older save has not
//! started (ADR 0011 section 5).

use super::*;

const CHILDREN: &str = "SELECT count(*) FROM underway.task
    WHERE task_queue_name = 'fit.rescore_application'";

/// The scored job on the real queue, with no worker.
async fn held_worker() -> Scored {
    let mut f = Scored::new().await;
    f.jobs.queue = Arc::new(
        ats_workers::resume_jobs::ResumeQueues::build(f.app.pool.clone())
            .await
            .expect("the queues"),
    );
    f
}

impl Scored {
    /// A save that changes the weights, and its whole fan-out.
    async fn save_and_fan_out(&self, skills: u8) {
        let body = settings(skills, 100 - skills, 0, Value::Null);
        self.call("PUT", "match-settings", Some(body)).await;
        let task = *self.rescores().await.last().expect("a fan-out");
        enqueue_fanout(&self.jobs, task).await.expect("the fan-out");
    }

    /// Puts every live child in `state`, as a dequeue that stamped its attempt leaves it.
    async fn attempted(&self, state: &str) {
        execute(
            &self.app.pool,
            &format!(
                "UPDATE underway.task SET state = '{state}', last_attempt_at = now()
                 WHERE task_queue_name = 'fit.rescore_application'"
            ),
        )
        .await;
    }
}

#[tokio::test]
async fn saves_leave_one_unstarted_child_for_each_application() {
    let f = held_worker().await;
    for skills in [50, 60, 70] {
        f.save_and_fan_out(skills).await;
    }

    assert_eq!(f.number(CHILDREN).await, 2);
    let settled = "SELECT count(*) FROM job_rescore_runs WHERE completed_at IS NOT NULL";
    assert_eq!(f.number(settled).await, 3);

    let children: String = scalar(
        &f.app.pool,
        "SELECT jsonb_agg(input->'step_input')::text FROM underway.task
         WHERE task_queue_name = 'fit.rescore_application'",
    )
    .await;
    for child in serde_json::from_str::<Vec<EvaluateFitInput>>(&children).expect("the children") {
        f.jobs.rescore(child).await.expect("the re-score");
    }
    assert_eq!(f.counts().await, (2, 0));
}

#[tokio::test]
async fn a_running_child_does_not_absorb_the_child_of_a_newer_save() {
    let f = held_worker().await;
    f.save_and_fan_out(50).await;
    f.attempted("in_progress").await;

    f.save_and_fan_out(60).await;

    assert_eq!(f.number(CHILDREN).await, 4);
}

#[tokio::test]
async fn a_child_that_waits_for_a_retry_does_not_absorb_the_child_of_a_newer_save() {
    let f = held_worker().await;
    f.save_and_fan_out(50).await;
    f.attempted("pending").await;

    f.save_and_fan_out(60).await;

    assert_eq!(f.number(CHILDREN).await, 4);
}
