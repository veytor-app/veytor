//! The resume job producer of tests: it records what a transaction enqueued.

use std::sync::{Arc, LazyLock, Mutex};

use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::candidates::identity::DigestKeys;
use crate::queue::{
    EVALUATE_FIT_QUEUE, Enqueued, EvaluateFitInput, ExplainFitInput, Liveness,
    PURGE_AI_DERIVED_QUEUE, ParseResumeInput, PurgeAiDerivedInput, ReevaluateFitInput, ResumeQueue,
};
use crate::resumes::hooks::Hooks;

/// The resume hooks of a test that reads nothing they enqueue.
pub fn unread_hooks() -> Hooks<'static> {
    static KEYS: LazyLock<DigestKeys> = LazyLock::new(super::digest_keys);
    static QUEUE: LazyLock<RecordingResumeQueue> = LazyLock::new(RecordingResumeQueue::default);
    Hooks {
        keys: &KEYS,
        queue: &*QUEUE,
    }
}

/// Records every enqueue, without a queue. A rolled-back transaction is not taken back.
#[derive(Debug, Clone, Default)]
pub struct RecordingResumeQueue {
    parses: Arc<Mutex<Vec<ParseResumeInput>>>,
    purges: Arc<Mutex<Vec<PurgeAiDerivedInput>>>,
    evaluations: Arc<Mutex<Vec<EvaluateFitInput>>>,
    reevaluations: Arc<Mutex<Vec<ReevaluateFitInput>>>,
    explanations: Arc<Mutex<Vec<ExplainFitInput>>>,
}

impl RecordingResumeQueue {
    /// Takes the parses enqueued since the last call.
    pub fn take_parses(&self) -> Vec<ParseResumeInput> {
        std::mem::take(&mut self.parses.lock().expect("the parses"))
    }

    /// Takes the purges enqueued since the last call.
    pub fn take_purges(&self) -> Vec<PurgeAiDerivedInput> {
        std::mem::take(&mut self.purges.lock().expect("the purges"))
    }

    /// Takes the evaluations enqueued since the last call.
    pub fn take_evaluations(&self) -> Vec<EvaluateFitInput> {
        std::mem::take(&mut self.evaluations.lock().expect("the evaluations"))
    }

    /// Takes the explanations enqueued since the last call.
    pub fn take_explanations(&self) -> Vec<ExplainFitInput> {
        std::mem::take(&mut self.explanations.lock().expect("the explanations"))
    }

    /// Takes the re-evaluations enqueued since the last call.
    pub fn take_reevaluations(&self) -> Vec<ReevaluateFitInput> {
        std::mem::take(&mut self.reevaluations.lock().expect("the re-evaluations"))
    }
}

impl ResumeQueue for RecordingResumeQueue {
    fn parse<'a>(
        &'a self,
        _connection: &'a mut PgConnection,
        input: &'a ParseResumeInput,
    ) -> Enqueued<'a> {
        Box::pin(async move {
            self.parses.lock().expect("the parses").push(*input);
            Ok(())
        })
    }

    fn purge<'a>(
        &'a self,
        _connection: &'a mut PgConnection,
        input: &'a PurgeAiDerivedInput,
    ) -> Enqueued<'a> {
        Box::pin(async move {
            self.purges.lock().expect("the purges").push(*input);
            Ok(())
        })
    }

    /// A parse recorded and not yet taken is a job that still waits.
    fn parse_is_live<'a>(
        &'a self,
        _connection: &'a mut PgConnection,
        input: &'a ParseResumeInput,
    ) -> Liveness<'a> {
        Box::pin(async move { Ok(self.parses.lock().expect("the parses").contains(input)) })
    }

    fn evaluate_fit<'a>(
        &'a self,
        _connection: &'a mut PgConnection,
        input: &'a EvaluateFitInput,
    ) -> Enqueued<'a> {
        Box::pin(async move {
            self.evaluations
                .lock()
                .expect("the evaluations")
                .push(*input);
            Ok(())
        })
    }

    fn reevaluate_fit<'a>(
        &'a self,
        _connection: &'a mut PgConnection,
        input: &'a ReevaluateFitInput,
    ) -> Enqueued<'a> {
        Box::pin(async move {
            self.reevaluations
                .lock()
                .expect("the re-evaluations")
                .push(*input);
            Ok(())
        })
    }

    fn explain_fit<'a>(
        &'a self,
        _connection: &'a mut PgConnection,
        input: &'a ExplainFitInput,
    ) -> Enqueued<'a> {
        Box::pin(async move {
            self.explanations
                .lock()
                .expect("the explanations")
                .push(*input);
            Ok(())
        })
    }
}

/// The evaluation tasks of `application` on the real queue.
pub async fn queued_evaluations(pool: &PgPool, application: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM underway.task
         WHERE task_queue_name = $1
           AND input -> 'step_input' ->> 'application_id' = $2::uuid::text",
    )
    .bind(EVALUATE_FIT_QUEUE)
    .bind(application)
    .fetch_one(pool)
    .await
    .expect("read the queue")
}

/// The purge tasks of `candidate` on the real queue.
pub async fn queued_purges(pool: &PgPool, candidate: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM underway.task
         WHERE task_queue_name = $1 AND input -> 'step_input' ->> 'candidate_id' = $2::uuid::text",
    )
    .bind(PURGE_AI_DERIVED_QUEUE)
    .bind(candidate)
    .fetch_one(pool)
    .await
    .expect("read the queue")
}
