//! What the re-score must leave alone, and how its tasks meet the writes that race them.

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use ats_core::ai::CredentialResolver;
use ats_core::calibration::configuration::request_rescore;
use ats_core::testing::{until_someone_waits_on, until_waiters_on};
use futures_util::future::BoxFuture;
use sqlx::{Postgres, Transaction};

use super::*;

/// A run whose pass settled with every application scored.
async fn settled() -> Scored {
    let f = lost_children().await;
    let due = f.due().await;
    recover(&f.jobs, due[0]).await.expect("the pass");
    f.evaluate_queued().await;
    let due = f.due().await;
    recover(&f.jobs, due[0]).await.expect("the pass");
    assert_eq!(f.run_row().await["outstanding_count"], 0);
    f
}

/// A new candidate and their application without a resume, copies of existing rows. A
/// generated column takes no value, so the candidate's columns are read first.
async fn new_candidate(pool: &sqlx::PgPool) -> String {
    let columns: String = scalar(
        pool,
        "SELECT string_agg(column_name, ', ' ORDER BY ordinal_position)
         FROM information_schema.columns
         WHERE table_name = 'candidates' AND is_generated = 'NEVER'",
    )
    .await;
    format!(
        "INSERT INTO candidates ({columns})
         SELECT {columns} FROM (
             SELECT (jsonb_populate_record(c, jsonb_build_object(
                 'id', gen_random_uuid(), 'email', 'new@example.com'))).*
             FROM candidates c LIMIT 1
         ) copy"
    )
}
const NEW_APPLICATION: &str = "\
INSERT INTO applications
SELECT (jsonb_populate_record(a, jsonb_build_object(
    'id', gen_random_uuid(), 'resume_document_id', NULL, 'candidate_id',
    (SELECT id FROM candidates WHERE email = 'new@example.com')))).*
FROM applications a LIMIT 1";

#[tokio::test]
async fn a_write_that_makes_nothing_eligible_leaves_the_run_alone() {
    let f = settled().await;
    execute(&f.app.pool, SET_RESUME).await;
    // Setting the resume reopened the run, as it must.
    execute(&f.app.pool, SETTLE_AGAIN).await;
    let before = f.run_row().await;
    let new_candidate = new_candidate(&f.app.pool).await;
    for write in [
        new_candidate.as_str(),
        NEW_APPLICATION,
        // What a withdrawal purge and an erasure remove.
        "DELETE FROM application_fit_evaluations",
        "UPDATE resume_parses SET status = 'failed', failure_code = 'unreadable',
             parsed_profile_json = NULL",
        "UPDATE applications SET resume_document_id = NULL",
        "UPDATE candidate_documents SET review_status = 'pending_review'",
        // An erasure.
        "UPDATE candidates SET full_name = NULL, email = NULL, phone = NULL,
             anonymized_at = now() WHERE email = 'new@example.com'",
    ] {
        execute(&f.app.pool, write).await;
        assert_eq!(f.run_row().await, before, "{write}");
    }
}

const SET_RESUME: &str = "\
UPDATE applications a SET resume_document_id = d.id
FROM candidate_documents d WHERE d.application_id = a.id";

const SETTLE_AGAIN: &str = "UPDATE job_rescore_runs SET outstanding_count = 0";

/// A submission to the job, not yet confirmed, so it names no candidate.
const UNCONFIRMED_SUBMISSION: &str = "\
INSERT INTO application_submissions (id, organization_id, business_unit_id, job_id, reference, contact_key_kind, contact_key_digest,
    submitted_contact, upload, knockout_answers, knockout_flagged, privacy_notice,
    form_revision, source, pending_consents, created_at)
SELECT gen_random_uuid(), organization_id, business_unit_id, job_id, '0123ABCD', 'email', sha256(convert_to('k', 'UTF8')), '{}', '{}', '[]', false, '{}',
    '1', 'career_site', '[]', now()
FROM applications LIMIT 1";

const CONFIRM_SUBMISSION: &str = "\
UPDATE application_submissions s SET confirmed_at = now(), confirmed_via = 'email_link',
    kind = 'initial', candidate_id = d.candidate_id, application_id = d.application_id,
    document_id = d.id
FROM candidate_documents d WHERE d.application_id IS NOT NULL
    AND d.id = (SELECT resume.id FROM candidate_documents resume ORDER BY resume.id LIMIT 1)";

