//! The job gate (ADR 0005 §1): a writer of the job row waits only for the scoring transactions
//! that already hold the job, never for the ones that start after it. Each test proves an order
//! through the lock waits that the database reports, never through a time.

use ats_core::calibration::recovery::recover;
use ats_core::calibration::rescore::enqueue_fanout;
use ats_core::ids::JobId;
use ats_core::jobs::testing::{lock_job_gate, share_job, share_job_gate};
use ats_core::queue::{EvaluateFitInput, ExplainFitInput};
use serde_json::{Value, json};
use std::time::Duration;
use uuid::Uuid;

use super::common::call;
use super::{Scored, execute, lost_children, scalar, settings};

fn request(
    f: &Scored,
    method: &'static str,
    rest: &'static str,
    body: Option<Value>,
) -> tokio::task::JoinHandle<super::TestResponse> {
    let router = f.app.router.clone();
    let owner = f.owner.clone();
    let uri = format!("/v1/business-units/{}/jobs/{}/{rest}", f.unit, f.job);
    tokio::spawn(async move { call(&router, method, &uri, &owner, body).await })
}

fn save(f: &Scored, overall: u8) -> tokio::task::JoinHandle<super::TestResponse> {
    let body = settings(overall, 100 - overall, 0, Value::Null);
    request(f, "PUT", "match-settings", Some(body))
}

fn close(f: &Scored) -> tokio::task::JoinHandle<super::TestResponse> {
    request(f, "POST", "close", None)
}

fn new_stage(f: &Scored) -> tokio::task::JoinHandle<super::TestResponse> {
    request(f, "POST", "stages", Some(json!({ "name": "Phone review" })))
}

fn job(f: &Scored) -> JobId {
    JobId::from_uuid(f.job)
}

#[tokio::test]
async fn a_save_goes_before_the_scoring_that_starts_after_it_waits() {
    let f = lost_children().await;
    let older = f.rescores().await[0];
    // The older run owes its whole cohort again, so a fan-out that reads the old version would
    // enqueue it.
    execute(
        &f.app.pool,
        "UPDATE job_rescore_runs SET cursor = NULL, completed_at = NULL",
    )
    .await;
    let mut first = share_job(&f.app.pool, job(&f)).await;
    let holder = first.backend_pid().await;
    let mut saved = save(&f, 60);
    ats_core::testing::until_waiters_on_or_done(&f.app.pool, holder, 1, &mut saved).await;

    let jobs = f.jobs.clone();
    let mut second = tokio::spawn(async move { enqueue_fanout(&jobs, older).await });
    ats_core::testing::until_waiters_on_or_done(&f.app.pool, holder, 2, &mut second).await;
    drop(first);

    let saved = saved.await.unwrap();
    assert_eq!(saved.status, 200, "{}", saved.text);
    second.await.unwrap().expect("the fan-out");
    // It read the job after the save committed, so its version had moved.
    assert!(f.queue.take_rescored_applications().is_empty());
}

#[tokio::test]
async fn a_status_change_goes_before_the_scoring_that_starts_after_it_waits() {
    let f = lost_children().await;
    let due = f.due().await[0];
    let mut first = share_job(&f.app.pool, job(&f)).await;
    let holder = first.backend_pid().await;
    let mut closed = close(&f);
    ats_core::testing::until_waiters_on_or_done(&f.app.pool, holder, 1, &mut closed).await;

    let jobs = f.jobs.clone();
    let mut second = tokio::spawn(async move { recover(&jobs, due).await });
    ats_core::testing::until_waiters_on_or_done(&f.app.pool, holder, 2, &mut second).await;
    drop(first);

    let closed = closed.await.unwrap();
    assert_eq!(closed.status, 200, "{}", closed.text);
    second.await.unwrap().expect("the pass");
    // It read the job after the close committed.
    assert!(f.queue.take_evaluations().is_empty());
}

/// Every writer asks for the gate: nothing but the gate is held here.
#[tokio::test]
async fn every_writer_of_the_job_row_waits_at_the_gate() {
    let f = Scored::new().await;
    for write in [new_stage, |f: &Scored| save(f, 60), close] {
        let mut gate = share_job_gate(&f.app.pool, job(&f)).await;
        let holder = gate.backend_pid().await;
        let mut written = write(&f);
        ats_core::testing::until_waiters_on_or_done(&f.app.pool, holder, 1, &mut written).await;
        drop(gate);
        let written = written.await.unwrap();
        assert!(written.status.is_success(), "{}", written.text);
    }
}

/// A move's foreign keys share the job row's key, which a save does not change (spec §4).
#[tokio::test]
async fn a_save_does_not_wait_for_a_lock_on_the_key_of_the_job() {
    let f = Scored::new().await;
    let mut held = f.app.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *held)
        .await
        .unwrap();
    sqlx::query("SELECT id FROM jobs FOR KEY SHARE")
        .execute(&mut *held)
        .await
        .unwrap();
    let saved = save(&f, 60).await.unwrap();
    assert_eq!(saved.status, 200, "{}", saved.text);
    held.rollback().await.unwrap();
}

async fn first_application(f: &Scored) -> EvaluateFitInput {
    let task = f.rescores().await[0];
    let application: Uuid = scalar(
        &f.app.pool,
        "SELECT id FROM applications ORDER BY id LIMIT 1",
    )
    .await;
    EvaluateFitInput {
        organization_id: task.organization_id,
        business_unit_id: task.business_unit_id,
        application_id: application,
        in_bulk: false,
    }
}

