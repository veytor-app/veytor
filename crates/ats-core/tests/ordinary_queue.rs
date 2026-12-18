//! The ordinary queue contract shared by producers and workers.

use std::time::Duration;

use ats_core::queue::StageEntryPolicy;
use proptest::prelude::*;

#[test]
fn stage_entry_has_six_task_attempts_with_exponential_retry() {
    let policy = StageEntryPolicy::new(Duration::from_secs(30), Duration::from_secs(2)).unwrap();
    assert_eq!(policy.max_attempts(), 6);
    assert_eq!(policy.execution_budget(), Duration::from_secs(7660));
    assert_eq!(policy.retry_delay(1), Duration::from_secs(30));
    assert_eq!(policy.retry_delay(2), Duration::from_secs(60));
    assert_eq!(policy.retry_delay(5), Duration::from_secs(480));
    assert_eq!(policy.retry_delay(6), Duration::from_secs(900));
    assert_eq!(policy.retry_delay(u32::MAX), Duration::from_secs(900));
}

#[test]
fn invalid_send_deadlines_are_refused() {
    assert!(StageEntryPolicy::new(Duration::ZERO, Duration::from_secs(2)).is_err());
    assert!(StageEntryPolicy::new(Duration::MAX, Duration::from_secs(2)).is_err());
}

proptest! {
    #[test]
    fn stage_entry_budget_covers_one_hundred_serial_recipients(deadline_seconds in 1_u64..3600, lock_seconds in 1_u64..30) {
        let deadline = Duration::from_secs(deadline_seconds);
        let lock = Duration::from_secs(lock_seconds);
        let policy = StageEntryPolicy::new(deadline, lock).unwrap();
        // Include claim margin, guarded database work, and transition setup.
        prop_assert!(policy.execution_budget() >= 100 * (deadline + Duration::from_secs(30) + 8 * lock) + Duration::from_secs(60));
    }
}

#[tokio::test]
async fn legacy_recovery_distinguishes_live_reclaimable_and_exhausted_tasks() {
    use ats_core::{
        db,
        queue::{LegacyStageEntryRecovery, StageEntryInput, StageEntryRecovery},
        testing::TestDatabase,
    };
    use uuid::Uuid;

    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let mut connection = pool.acquire().await.unwrap();
    let input = StageEntryInput {
        organization_id: Uuid::new_v4(),
        transition_id: Uuid::new_v4(),
    };
    let id = Uuid::new_v4();
    let recovery = LegacyStageEntryRecovery;
    sqlx::query("INSERT INTO underway.task_queue(name) VALUES ('pipeline.stage_entry')")
        .execute(&mut *connection)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO underway.task(id, task_queue_name, input, delay, retry_policy)
        VALUES ($1, 'pipeline.stage_entry', jsonb_build_object('job_id',$1::uuid,'step_index',0,
            'step_input',jsonb_build_object('organization_id',$2::uuid,'transition_id',$3::uuid)),
            interval '1 day', ROW(6,30000,900000,2.0)::underway.task_retry_policy)",
    )
    .bind(id)
    .bind(input.organization_id)
    .bind(input.transition_id)
    .execute(&mut *connection)
    .await
    .unwrap();
    assert!(
        !recovery
            .recovery_eligible(&mut connection, &input)
            .await
            .unwrap()
    );
    let other_org = StageEntryInput {
        organization_id: Uuid::new_v4(),
        ..input
    };
    assert!(
        recovery
            .recovery_eligible(&mut connection, &other_org)
            .await
            .unwrap()
    );
    sqlx::query(
        "UPDATE underway.task SET state = 'in_progress', delay = interval '0',
        last_heartbeat_at = clock_timestamp() - interval '1 hour' WHERE id = $1",
    )
    .bind(id)
    .execute(&mut *connection)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO underway.task_attempt(task_queue_name, task_id, attempt_number, state)
        VALUES ('pipeline.stage_entry', $1, 1, 'in_progress')",
    )
    .bind(id)
    .execute(&mut *connection)
    .await
    .unwrap();
    assert!(
        !recovery
            .recovery_eligible(&mut connection, &input)
            .await
            .unwrap()
    );
    sqlx::query("UPDATE underway.task_attempt SET state = 'failed' WHERE task_id = $1")
        .bind(id)
        .execute(&mut *connection)
        .await
        .unwrap();
    sqlx::query("INSERT INTO underway.task_attempt(task_queue_name,task_id,attempt_number,state)
        SELECT 'pipeline.stage_entry',$1,n,CASE WHEN n=6 THEN 'in_progress'::underway.task_state ELSE 'failed'::underway.task_state END
        FROM generate_series(2,6) n")
        .bind(id).execute(&mut *connection).await.unwrap();
    assert!(
        recovery
            .recovery_eligible(&mut connection, &input)
            .await
            .unwrap()
    );
    sqlx::query("UPDATE underway.task SET last_heartbeat_at = clock_timestamp() WHERE id=$1")
        .bind(id)
        .execute(&mut *connection)
        .await
        .unwrap();
    assert!(
        !recovery
            .recovery_eligible(&mut connection, &input)
            .await
            .unwrap()
    );
    sqlx::query("UPDATE underway.task SET last_heartbeat_at = NULL WHERE id=$1")
        .bind(id)
        .execute(&mut *connection)
        .await
        .unwrap();
    assert!(
        recovery
            .recovery_eligible(&mut connection, &input)
            .await
            .unwrap()
    );
}