#[tokio::test]
async fn each_write_that_makes_an_application_eligible_reopens_a_settled_run() {
    let f = settled().await;
    // Each pair is what puts the row in the state before the write, and the write.
    for (before_it, write) in [
        (
            "UPDATE resume_parses SET status = 'pending', parsed_profile_json = NULL",
            "UPDATE resume_parses SET status = 'succeeded', parsed_profile_json = '{}'",
        ),
        (
            SETTLE_AGAIN,
            "UPDATE resume_parses SET consent_grant_id = gen_random_uuid()",
        ),
        (
            "UPDATE candidate_documents SET review_status = 'pending_review'",
            "UPDATE candidate_documents SET review_status = 'accepted'",
        ),
        (UNCONFIRMED_SUBMISSION, CONFIRM_SUBMISSION),
        (SETTLE_AGAIN, SET_RESUME),
        (
            SETTLE_AGAIN,
            "UPDATE jobs SET requirements_json =
                 jsonb_set(requirements_json, '{criteria,0,name}', '\"Go\"')",
        ),
    ] {
        execute(&f.app.pool, before_it).await;
        execute(&f.app.pool, SETTLE_AGAIN).await;
        let settled = f.run_row().await;
        execute(&f.app.pool, write).await;
        let reopened = f.run_row().await;
        assert_eq!(reopened["outstanding_count"], Value::Null, "{write}");
        assert!(
            reopened["evidence_revision"].as_i64() > settled["evidence_revision"].as_i64(),
            "{write}"
        );
    }
}

#[tokio::test]
async fn a_save_of_a_closed_job_asks_for_no_evaluation() {
    for missing in [
        "DELETE FROM candidate_skill_embeddings",
        "DELETE FROM job_criterion_embeddings",
    ] {
        let f = Scored::new().await;
        execute(&f.app.pool, missing).await;
        f.status("closed").await;
        let requests = f.fake.embed_requests().len();
        f.call(
            "PUT",
            "match-settings",
            Some(settings(50, 50, 0, Value::Null)),
        )
        .await;
        let task = f.rescores().await[0];
        enqueue_fanout(&f.jobs, task).await.expect("the fan-out");
        for child in f.queue.take_rescored_applications() {
            f.jobs.rescore(child).await.expect("the re-score");
        }
        assert!(f.queue.take_evaluations().is_empty(), "{missing}");
        assert_eq!(f.fake.embed_requests().len(), requests, "{missing}");
    }
}

#[tokio::test]
async fn the_sweep_finishes_a_stopped_fan_out_only_after_fifteen_minutes() {
    let f = Scored::new().await;
    f.call(
        "PUT",
        "match-settings",
        Some(settings(50, 50, 0, Value::Null)),
    )
    .await;
    reconcile_rescore_runs(&f.app.pool, &f.queue, f.app.clock.as_ref())
        .await
        .expect("the sweep");
    assert!(f.queue.take_rescored_jobs().is_empty());
    f.app.clock.advance(Duration::from_secs(15 * 60));
    reconcile_rescore_runs(&f.app.pool, &f.queue, f.app.clock.as_ref())
        .await
        .expect("the sweep");
    assert_eq!(f.queue.take_rescored_jobs(), f.rescores().await);
}

/// A transaction of the test that holds a lock, and its backend.
struct Held {
    tx: Transaction<'static, Postgres>,
    pid: i32,
}

async fn hold(pool: &PgPool, lock: &str) -> Held {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    let pid = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    sqlx::raw_sql(lock).execute(&mut *tx).await.unwrap();
    Held { tx, pid }
}

/// Stops a pass between the page it discovered and the locks it takes on it.
async fn hold_candidate(pool: &PgPool, candidate: Uuid) -> Held {
    let lock = format!("SELECT 1 FROM candidates WHERE id = '{candidate}' FOR NO KEY UPDATE");
    hold(pool, &lock).await
}

/// Stops a pass that holds its locks, before it writes an attempt.
const BEFORE_AN_ATTEMPT: &str = "LOCK TABLE job_rescore_recovery_attempts IN SHARE MODE";

const ATTEMPTS: &str =
    "SELECT coalesce(sum(attempts), 0)::bigint FROM job_rescore_recovery_attempts";

pub(super) async fn candidate_of(f: &Scored, email: &str) -> (Uuid, Uuid) {
    let of = |column: &str| {
        format!(
            "SELECT {column} FROM candidates c JOIN applications a ON a.candidate_id = c.id
             WHERE c.email = '{email}'"
        )
    };
    let candidate = scalar(&f.app.pool, &of("c.id")).await;
    (candidate, scalar(&f.app.pool, &of("a.id")).await)
}

async fn pass(f: &Scored) {
    let due = f.due().await;
    recover(&f.jobs, due[0]).await.expect("the pass");
}

fn applications(evaluations: &[EvaluateFitInput]) -> Vec<Uuid> {
    evaluations.iter().map(|one| one.application_id).collect()
}

