//! The purge of expired submissions (§5.7), on the injectable clock.

use std::cell::RefCell;
use std::sync::Once;

use ats_core::ai::PgUsageStore;
use ats_core::auth::cleanup;
use ats_core::fast_apply::purge;

use super::*;

const HOUR: Duration = Duration::from_secs(3600);

impl Fixture {
    async fn purge(&self) -> u64 {
        purge::expired(&self.pool, self.clock_now()).await.unwrap()
    }
}

#[tokio::test]
async fn an_expired_submission_goes_with_its_credentials_and_upload_and_is_counted() {
    let fixture = fixture().await;
    let submission = fixture.submit("New Person", 'a').await;
    fixture.session(submission).await;
    fixture.clock.advance(HOUR * 47);
    assert_eq!(fixture.purge().await, 0);
    assert_eq!(fixture.count("application_submissions").await, 1);
    fixture.clock.advance(HOUR * 25);

    assert_eq!(fixture.purge().await, 1);

    for table in [
        "application_submissions",
        "application_confirmation_sessions",
        "portal_links",
        "confirmation_email_outbox",
        "confirmation_email_windows",
        "confirmation_email_days",
    ] {
        assert_eq!(fixture.count(table).await, 0, "{table}");
    }
    assert_eq!(fixture.count("object_deletions").await, 1);
    let expired: i64 = fixture
        .scalar("SELECT dropped_count FROM job_intake_drops WHERE reason = 'expired'")
        .await;
    assert_eq!(expired, 1);
    let reason: String = fixture
        .scalar(
            "SELECT details ->> 'reason' FROM audit_logs
             WHERE action = 'application.submission_dropped'",
        )
        .await;
    assert_eq!(reason, "expired");
    assert_eq!(fixture.purge().await, 0);
}

#[tokio::test]
async fn a_confirmed_submission_and_one_that_is_held_stay() {
    let fixture = fixture().await;
    let confirmed = fixture.submit("New Person", 'a').await;
    let proof = fixture.session(confirmed).await;
    fixture.confirm(&proof, confirmed).await.unwrap();
    let held = fixture.submit("New Person", 'b').await;
    fixture.clock.advance(HOUR * 49);
    let (lock, _) = hold(&fixture, &lock_submission(held)).await;

    assert_eq!(fixture.purge().await, 0);
    lock.commit().await.unwrap();
    assert_eq!(fixture.purge().await, 1);

    assert_eq!(fixture.count("application_submissions").await, 1);
    assert_eq!(fixture.count("candidate_documents").await, 1);
}

/// Two replicas whose batches name the same two jobs in opposite orders: the drop counters are
/// written in job order, so neither waits for the other while it holds one.
#[tokio::test]
async fn two_purges_of_the_same_jobs_in_opposite_orders_both_commit() {
    let fixture = fixture().await;
    let candidate = CandidateId::from_uuid(fixture.scalar("SELECT id FROM candidates").await);
    let second_job = insert_application(
        &fixture.pool,
        fixture.org,
        fixture.unit,
        candidate,
        fixture.actor,
        now(),
    )
    .await
    .job_id;
    let mut ids = Vec::new();
    for file in ['a', 'b', 'c', 'd'] {
        // An address each, so that each one has an email waiting to be sent.
        let email = format!("{file}@example.test");
        ids.push(
            fixture
                .submit_with(&email, "New Person", file, &[], Vec::new())
                .await,
        );
    }
    ids.sort_by_key(|id| id.as_uuid());
    // The batches take their rows in ID order: one meets the first job first, the other last.
    for id in [ids[1], ids[2]] {
        fixture
            .run(&format!(
                "UPDATE application_submissions SET job_id = '{second_job}' WHERE id = '{}'",
                id.as_uuid()
            ))
            .await;
    }
    fixture.clock.advance(HOUR * 49);
    let (others, _) = hold(
        &fixture,
        &format!(
            "SELECT 1 FROM application_submissions WHERE id IN ('{}', '{}') FOR UPDATE",
            ids[2].as_uuid(),
            ids[3].as_uuid()
        ),
    )
    .await;
    // Stops the first purge between its two submissions.
    let (between, pid) = hold(
        &fixture,
        &format!(
            "SELECT 1 FROM confirmation_email_outbox
             WHERE application_submission_id = '{}' FOR UPDATE",
            ids[1].as_uuid()
        ),
    )
    .await;
    let (done, finished) = tokio::sync::oneshot::channel();

    let (first, second, ()) = tokio::join!(
        purge::expired(&fixture.pool, fixture.clock_now()),
        async {
            until_waiters_on(&fixture.pool, pid, 1).await;
            others.commit().await.unwrap();
            let report = purge::expired(&fixture.pool, fixture.clock_now()).await;
            // The last task may have stopped listening.
            let _ = done.send(());
            report
        },
        async {
            tokio::select! {
                _ = finished => {}
                () = until_waiters_on(&fixture.pool, pid, 2) => {}
            }
            between.commit().await.unwrap();
        }
    );

    assert_eq!((first.unwrap(), second.unwrap()), (2, 2));
    let counts: i64 = fixture
        .scalar(
            "SELECT count(*) FROM job_intake_drops
             WHERE reason = 'expired' AND dropped_count = 2",
        )
        .await;
    assert_eq!(counts, 2);
    let audited: i64 = fixture
        .scalar("SELECT count(*) FROM audit_logs WHERE action = 'application.submission_dropped'")
        .await;
    assert_eq!(audited, 4);
}

