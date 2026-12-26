//! The purge of expired submissions (§5.7), on the injectable clock.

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