/// A save, its fan-out, and every child lost.
async fn save_and_lose(f: &Scored, overall: u8) {
    f.call(
        "PUT",
        "match-settings",
        Some(settings(overall, 100 - overall, 0, Value::Null)),
    )
    .await;
    let task = *f.rescores().await.last().expect("a fan-out");
    enqueue_fanout(&f.jobs, task).await.expect("the fan-out");
    f.queue.take_rescored_applications();
}

/// Appends the next consent row of the candidate, a copy of the newest one, and returns its ID.
async fn consent(held: &mut Held, candidate: Uuid, action: &str) -> Uuid {
    sqlx::query_scalar(
        "INSERT INTO privacy_consents
         SELECT (jsonb_populate_record(c, jsonb_build_object('id', gen_random_uuid(),
             'action', $2::text, 'occurred_at', c.occurred_at + interval '1 second'))).*
         FROM privacy_consents c WHERE c.candidate_id = $1 ORDER BY c.occurred_at DESC LIMIT 1
         RETURNING id",
    )
    .bind(candidate)
    .bind(action)
    .fetch_one(&mut *held.tx)
    .await
    .unwrap()
}

#[derive(Debug, Clone, Copy)]
enum Fence {
    Closure,
    Save,
    Evidence,
}

const FENCES: [Fence; 3] = [Fence::Closure, Fence::Save, Fence::Evidence];

async fn fence(f: &Scored, what: Fence, candidate: Uuid) {
    match what {
        Fence::Closure => f.status("closed").await,
        Fence::Save => {
            f.call(
                "PUT",
                "match-settings",
                Some(settings(60, 40, 0, Value::Null)),
            )
            .await;
        }
        Fence::Evidence => {
            execute(
                &f.app.pool,
                &format!("UPDATE candidates SET email = 'x@example.com' WHERE id = '{candidate}'"),
            )
            .await;
        }
    }
}

/// The first run, whatever the job's settings are now.
async fn first_run(f: &Scored) -> Value {
    let row: String = scalar(
        &f.app.pool,
        "SELECT to_jsonb(r)::text FROM job_rescore_runs r ORDER BY match_settings_version LIMIT 1",
    )
    .await;
    serde_json::from_str(&row).expect("the run")
}

#[tokio::test]
async fn a_write_before_a_page_is_locked_makes_the_page_write_nothing() {
    for what in FENCES {
        let f = lost_children().await;
        let (candidate, _) = candidate_of(&f, "ana@example.com").await;
        let due = f.due().await;
        // The evidence write needs the row itself, so it is made by the holder.
        let mut held = hold_candidate(&f.app.pool, candidate).await;
        let writes = async {
            until_someone_waits_on(&f.app.pool, held.pid).await;
            if matches!(what, Fence::Evidence) {
                sqlx::query("UPDATE candidates SET email = 'x@example.com' WHERE id = $1")
                    .bind(candidate)
                    .execute(&mut *held.tx)
                    .await
                    .unwrap();
            } else {
                fence(&f, what, candidate).await;
            }
            held.tx.commit().await.unwrap();
        };
        let (result, ()) = tokio::join!(recover(&f.jobs, due[0]), writes);
        result.expect("the pass");
        assert!(f.queue.take_evaluations().is_empty(), "{what:?}");
        assert_eq!(f.number(ATTEMPTS).await, 0, "{what:?}");
        let run = first_run(&f).await;
        assert_eq!(run["last_recovery_at"], Value::Null, "{what:?}");
        assert_eq!(run["unsettled_recovery_passes"], 0, "{what:?}");
    }
}

#[tokio::test]
async fn a_write_between_the_snapshot_and_publication_keeps_the_charge_and_publishes_nothing() {
    for what in FENCES {
        let f = lost_children().await;
        let (candidate, _) = candidate_of(&f, "ana@example.com").await;
        let due = f.due().await;
        let charging = hold(&f.app.pool, BEFORE_AN_ATTEMPT).await;
        let writes = async {
            until_someone_waits_on(&f.app.pool, charging.pid).await;
            // Queued behind the pass's write, so it is granted before the snapshot reads.
            let exclusive = hold(
                &f.app.pool,
                "LOCK TABLE job_rescore_recovery_attempts IN ACCESS EXCLUSIVE MODE",
            );
            let release = async {
                until_waiters_on(&f.app.pool, charging.pid, 2).await;
                charging.tx.commit().await.unwrap();
            };
            let (snapshot, ()) = tokio::join!(exclusive, release);
            until_someone_waits_on(&f.app.pool, snapshot.pid).await;
            fence(&f, what, candidate).await;
            snapshot.tx.commit().await.unwrap();
        };
        let (result, ()) = tokio::join!(recover(&f.jobs, due[0]), writes);
        result.expect("the pass");
        assert_eq!(f.queue.take_evaluations().len(), 2, "{what:?}");
        assert_eq!(f.number(ATTEMPTS).await, 2, "{what:?}");
        let run = first_run(&f).await;
        assert_eq!(run["outstanding_count"], Value::Null, "{what:?}");
        assert_eq!(run["last_recovery_at"], Value::Null, "{what:?}");
        assert_eq!(run["incomplete_at"], Value::Null, "{what:?}");
        assert_eq!(run["unsettled_recovery_passes"], 0, "{what:?}");
    }
}