/// Makes every `DELETE` on `table` that matches `condition` fail, until [`repair`].
async fn break_deletes(fixture: &Fixture, table: &str, condition: &str) {
    fixture
        .run(
            "CREATE OR REPLACE FUNCTION test_refuse() RETURNS trigger LANGUAGE plpgsql
             AS $$ BEGIN RAISE EXCEPTION 'refused by the test'; END $$",
        )
        .await;
    fixture
        .run(&format!(
            "CREATE TRIGGER test_refuse BEFORE DELETE ON {table}
             {condition} EXECUTE FUNCTION test_refuse()"
        ))
        .await;
}

async fn repair(fixture: &Fixture, table: &str) {
    fixture
        .run(&format!("DROP TRIGGER test_refuse ON {table}"))
        .await;
}

#[tokio::test]
async fn an_earlier_purge_that_keeps_failing_does_not_keep_an_expired_submission() {
    let fixture = fixture().await;
    fixture.submit("New Person", 'a').await;
    fixture.clock.advance(HOUR * 49);
    fixture
        .run("ALTER TABLE sso_sign_in_flows RENAME TO sso_flows_moved")
        .await;

    for _ in 0..2 {
        let failed = cleanup::purge_expired(&fixture.pool, fixture.clock_now())
            .await
            .unwrap_err();
        assert!(failed.others);
        assert!(!failed.applications);
    }

    assert_eq!(fixture.count("application_submissions").await, 0);
}

#[tokio::test]
async fn one_organization_that_fails_does_not_keep_the_submissions_of_another() {
    let fixture = fixture().await;
    let neighbor = fixture.neighbor().await;
    fixture.submit("New Person", 'a').await;
    neighbor.submit("Other Person", 'b').await;
    fixture.clock.advance(HOUR * 49);
    neighbor.clock.advance(HOUR * 49);
    // The purge takes organizations in ID order: break the first one.
    let first = fixture.org.as_uuid().min(neighbor.org.as_uuid());
    let condition = format!("FOR EACH ROW WHEN (OLD.organization_id = '{first}')");
    break_deletes(&fixture, "application_submissions", &condition).await;
    let left =
        format!("SELECT count(*) FROM application_submissions WHERE organization_id = '{first}'");

    let failed = cleanup::purge_expired(&fixture.pool, fixture.clock_now())
        .await
        .unwrap_err();

    assert!(failed.applications);
    assert!(!failed.others);
    assert_eq!(fixture.count("application_submissions").await, 1);
    assert_eq!(fixture.scalar::<i64>(&left).await, 1);

    repair(&fixture, "application_submissions").await;
    assert_eq!(fixture.purge().await, 1);
    assert_eq!(fixture.count("application_submissions").await, 0);
}

#[tokio::test]
async fn a_failed_delete_of_ended_records_does_not_keep_an_expired_submission() {
    let fixture = fixture().await;
    fixture.submit("New Person", 'a').await;
    fixture.clock.advance(HOUR * 73);
    break_deletes(&fixture, "confirmation_email_windows", "FOR EACH STATEMENT").await;

    assert!(
        purge::expired(&fixture.pool, fixture.clock_now())
            .await
            .is_err()
    );

    assert_eq!(fixture.count("application_submissions").await, 0);
    assert_eq!(fixture.count("confirmation_email_days").await, 0);
}