/// An evaluation, a fan-out and a recovery pass each ask for the gate: nothing but the gate is
/// held here.
#[tokio::test]
async fn every_scoring_transaction_waits_behind_a_writer_at_the_gate() {
    let f = lost_children().await;
    let fan_out = f.rescores().await[0];
    let due = f.due().await[0];
    let evaluation = first_application(&f).await;
    execute(&f.app.pool, "DELETE FROM application_fit_evaluations").await;
    for work in ["evaluation", "fan-out", "recovery"] {
        let mut gate = lock_job_gate(&f.app.pool, job(&f)).await;
        let holder = gate.backend_pid().await;
        let jobs = f.jobs.clone();
        let mut done = tokio::spawn(async move {
            match work {
                "evaluation" => jobs.evaluate(evaluation).await.expect("the job"),
                "fan-out" => enqueue_fanout(&jobs, fan_out).await.expect("the fan-out"),
                _ => recover(&jobs, due).await.expect("the pass"),
            }
        });
        ats_core::testing::until_waiters_on_or_done(&f.app.pool, holder, 1, &mut done).await;
        drop(gate);
        done.await.unwrap();
    }
}

/// No scoring transaction asks for the gate exclusive while it holds it shared: each one ends
/// while another transaction holds the gate shared, which an exclusive request would wait for.
#[tokio::test]
async fn no_scoring_transaction_asks_to_hold_the_gate_alone() {
    let f = lost_children().await;
    let fan_out = f.rescores().await[0];
    let evaluation = first_application(&f).await;
    execute(&f.app.pool, "DELETE FROM application_fit_evaluations").await;
    execute(
        &f.app.pool,
        "UPDATE job_rescore_runs SET cursor = NULL, completed_at = NULL",
    )
    .await;
    let gate = share_job_gate(&f.app.pool, job(&f)).await;
    f.jobs.evaluate(evaluation).await.expect("the job");
    enqueue_fanout(&f.jobs, fan_out).await.expect("the fan-out");
    let due = f.due().await[0];
    recover(&f.jobs, due).await.expect("the pass");
    let scored: i64 = scalar(
        &f.app.pool,
        "SELECT count(*) FROM application_fit_evaluations",
    )
    .await;
    assert_eq!(scored, 1);
    assert!(!f.queue.take_evaluations().is_empty());
    drop(gate);
}

/// The deadlocks the database broke. A scoring job retries the transaction it lost, so only this
/// count shows one. A backend reports it at the latest when it ends, so this first ends every other
/// one, also one that the closed pool left idle.
async fn deadlocks(f: &Scored) -> i64 {
    f.app.pool.close().await;
    let mut settings = f.app.test_db.settings();
    settings.max_connections = 1;
    let pool = ats_core::db::connect(&settings).await.expect("a pool");
    let mut own = pool.acquire().await.expect("a connection");
    tokio::time::timeout(Duration::from_secs(30), async {
        while sqlx::query_scalar::<_, bool>(
            "SELECT count(pg_terminate_backend(pid)) > 0 FROM pg_stat_activity
             WHERE datname = current_database() AND backend_type = 'client backend'
                 AND pid <> pg_backend_pid()",
        )
        .fetch_one(&mut *own)
        .await
        .expect("the backends")
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("every other backend ends");
    sqlx::query_scalar("SELECT deadlocks FROM pg_stat_database WHERE datname = current_database()")
        .fetch_one(&mut *own)
        .await
        .expect("the statistics")
}

#[tokio::test]
async fn writers_scoring_and_an_erasure_at_once_end_without_a_deadlock() {
    let f = lost_children().await;
    let fan_out = f.rescores().await[0];
    let due = f.due().await[0];
    let evaluation = first_application(&f).await;
    let erased: Uuid = scalar(
        &f.app.pool,
        "SELECT candidate_id FROM applications ORDER BY id DESC LIMIT 1",
    )
    .await;
    // The first application keeps its evaluation, stale since the save: the explanation reads it
    // while the evaluation replaces it.
    let explanation = ExplainFitInput {
        organization_id: evaluation.organization_id,
        business_unit_id: evaluation.business_unit_id,
        application_id: evaluation.application_id,
    };
    execute(
        &f.app.pool,
        "UPDATE job_rescore_runs SET cursor = NULL, completed_at = NULL",
    )
    .await;
    let erasure = format!("/v1/business-units/{}/candidates/{erased}/erasure", f.unit);
    let body = Some(json!({ "confirm": true }));
    // A job that closes first is not explained, so the call goes out before the writers start:
    // the explanation commits among them.
    let jobs = f.jobs.clone();
    let explaining = tokio::spawn(async move { jobs.explain(explanation).await });
    tokio::time::timeout(Duration::from_secs(30), async {
        while f.fake.requests().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the explanation's call");
    let (first_save, second_save, stage, closed, erasure, evaluated, explained, fanned, recovered) = tokio::join!(
        save(&f, 60),
        save(&f, 70),
        new_stage(&f),
        close(&f),
        call(&f.app.router, "POST", &erasure, &f.owner, body),
        f.jobs.evaluate(evaluation),
        explaining,
        enqueue_fanout(&f.jobs, fan_out),
        recover(&f.jobs, due),
    );
    for response in [first_save.unwrap(), second_save.unwrap(), erasure] {
        assert_eq!(response.status, 200, "{}", response.text);
    }
    let closed = closed.unwrap();
    assert_eq!(closed.status, 200, "{}", closed.text);
    // A stage of a job that closed first is refused.
    let stage = stage.unwrap();
    assert!(
        [201, 409].contains(&stage.status.as_u16()),
        "{}",
        stage.text
    );
    evaluated.expect("the evaluation");
    fanned.expect("the fan-out");
    recovered.expect("the pass");
    explained.unwrap().expect("the explanation");
    assert_eq!(deadlocks(&f).await, 0);
}