/// Another organization with a run and an attempt of its own. Returns its run and attempts.
async fn bystander(f: &Scored) -> (Uuid, String) {
    let (org, unit) = testing::create_organization(&f.app.pool, "other").await;
    let user =
        testing::insert_user(&f.app.pool, org, "other@example.com", OrgRole::Owner, None).await;
    let job = seed(&f.app, org, unit, user, 2).await;
    let (org, unit) = (org.as_uuid(), unit.as_uuid());
    execute(
        &f.app.pool,
        &format!(
            "INSERT INTO job_rescore_runs (organization_id, business_unit_id, job_id,
                 calibration_version, match_settings_version, reason, completed_at, created_at)
             VALUES ('{org}', '{unit}', '{job}', 0, 0, 'match_settings', now(), now())"
        ),
    )
    .await;
    execute(
        &f.app.pool,
        &format!(
            "INSERT INTO job_rescore_recovery_attempts (organization_id, business_unit_id,
                 job_id, calibration_version, match_settings_version, application_id,
                 evidence_key, attempts)
             SELECT '{org}', '{unit}', '{job}', 0, 0, id, sha256(convert_to('k', 'UTF8')), 1
             FROM applications WHERE job_id = '{job}'"
        ),
    )
    .await;
    (org, rows_of(f, org).await)
}

async fn rows_of(f: &Scored, organization: Uuid) -> String {
    scalar(
        &f.app.pool,
        &format!(
            "SELECT jsonb_build_array(
                 (SELECT jsonb_agg(r) FROM job_rescore_runs r
                  WHERE organization_id = '{organization}'),
                 (SELECT jsonb_agg(t ORDER BY application_id) FROM job_rescore_recovery_attempts t
                  WHERE organization_id = '{organization}'),
                 (SELECT count(*) FROM application_fit_evaluations
                  WHERE organization_id = '{organization}'))::text"
        ),
    )
    .await
}

const FUNNEL: &str = "\
SELECT jsonb_build_array(
    (SELECT jsonb_agg(jsonb_build_array(id, job_id, current_stage_id) ORDER BY id)
     FROM applications),
    (SELECT count(*) FROM stage_transitions))::text";

pub(super) async fn erase(f: &Scored, candidate: Uuid) {
    let uri = format!(
        "/v1/business-units/{}/candidates/{candidate}/erasure",
        f.unit
    );
    let body = json!({ "confirm": true });
    let response = call(&f.app.router, "POST", &uri, &f.owner, Some(body)).await;
    assert_eq!(response.status, 200, "{}", response.text);
    assert_eq!(response.json()["status"], "completed", "{}", response.text);
}

#[tokio::test]
async fn erasure_and_recovery_leave_no_attempt_of_the_erased_candidate_in_either_order() {
    for erasure_first in [true, false] {
        let f = lost_children().await;
        let (candidate, application) = candidate_of(&f, "ana@example.com").await;
        let (_, kept) = candidate_of(&f, "bia@example.com").await;
        // No legal hold, so the request erases at once.
        execute(
            &f.app.pool,
            &format!(
                "UPDATE candidates SET created_at = '2016-01-01', last_activity_at = '2016-01-01'
                 WHERE id = '{candidate}'"
            ),
        )
        .await;
        // The seeded file key is not one the store would mint, which an erasure refuses.
        execute(
            &f.app.pool,
            "UPDATE candidate_documents SET object_key =
                 'orgs/' || organization_id || '/resumes/' || id",
        )
        .await;
        // Attempts across two version pairs.
        pass(&f).await;
        save_and_lose(&f, 70).await;
        pass(&f).await;
        f.queue.take_evaluations();
        let (other, others) = bystander(&f).await;
        let funnel: String = scalar(&f.app.pool, FUNNEL).await;
        let own = format!(
            "SELECT count(*) FROM job_rescore_recovery_attempts
             WHERE application_id = '{application}'"
        );
        assert_eq!(f.number(&own).await, 2);
        let due = f.due().await;
        let due = *due
            .iter()
            .find(|task| task.job_id == f.job)
            .expect("the run of this job");

        let held = if erasure_first {
            hold_candidate(&f.app.pool, candidate).await
        } else {
            hold(&f.app.pool, BEFORE_AN_ATTEMPT).await
        };
        let pid = held.pid;
        let release = async {
            until_waiters_on(&f.app.pool, pid, 2).await;
            held.tx.commit().await.unwrap();
        };
        let result = if erasure_first {
            let recovery = async {
                until_waiters_on(&f.app.pool, pid, 1).await;
                recover(&f.jobs, due).await
            };
            tokio::join!(erase(&f, candidate), recovery, release).1
        } else {
            let erasure = async {
                until_waiters_on(&f.app.pool, pid, 1).await;
                erase(&f, candidate).await;
            };
            tokio::join!(recover(&f.jobs, due), erasure, release).0
        };
        result.expect("the pass");
        let asked = applications(&f.queue.take_evaluations());
        assert_eq!(asked.contains(&application), !erasure_first);
        assert!(asked.contains(&kept));

        assert_eq!(f.number(&own).await, 0, "erasure first: {erasure_first}");
        pass(&f).await;
        assert!(!applications(&f.queue.take_evaluations()).contains(&application));
        assert_eq!(f.number(&own).await, 0);
        assert_eq!(scalar::<String>(&f.app.pool, FUNNEL).await, funnel);
        let kept_attempts = format!(
            "SELECT count(*) FROM job_rescore_recovery_attempts WHERE application_id = '{kept}'"
        );
        assert_eq!(f.number(&kept_attempts).await, 2);
        assert_eq!(rows_of(&f, other).await, others);
    }
}