/// Adds expired submissions until the organization has `count`, and returns their IDs in order.
async fn expired_submissions(fixture: &Fixture, count: usize) -> Vec<Uuid> {
    fixture.submit("New Person", 'a').await;
    let org = fixture.org.as_uuid();
    fixture
        .run(&format!(
            "INSERT INTO application_submissions
             SELECT (jsonb_populate_record(s, jsonb_build_object(
                 'id', gen_random_uuid(),
                 'upload', jsonb_set(s.upload, '{{object_key}}',
                     to_jsonb((s.upload ->> 'object_key') || '-' || n))))).*
             FROM application_submissions s, generate_series(2, {count}) n
             WHERE s.organization_id = '{org}'"
        ))
        .await;
    fixture.clock.advance(HOUR * 49);
    let ids: Vec<Uuid> = fixture
        .scalar(&format!(
            "SELECT array_agg(id ORDER BY id) FROM application_submissions
             WHERE organization_id = '{org}'"
        ))
        .await;
    assert_eq!(ids.len(), count);
    ids
}

/// One run deletes every submission but the `broken` ones, each counted and audited once, and
/// fails; the run after the repair deletes those.
async fn assert_only_the_broken_stay(fixture: &Fixture, ids: &[Uuid], broken: &[Uuid]) {
    let listed: Vec<String> = broken.iter().map(|id| format!("'{id}'")).collect();
    let condition = format!("FOR EACH ROW WHEN (OLD.id IN ({}))", listed.join(","));
    break_deletes(fixture, "application_submissions", &condition).await;

    assert!(
        purge::expired(&fixture.pool, fixture.clock_now())
            .await
            .is_err()
    );

    let left: Vec<Uuid> = fixture
        .scalar("SELECT array_agg(id ORDER BY id) FROM application_submissions")
        .await;
    assert_eq!(left, broken);
    assert_dropped(fixture, ids.len() - broken.len()).await;

    repair(fixture, "application_submissions").await;
    assert_eq!(fixture.purge().await, broken.len() as u64);
    assert_eq!(fixture.count("application_submissions").await, 0);
    assert_dropped(fixture, ids.len()).await;
}

async fn assert_dropped(fixture: &Fixture, count: usize) {
    let counted: i64 = fixture
        .scalar("SELECT dropped_count::bigint FROM job_intake_drops WHERE reason = 'expired'")
        .await;
    let audited: i64 = fixture
        .scalar("SELECT count(*) FROM audit_logs WHERE action = 'application.submission_dropped'")
        .await;
    assert_eq!((counted, audited), (count as i64, count as i64));
}

#[tokio::test]
async fn a_submission_that_cannot_be_deleted_does_not_keep_the_others() {
    let fixture = fixture().await;
    let ids = expired_submissions(&fixture, 53).await;
    assert_only_the_broken_stay(&fixture, &ids, &ids[..1]).await;
}

#[tokio::test]
async fn failures_in_two_batches_do_not_keep_the_others() {
    let fixture = fixture().await;
    let ids = expired_submissions(&fixture, 103).await;
    assert_only_the_broken_stay(&fixture, &ids, &[ids[3], ids[60]]).await;
}

/// A lost connection, a lock timeout and a full disk are no single row's fault: the organization waits for
/// the next run after one attempt, and the other organizations go on.
#[tokio::test]
async fn a_lost_connection_a_lock_timeout_or_a_full_disk_stops_only_that_organization() {
    const TERMINATE: &str = "PERFORM pg_terminate_backend(pg_backend_pid());";
    const LOCK: &str = "RAISE EXCEPTION USING ERRCODE = 'lock_not_available';";
    const FULL: &str = "RAISE EXCEPTION USING ERRCODE = 'disk_full';";
    const DELETE: (&str, &str) = ("DELETE ON application_submissions", "OLD");
    // The purge queues the deletion of each upload, which can fail the same way.
    const QUEUE: (&str, &str) = ("INSERT ON object_deletions", "NEW");
    for (fault, (event, row)) in [
        (TERMINATE, DELETE),
        (LOCK, DELETE),
        (LOCK, QUEUE),
        (FULL, DELETE),
    ] {
        let fixture = fixture().await;
        let neighbor = fixture.neighbor().await;
        // The purge takes organizations in ID order: fail the first one.
        let (failing, other) = if fixture.org.as_uuid() < neighbor.org.as_uuid() {
            (&fixture, &neighbor)
        } else {
            (&neighbor, &fixture)
        };
        expired_submissions(failing, 3).await;
        other.submit("Other Person", 'b').await;
        other.clock.advance(HOUR * 49);
        // A sequence keeps its value when the transaction rolls back.
        fixture.run("CREATE SEQUENCE test_attempts").await;
        fixture
            .run(&format!(
                "CREATE FUNCTION test_fault() RETURNS trigger LANGUAGE plpgsql AS $$
                 BEGIN PERFORM nextval('test_attempts'); {fault} RETURN {row}; END $$"
            ))
            .await;
        fixture
            .run(&format!(
                "CREATE TRIGGER test_fault BEFORE {event}
                 FOR EACH ROW WHEN ({row}.organization_id = '{}')
                 EXECUTE FUNCTION test_fault()",
                failing.org.as_uuid()
            ))
            .await;

        assert!(
            purge::expired(&fixture.pool, fixture.clock_now())
                .await
                .is_err(),
            "{fault}"
        );

        let attempts: i64 = fixture.scalar("SELECT last_value FROM test_attempts").await;
        assert_eq!(attempts, 1, "{fault}");
        assert_eq!(fixture.count("application_submissions").await, 3, "{fault}");
    }
}