mod lifecycle {
    use std::time::Duration;

    use ats_core::queue::{DeterministicQueue, OrdinaryQueue, QueueHandler, RunOutcome, run_one};
    use serde_json::{Value, json};

    struct Fixed(Result<bool, ()>);
    impl QueueHandler for Fixed {
        fn handle<'a>(
            &'a self,
            _: &'a Value,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<bool, ()>> + Send + 'a>>
        {
            Box::pin(async move { self.0 })
        }
    }

    struct Hangs;
    impl QueueHandler for Hangs {
        fn handle<'a>(
            &'a self,
            _: &'a Value,
        ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<bool, ()>> + Send + 'a>>
        {
            Box::pin(std::future::pending())
        }
    }

    fn queue() -> DeterministicQueue {
        DeterministicQueue::new(Duration::from_millis(50), Duration::from_secs(60))
    }

    #[tokio::test]
    async fn outcomes_map_to_complete_fail_and_defer() {
        let q = queue();
        assert_eq!(
            run_one(&q, OrdinaryQueue::Noop, &Fixed(Ok(true)))
                .await
                .unwrap(),
            RunOutcome::Idle
        );
        let done = q.enqueue(json!({}));
        assert_eq!(
            run_one(&q, OrdinaryQueue::Noop, &Fixed(Ok(true)))
                .await
                .unwrap(),
            RunOutcome::Completed
        );
        assert_eq!(q.completed(), vec![done]);
        let failed = q.enqueue(json!({}));
        assert_eq!(
            run_one(&q, OrdinaryQueue::Noop, &Fixed(Err(())))
                .await
                .unwrap(),
            RunOutcome::Failed
        );
        assert_eq!(q.failed(), vec![failed]);
        q.enqueue(json!({}));
        assert_eq!(
            run_one(&q, OrdinaryQueue::Noop, &Fixed(Ok(false)))
                .await
                .unwrap(),
            RunOutcome::Deferred
        );
        assert_eq!(q.pending(), 1);
    }

    #[tokio::test]
    async fn a_handler_over_its_budget_fails_the_attempt() {
        let q = queue();
        let id = q.enqueue(json!({}));
        assert_eq!(
            run_one(&q, OrdinaryQueue::Noop, &Hangs).await.unwrap(),
            RunOutcome::Failed
        );
        assert_eq!(q.failed(), vec![id]);
    }
}