#[tokio::test]
async fn a_withdrawal_and_a_new_grant_with_the_purge_paused_start_a_new_budget() {
    let f = lost_children().await;
    let (candidate, application) = candidate_of(&f, "ana@example.com").await;
    let (_, second) = candidate_of(&f, "bia@example.com").await;
    pass(&f).await;
    f.queue.take_evaluations();
    let spent = format!(
        "SELECT coalesce(sum(attempts), 0)::bigint FROM job_rescore_recovery_attempts
         WHERE application_id = '{application}'"
    );

    // Withdrawn and granted again while a page waits. No purge runs, so the parse of grant A
    // stays.
    let due = f.due().await;
    let mut held = hold_candidate(&f.app.pool, candidate).await;
    let mut grant = Uuid::nil();
    let writes = async {
        until_someone_waits_on(&f.app.pool, held.pid).await;
        consent(&mut held, candidate, "withdrawn").await;
        grant = consent(&mut held, candidate, "granted").await;
        held.tx.commit().await.unwrap();
    };
    let (result, ()) = tokio::join!(recover(&f.jobs, due[0]), writes);
    result.expect("the pass");
    assert_eq!(applications(&f.queue.take_evaluations()), [second]);
    assert_eq!(f.number(&spent).await, 1);

    pass(&f).await;
    assert_eq!(applications(&f.queue.take_evaluations()), [second]);
    assert_eq!(f.run_row().await["outstanding_count"], 1);

    // A scoring parse under grant B, whose first evaluation ends without a score.
    execute(
        &f.app.pool,
        &format!(
            "UPDATE resume_parses SET consent_grant_id = '{grant}'
             WHERE candidate_id = '{candidate}'"
        ),
    )
    .await;
    pass(&f).await;
    assert!(applications(&f.queue.take_evaluations()).contains(&application));
    assert_eq!(f.number(&spent).await, 2);
    let first_of_b = format!(
        "SELECT count(*) FROM job_rescore_recovery_attempts
         WHERE application_id = '{application}' AND attempts = 1"
    );
    assert_eq!(f.number(&first_of_b).await, 2);
}

/// Queues a live task of the application, as the worker would hold it.
async fn live_task(f: &Scored, evaluation: &EvaluateFitInput) {
    let queues = ats_workers::resume_jobs::ResumeQueues::build(f.app.pool.clone())
        .await
        .expect("the queues");
    let mut connection = f.app.pool.acquire().await.unwrap();
    ResumeQueue::evaluate_fit(&queues, &mut connection, evaluation)
        .await
        .expect("the enqueue");
}

fn evaluation(f: &Scored, task: &RescoreJobInput, application: Uuid) -> EvaluateFitInput {
    EvaluateFitInput {
        organization_id: task.organization_id,
        business_unit_id: f.unit.as_uuid(),
        application_id: application,
        in_bulk: false,
    }
}

#[tokio::test]
async fn an_application_with_a_live_task_keeps_its_whole_budget() {
    let f = lost_children().await;
    let (_, first) = candidate_of(&f, "ana@example.com").await;
    let (_, second) = candidate_of(&f, "bia@example.com").await;
    let task = f.rescores().await[0];
    live_task(&f, &evaluation(&f, &task, second)).await;
    for _ in 0..3 {
        pass(&f).await;
        assert_eq!(applications(&f.queue.take_evaluations()), [first]);
    }
    assert_eq!(f.run_row().await["incomplete_at"], Value::Null);
    execute(
        &f.app.pool,
        "DELETE FROM underway.task WHERE task_queue_name = 'fit.evaluate_application'",
    )
    .await;
    pass(&f).await;
    assert_eq!(applications(&f.queue.take_evaluations()), [second]);
    assert_eq!(f.number(ATTEMPTS).await, 4);
}