thread_local! {
    static LOG: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

/// Writes to the log of the thread that logs, which is the thread of its test.
struct ThreadLog;

impl std::io::Write for ThreadLog {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        LOG.with_borrow_mut(|log| log.extend_from_slice(bytes));
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Starts to record the warnings of this thread. The subscriber is global, so that no test on
/// another thread can switch a callsite off for this one.
fn record_warnings() {
    static SUBSCRIBER: Once = Once::new();
    SUBSCRIBER.call_once(|| {
        tracing_subscriber::fmt()
            .with_writer(|| ThreadLog)
            .with_max_level(tracing::Level::WARN)
            .with_ansi(false)
            .init();
    });
    LOG.with_borrow_mut(Vec::clear);
}

fn warnings() -> String {
    LOG.with_borrow(|log| String::from_utf8(log.clone()).unwrap())
}

#[tokio::test]
async fn a_failed_submission_logs_the_purge_whose_row_it_is_and_the_sqlstate() {
    let fixture = fixture().await;
    let ids = expired_submissions(&fixture, 2).await;
    let condition = format!("FOR EACH ROW WHEN (OLD.id = '{}')", ids[0]);
    break_deletes(&fixture, "application_submissions", &condition).await;
    record_warnings();

    assert!(
        purge::expired(&fixture.pool, fixture.clock_now())
            .await
            .is_err()
    );

    let log = warnings();
    let line = log
        .lines()
        .find(|line| line.contains(&format!("submission_id={}", ids[0])))
        .unwrap_or_else(|| panic!("{log}"));
    for part in [
        "purge=\"expired_applications\"".to_owned(),
        format!("organization_id={}", fixture.org.as_uuid()),
        "sqlstate=\"P0001\"".to_owned(),
    ] {
        assert!(line.contains(&part), "{part}: {line}");
    }
    // The text of the database's error, which the trigger raises.
    assert!(!log.contains("refused by the test"), "{log}");

    // The same when the queued deletion of its upload is what fails.
    repair(&fixture, "application_submissions").await;
    fixture
        .run(
            "CREATE TRIGGER test_refuse BEFORE INSERT ON object_deletions
             FOR EACH ROW EXECUTE FUNCTION test_refuse()",
        )
        .await;
    record_warnings();

    assert!(
        purge::expired(&fixture.pool, fixture.clock_now())
            .await
            .is_err()
    );

    let log = warnings();
    let line = log
        .lines()
        .find(|line| line.contains(&format!("submission_id={}", ids[0])))
        .unwrap_or_else(|| panic!("{log}"));
    assert!(line.contains("sqlstate=\"P0001\""), "{line}");
    assert!(!log.contains("refused by the test"), "{log}");
}

#[tokio::test]
async fn every_other_purge_that_fails_logs_its_cause() {
    let fixture = fixture().await;
    for table in ["sessions", "identity_phone_sends", "llm_rate_windows"] {
        fixture
            .run(&format!("ALTER TABLE {table} RENAME TO {table}_moved"))
            .await;
    }
    record_warnings();

    assert!(
        cleanup::purge_expired(&fixture.pool, fixture.clock_now())
            .await
            .is_err()
    );
    assert!(
        PgUsageStore::new(fixture.pool.clone())
            .purge_expired_rate_windows(fixture.clock_now())
            .await
            .is_err()
    );

    let log = warnings();
    for purge in ["sessions", "identity_rows", "llm_rate_windows"] {
        let line = log
            .lines()
            .find(|line| line.contains(&format!("purge=\"{purge}\"")))
            .unwrap_or_else(|| panic!("{purge}: {log}"));
        assert!(line.contains("sqlstate=\"42P01\""), "{line}");
    }
    assert!(
        !log.contains("_moved") && !log.contains("does not exist"),
        "{log}"
    );
}