#[tokio::test]
async fn a_success_of_the_third_attempt_settles_the_run_complete() {
    let f = lost_children().await;
    for _ in 0..2 {
        pass(&f).await;
        f.queue.take_evaluations();
    }
    // The third attempt is live while its pass settles.
    let queues = ats_workers::resume_jobs::ResumeQueues::build(f.app.pool.clone())
        .await
        .expect("the queues");
    let mut jobs = f.jobs.clone();
    jobs.queue = Arc::new(queues);
    let due = f.due().await;
    recover(&jobs, due[0]).await.expect("the pass");
    assert_eq!(f.run_row().await["incomplete_at"], Value::Null);
    for email in ["ana@example.com", "bia@example.com"] {
        let (_, application) = candidate_of(&f, email).await;
        let asked = evaluation(&f, &due[0], application);
        f.jobs.evaluate(asked).await.expect("the job");
    }
    f.evaluate_queued().await;
    execute(
        &f.app.pool,
        "DELETE FROM underway.task WHERE task_queue_name = 'fit.evaluate_application'",
    )
    .await;
    pass(&f).await;
    let run = f.run_row().await;
    assert_eq!(run["outstanding_count"], 0);
    assert_eq!(run["incomplete_at"], Value::Null);
}

#[tokio::test]
async fn a_charge_survives_a_stopped_pass_and_a_rolled_back_enqueue_leaves_none() {
    let f = lost_children().await;
    f.queue.allow_rescores(Some(0));
    let due = f.due().await;
    assert!(recover(&f.jobs, due[0]).await.is_err());
    assert_eq!(f.number(ATTEMPTS).await, 0);
    f.queue.allow_rescores(None);

    // Stopped after its page committed and before it settled.
    let due = f.due().await;
    let charging = hold(&f.app.pool, BEFORE_AN_ATTEMPT).await;
    let jobs = f.jobs.clone();
    let stopped = tokio::spawn(async move { recover(&jobs, due[0]).await });
    until_someone_waits_on(&f.app.pool, charging.pid).await;
    let exclusive = hold(
        &f.app.pool,
        "LOCK TABLE job_rescore_recovery_attempts IN ACCESS EXCLUSIVE MODE",
    );
    let release = async {
        until_waiters_on(&f.app.pool, charging.pid, 2).await;
        charging.tx.commit().await.unwrap();
    };
    let (snapshot, ()) = tokio::join!(exclusive, release);
    until_someone_waits_on(&f.app.pool, snapshot.pid).await;
    stopped.abort();
    assert!(stopped.await.unwrap_err().is_cancelled());
    snapshot.tx.commit().await.unwrap();
    assert_eq!(f.number(ATTEMPTS).await, 2);
    assert_eq!(f.run_row().await["outstanding_count"], Value::Null);
}

#[tokio::test]
async fn reopening_keeps_the_spent_attempts_and_a_new_version_starts_at_zero() {
    let f = lost_children().await;
    for _ in 0..2 {
        pass(&f).await;
    }
    f.status("closed").await;
    f.status("open").await;
    f.queue.take_evaluations();
    pass(&f).await;
    assert_eq!(f.queue.take_evaluations().len(), 2);
    assert_eq!(f.number(ATTEMPTS).await, 6);
    assert_eq!(f.run_row().await["incomplete_reason"], "attempts_exhausted");

    save_and_lose(&f, 70).await;
    pass(&f).await;
    assert_eq!(f.queue.take_evaluations().len(), 2);
    assert_eq!(f.number(ATTEMPTS).await, 8);
}

#[tokio::test]
async fn two_sweeps_leave_one_pass_under_the_key_of_the_run() {
    let f = lost_children().await;
    let queues = ats_workers::resume_jobs::ResumeQueues::build(f.app.pool.clone())
        .await
        .expect("the queues");
    f.app.clock.advance(Duration::from_secs(15 * 60));
    for _ in 0..2 {
        reconcile_rescore_runs(&f.app.pool, &queues, f.app.clock.as_ref())
            .await
            .expect("the sweep");
    }
    let queued = "SELECT count(*) FROM underway.task
        WHERE task_queue_name = 'fit.recover_rescore_run'";
    assert_eq!(f.number(queued).await, 1);
    let once = "SELECT count(*) FROM underway.task
        WHERE task_queue_name = 'fit.recover_rescore_run'
            AND (retry_policy).max_attempts = 1";
    assert_eq!(f.number(once).await, 1);
}

#[tokio::test]
async fn a_pass_of_one_organization_touches_nothing_of_another() {
    let f = lost_children().await;
    let (other, others) = bystander(&f).await;
    let due = f.due().await;
    let own = due
        .iter()
        .find(|task| task.job_id == f.job)
        .expect("the run");
    recover(&f.jobs, *own).await.expect("the pass");
    assert!(
        f.queue
            .take_evaluations()
            .iter()
            .all(|one| one.organization_id != other)
    );
    assert_eq!(rows_of(&f, other).await, others);
}

#[tokio::test]
async fn a_calibration_run_asks_for_a_full_evaluation_of_every_scoring_parse() {
    let f = Scored::new().await;
    forget_the_scores(&f).await;
    f.call(
        "PUT",
        "match-settings",
        Some(settings(50, 50, 0, Value::Null)),
    )
    .await;
    execute(
        &f.app.pool,
        "UPDATE job_rescore_runs SET reason = 'calibration'",
    )
    .await;
    let task = f.rescores().await[0];
    enqueue_fanout(&f.jobs, task).await.expect("the fan-out");
    assert_eq!(f.queue.take_evaluations().len(), 2);
    assert!(f.queue.take_rescored_applications().is_empty());
}

#[tokio::test]
async fn recovery_asks_for_an_application_that_a_settings_run_skipped() {
    let f = Scored::new().await;
    let (_, skipped) = candidate_of(&f, "ana@example.com").await;
    execute(
        &f.app.pool,
        &format!("DELETE FROM application_fit_evaluations WHERE application_id = '{skipped}'"),
    )
    .await;
    f.call(
        "PUT",
        "match-settings",
        Some(settings(50, 50, 0, Value::Null)),
    )
    .await;
    f.rescore().await;
    assert_eq!(f.counts().await, (1, 1));
    pass(&f).await;
    assert_eq!(applications(&f.queue.take_evaluations()), [skipped]);
}

#[tokio::test]
async fn a_rolled_back_configuration_change_leaves_no_scan() {
    let f = Scored::new().await;
    let queues = ats_workers::resume_jobs::ResumeQueues::build(f.app.pool.clone())
        .await
        .expect("the queues");
    let organization: Uuid = scalar(&f.app.pool, "SELECT organization_id FROM jobs").await;
    let mut tx = testing::tenant_tx(&f.app.pool, OrganizationId::from_uuid(organization)).await;
    let stored = EmbeddingConfiguration::of(&provider("another")).expect("a configuration");
    request_rescore(&queues, &mut tx, &stored)
        .await
        .expect("the request");
    drop(tx);
    let queued = "SELECT count(*) FROM underway.task
        WHERE task_queue_name = 'fit.rescore_organization'";
    assert_eq!(f.number(queued).await, 0);
}

pub(super) fn provider(embedding_model: &str) -> ProviderConfig {
    ProviderConfig {
        provider: ProviderKind::Fake,
        base_url: None,
        endpoint_source: EndpointSource::Operator,
        model: "fake-model".to_owned(),
        api_key: Secret::default(),
        embedding_model: Some(embedding_model.to_owned()),
        account_generation: None,
    }
}

/// Answers `fake-embed` for the first `before` reads, then another model.
struct Changing {
    before: Mutex<usize>,
    reads: AtomicUsize,
}

impl CredentialResolver for Changing {
    fn resolve(&self, _: Uuid) -> BoxFuture<'_, Result<Option<ProviderConfig>, LlmError>> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        let mut before = self.before.lock().expect("the reads");
        let model = if *before > 0 { "fake-embed" } else { "another" };
        *before = before.saturating_sub(1);
        Box::pin(async move { Ok(Some(provider(model))) })
    }
}

#[tokio::test]
async fn a_second_change_stops_the_first_scan_before_it_starts_and_while_it_runs() {
    let mut f = Scored::new().await;
    copy_evaluated(&f.app.pool, 600).await;
    let target = Some(current_digest());
    execute(
        &f.app.pool,
        "UPDATE application_fit_evaluations SET config_digest = repeat('0', 64)",
    )
    .await;
    let scan = RescoreOrganizationInput {
        organization_id: scalar(&f.app.pool, "SELECT organization_id FROM jobs").await,
        target,
    };
    // Only the two seeded applications have a scoring parse; each can fall in either batch.
    let first_batch: i64 = scalar(
        &f.app.pool,
        "SELECT count(*) FROM (SELECT candidate_id FROM applications ORDER BY id LIMIT 500) a
         JOIN candidates c ON c.id = a.candidate_id
         WHERE c.email IN ('ana@example.com', 'bia@example.com')",
    )
    .await;
    // Changed before the scan starts, and after its first batch.
    for (before, asked, reads) in [(0, 0, 1), (1, first_batch, 2)] {
        let resolver = Arc::new(Changing {
            before: Mutex::new(before),
            reads: AtomicUsize::new(0),
        });
        f.jobs.gateway = LlmGateway::new(
            GatewaySettings::default(),
            resolver.clone(),
            Arc::new(InMemoryUsageStore::new()),
            f.app.clock.clone(),
        );
        rescore_organization(&f.jobs, scan.clone())
            .await
            .expect("the scan");
        let found = i64::try_from(f.queue.take_evaluations().len()).unwrap();
        assert_eq!(found, asked);
        assert_eq!(resolver.reads.load(Ordering::SeqCst), reads);
    }
}

/// A run whose recovery asked three times, with every evaluation refused, and gave up.
async fn gave_up() -> Scored {
    let f = lost_children().await;
    for _ in 0..3 {
        pass(&f).await;
        f.queue.take_evaluations();
    }
    assert_eq!(f.run_row().await["incomplete_reason"], "attempts_exhausted");
    f
}

/// The hourly sweep of the organization.
async fn hourly(f: &Scored) {
    let organization_id = f.rescores().await[0].organization_id;
    let input = RescoreOrganizationInput {
        organization_id,
        target: None,
    };
    rescore_organization(&f.jobs, input)
        .await
        .expect("the hourly sweep");
}

#[tokio::test]
async fn the_hourly_sweep_scores_what_a_recovery_gave_up_on() {
    let f = gave_up().await;
    let run = f.run_row().await;
    hourly(&f).await;
    f.evaluate_queued().await;
    assert_eq!(f.counts().await, (2, 0));
    assert_eq!(f.run_row().await, run);
    assert_eq!(f.number(ATTEMPTS).await, 6);
}

#[tokio::test]
async fn the_hourly_sweep_scores_what_a_run_that_never_settled_left() {
    let f = lost_children().await;
    f.queue.allow_rescores(Some(0));
    for _ in 0..3 {
        let due = f.due().await;
        assert!(recover(&f.jobs, due[0]).await.is_err());
    }
    let due = f.due().await;
    recover(&f.jobs, due[0]).await.expect("the pass");
    assert_eq!(f.run_row().await["incomplete_reason"], "settlement_failed");
    f.queue.allow_rescores(None);

    hourly(&f).await;
    f.evaluate_queued().await;
    assert_eq!(f.counts().await, (2, 0));
}

#[tokio::test]
async fn the_hourly_sweep_leaves_a_run_under_recovery_alone() {
    let f = lost_children().await;
    pass(&f).await;
    f.queue.take_evaluations();
    hourly(&f).await;
    assert!(f.queue.take_evaluations().is_empty());
}

#[tokio::test]
async fn the_hourly_sweep_leaves_a_live_task_of_an_ended_run_alone() {
    let f = gave_up().await;
    let (_, waiting) = candidate_of(&f, "ana@example.com").await;
    let (_, other) = candidate_of(&f, "bia@example.com").await;
    execute(
        &f.app.pool,
        "INSERT INTO underway.task_queue (name) VALUES ('fit.evaluate_application')
         ON CONFLICT (name) DO NOTHING",
    )
    .await;
    let organization = f.rescores().await[0].organization_id;
    execute(
        &f.app.pool,
        &format!(
            "INSERT INTO underway.task (id, task_queue_name, input, state)
             VALUES (gen_random_uuid(), 'fit.evaluate_application', jsonb_build_object(
                 'step_input', jsonb_build_object('organization_id', '{organization}'::uuid,
                 'application_id', '{waiting}'::uuid)), 'pending')"
        ),
    )
    .await;
    hourly(&f).await;
    assert_eq!(applications(&f.queue.take_evaluations()), [other]);
}

/// A paid call that failed is left to staff.
#[tokio::test]
async fn the_hourly_sweep_leaves_a_recorded_failure_of_an_ended_run_alone() {
    let f = gave_up().await;
    let (candidate, failed) = candidate_of(&f, "ana@example.com").await;
    let (_, other) = candidate_of(&f, "bia@example.com").await;
    execute(
        &f.app.pool,
        &format!("DELETE FROM candidate_skill_embeddings WHERE candidate_id = '{candidate}'"),
    )
    .await;
    f.fake
        .script_embed_failure(LlmError::ProviderRejected { status: 400 });
    let run = f.rescores().await[0];
    f.jobs
        .evaluate(evaluation(&f, &run, failed))
        .await
        .expect("the job");
    hourly(&f).await;
    assert_eq!(applications(&f.queue.take_evaluations()), [other]);
}
