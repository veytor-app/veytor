//! ATS-002 S7 AC 4, 5, and 6: the erasure outbox, funnel counts, and the retention sweeper, on a
//! real PostgreSQL 17 database, a local object store, and the injectable clock (consent and
//! privacy spec §5.7.1, §5.8, §7.6, §7.8; ADR 0004 §7).

mod erasure_support;

use std::collections::BTreeMap;
use std::sync::Arc;

use ats_core::country_packs::Purpose;
use ats_core::db;
use ats_core::ids::{BusinessUnitId, CandidateId};
use ats_core::privacy::consents::{ConsentAction, ConsentRecord, ConsentState, ConsentStatus};
use ats_core::privacy::erasure::{ErasureStatus, Requester};
use ats_core::privacy::jobs::{self, DELETE_OBJECTS_JOB};
use ats_core::privacy::registry::CandidateRef;
use ats_core::privacy::sweep::{self, SweepReport};
use ats_core::queue::PURGE_AI_DERIVED_QUEUE;
use ats_core::repo;
use ats_core::storage::ObjectStore;
use ats_core::testing::ai_feature::append_consent;
use ats_core::testing::erasure::candidate_file_key;
use ats_core::testing::{self, TestDatabase};
use erasure_support::{World, audit_count, system_execute};
use jiff::{SignedDuration, Timestamp};
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

fn start() -> Timestamp {
    "2026-12-01T10:00:00Z".parse().unwrap()
}

fn days(n: i64) -> SignedDuration {
    SignedDuration::from_hours(n * 24)
}

async fn database() -> (TestDatabase, PgPool, Arc<tempfile::TempDir>) {
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    (test_db, pool, Arc::new(tempfile::tempdir().unwrap()))
}

/// A candidate without the seeded extras, created at `at`, whose retention ends at
/// `retention_until`.
async fn plain_candidate(
    world: &World,
    unit: BusinessUnitId,
    at: Timestamp,
    retention_until: Timestamp,
) -> CandidateId {
    let id = testing::insert_candidate(
        &world.pool,
        world.org,
        unit,
        world.owner,
        "Plain Candidate",
        &format!("{}@example.com", Uuid::new_v4().simple()),
        at,
    )
    .await;
    set_retention(world, id, retention_until).await;
    id
}

async fn set_retention(world: &World, id: CandidateId, until: Timestamp) {
    let mut tx = world.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE candidates SET retention_until = to_timestamp($2::float8 / 1000000) WHERE id = $1",
    )
    .bind(id.as_uuid())
    .bind(until.as_microsecond())
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
}

async fn sweep_at(world: &World, now: Timestamp) -> SweepReport {
    sweep::sweep_organization(&world.erasure, world.org, now)
        .await
        .unwrap()
}

async fn latest(
    world: &World,
    unit: BusinessUnitId,
    id: CandidateId,
    purpose: Purpose,
) -> Option<ConsentRecord> {
    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    let row = repo::privacy_consents::latest(&mut tx, unit, id, purpose)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    row
}

async fn anonymized_at(world: &World, unit: BusinessUnitId, id: CandidateId) -> Option<Timestamp> {
    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    let row = repo::candidates::get(&mut tx, unit, id)
        .await
        .unwrap()
        .unwrap();
    tx.commit().await.unwrap();
    row.anonymized_at
}

async fn ledger_len(pool: &PgPool, id: CandidateId) -> usize {
    erasure_support::rows_about(pool, "privacy_consents", id.as_uuid())
        .await
        .len()
}

async fn grant(
    world: &World,
    unit: BusinessUnitId,
    id: CandidateId,
    at: Timestamp,
    expires: Timestamp,
) {
    append_consent(
        &world.pool,
        world.org,
        unit,
        id,
        Purpose::TalentPool,
        ConsentAction::Granted,
        1,
        Some(expires),
        at,
    )
    .await;
}

async fn erase(
    world: &World,
    unit: BusinessUnitId,
    id: CandidateId,
    at: Timestamp,
) -> ats_core::privacy::erasure::ErasureReceipt {
    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    let receipt = world
        .erasure
        .erase(
            &mut tx,
            &CandidateRef {
                business_unit_id: unit,
                candidate_id: id,
                at,
            },
            Requester::Staff(world.owner),
            None,
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    receipt
}

/// Resume matching spec §7.11: expiry purges like a withdrawal. Only the `ai_scoring` expiry
/// queues the purge, with the five tries of the purge queue, and only once.
#[tokio::test]
async fn an_expired_ai_scoring_grant_queues_the_purge_of_ai_derived_data() {
    let (_db, pool, root) = database().await;
    let world = World::new(&pool, "expiry-purge", root).await;
    let t0 = start();
    let far = t0 + days(3650);
    let scored = plain_candidate(&world, world.eu, t0, far).await;
    let pooled = plain_candidate(&world, world.eu, t0, far).await;
    grant(&world, world.eu, pooled, t0, t0 + days(30)).await;
    append_consent(
        &pool,
        world.org,
        world.eu,
        scored,
        Purpose::AiScoring,
        ConsentAction::Granted,
        1,
        Some(t0 + days(30)),
        t0,
    )
    .await;
    let queued = || async {
        sqlx::query_as::<_, (String, i32)>(
            "SELECT input -> 'step_input' ->> 'candidate_id', (retry_policy).max_attempts
             FROM underway.task WHERE task_queue_name = $1",
        )
        .bind(PURGE_AI_DERIVED_QUEUE)
        .fetch_all(&pool)
        .await
        .unwrap()
    };

    sweep_at(&world, t0 + days(29)).await;
    assert!(queued().await.is_empty());
    // A sweep that rolls back enqueues nothing: the commit is refused.
    for statement in [
        "CREATE FUNCTION refuse_commit() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN RAISE EXCEPTION 'refused'; END $$",
        "CREATE CONSTRAINT TRIGGER refuse_commit AFTER INSERT ON privacy_consents
         DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION refuse_commit()",
    ] {
        sqlx::query(statement).execute(&pool).await.unwrap();
    }
    assert!(
        sweep::sweep_organization(&world.erasure, world.org, t0 + days(31))
            .await
            .is_err()
    );
    assert!(queued().await.is_empty());
    sqlx::query("DROP TRIGGER refuse_commit ON privacy_consents")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(sweep_at(&world, t0 + days(31)).await.expired_grants, 2);
    assert_eq!(queued().await, vec![(scored.as_uuid().to_string(), 5)]);
    sweep_at(&world, t0 + days(31)).await;
    assert_eq!(queued().await.len(), 1);
}

/// AC 6, consent expiry: an `expired` row only for a grant past its `expires_at` that is still
/// the latest row of its pair, written once, at the expiry.
#[tokio::test]
async fn consent_expiry_writes_one_expired_row_for_a_grant_that_is_still_the_latest() {
    let (_db, pool, root) = database().await;
    let world = World::new(&pool, "expiry", root).await;
    let t0 = start();
    let far = t0 + days(3650);
    let lapsed = plain_candidate(&world, world.eu, t0, far).await;
    let withdrawn = plain_candidate(&world, world.eu, t0, far).await;
    let renewed = plain_candidate(&world, world.eu, t0, far).await;
    for id in [lapsed, withdrawn, renewed] {
        grant(&world, world.eu, id, t0, t0 + days(30)).await;
    }
    append_consent(
        &pool,
        world.org,
        world.eu,
        withdrawn,
        Purpose::TalentPool,
        ConsentAction::Withdrawn,
        1,
        None,
        t0 + days(10),
    )
    .await;
    grant(&world, world.eu, renewed, t0 + days(20), t0 + days(60)).await;

    assert_eq!(sweep_at(&world, t0 + days(29)).await.expired_grants, 0);
    assert_eq!(sweep_at(&world, t0 + days(31)).await.expired_grants, 1);
    let expired = latest(&world, world.eu, lapsed, Purpose::TalentPool)
        .await
        .unwrap();
    assert_eq!(expired.action, ConsentAction::Expired);
    assert_eq!(expired.occurred_at, t0 + days(30), "recorded at the expiry");
    assert_eq!(expired.evidence_message_id, None);
    assert_eq!(audit_count(&pool, "consent.expired", lapsed).await, 1);

    // A second sweep writes nothing new; a withdrawn grant never expires; the renewed pair's
    // older grant is no longer the latest row.
    let before: Vec<usize> = futures_len(&pool, &[lapsed, withdrawn, renewed]).await;
    assert_eq!(
        sweep_at(&world, t0 + days(31)).await,
        SweepReport::default()
    );
    assert_eq!(
        futures_len(&pool, &[lapsed, withdrawn, renewed]).await,
        before
    );
    assert_eq!(
        latest(&world, world.eu, withdrawn, Purpose::TalentPool)
            .await
            .unwrap()
            .action,
        ConsentAction::Withdrawn
    );
    assert_eq!(audit_count(&pool, "consent.expired", withdrawn).await, 0);
    assert_eq!(
        latest(&world, world.eu, renewed, Purpose::TalentPool)
            .await
            .unwrap()
            .action,
        ConsentAction::Granted
    );
    assert_eq!(sweep_at(&world, t0 + days(61)).await.expired_grants, 1);
    assert_eq!(audit_count(&pool, "consent.expired", renewed).await, 1);
    assert_eq!(
        sweep_at(&world, t0 + days(400)).await,
        SweepReport::default()
    );
}

/// A granted `talent_pool` row must carry an expiry (spec §7.4: for `talent_pool` the grant
/// sets `expires_at`): the schema rejects a null one, while the purposes without a validity
/// period, and a withdrawal, keep a null expiry.
#[tokio::test]
async fn a_talent_pool_grant_without_expiry_is_rejected_by_the_schema() {
    let (_db, pool, root) = database().await;
    let world = World::new(&pool, "null-expiry-forbidden", root).await;
    let t0 = start();
    let candidate = plain_candidate(&world, world.eu, t0, t0 + days(3650)).await;

    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(world.org.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    let err = sqlx::query(
        "INSERT INTO privacy_consents (
            id, organization_id, business_unit_id, candidate_id, purpose, action,
            notice_pack_id, notice_version, notice_sha256, locale, source,
            evidence_message_id, expires_at, occurred_at
         ) VALUES (gen_random_uuid(), $1, $2, $3, 'talent_pool', 'granted',
            'generic', 1, repeat('a', 64), 'en-US', 'portal',
            'evidence@ats.veytor.test', NULL, to_timestamp($4::float8 / 1000000))",
    )
    .bind(world.org.as_uuid())
    .bind(world.eu.as_uuid())
    .bind(candidate.as_uuid())
    .bind(t0.as_microsecond())
    .execute(&mut *tx)
    .await
    .expect_err("a granted talent_pool row without an expiry");
    let db_err = err.as_database_error().expect("a database error");
    assert_eq!(db_err.code().as_deref(), Some("23514"), "{err}");
    assert!(
        db_err
            .message()
            .contains("privacy_consents_talent_pool_grant_expiry"),
        "{err}"
    );
    drop(tx);

    // The other purposes have no validity period, and a withdrawal never carries an expiry:
    // both keep a null `expires_at`.
    append_consent(
        &pool,
        world.org,
        world.eu,
        candidate,
        Purpose::AiScoring,
        ConsentAction::Granted,
        1,
        None,
        t0,
    )
    .await;
    append_consent(
        &pool,
        world.org,
        world.eu,
        candidate,
        Purpose::TalentPool,
        ConsentAction::Withdrawn,
        1,
        None,
        t0,
    )
    .await;
}

/// The migration that forbids a null expiry refuses to run while such a row already exists,
/// instead of editing the append-only ledger in place: it fails naming the problem.
#[tokio::test]
async fn the_expiry_migration_fails_while_a_null_talent_pool_grant_exists() {
    let (_db, pool, root) = database().await;
    let world = World::new(&pool, "null-expiry-migration", root).await;
    let t0 = start();
    let candidate = plain_candidate(&world, world.eu, t0, t0 + days(3650)).await;

    // The state the database was in before the migration: no constraint, one null grant.
    sqlx::query(
        "ALTER TABLE privacy_consents
         DROP CONSTRAINT privacy_consents_talent_pool_grant_expiry",
    )
    .execute(&pool)
    .await
    .unwrap();
    append_consent(
        &pool,
        world.org,
        world.eu,
        candidate,
        Purpose::TalentPool,
        ConsentAction::Granted,
        1,
        None,
        t0,
    )
    .await;

    let err = sqlx::raw_sql(include_str!(
        "../../../migrations/20261217000000_talent_pool_grant_expiry.sql"
    ))
    .execute(&pool)
    .await
    .expect_err("the migration must refuse existing null talent_pool grants");
    let message = err
        .as_database_error()
        .map(|db| db.message().to_owned())
        .unwrap_or_else(|| err.to_string());
    assert!(message.contains("talent_pool"), "{message}");
    assert!(message.contains("null expires_at"), "{message}");
}

/// Both sides of a `talent_pool` grant's deadline, in Rust and in the sweeper: before it the
/// grant is active and keeps an otherwise-due candidate; at it the grant has expired, the
/// sweeper writes the `expired` row, and the retention anonymization runs.
#[tokio::test]
async fn the_sweeper_anonymizes_an_otherwise_due_candidate_once_the_talent_pool_grant_expires() {
    let (_db, pool, root) = database().await;
    let world = World::new(&pool, "grant-deadline", root).await;
    let t0 = start();
    let expiry = t0 + days(30);
    let candidate = plain_candidate(&world, world.eu, t0, t0 + days(10)).await;
    grant(&world, world.eu, candidate, t0, expiry).await;

    let row = latest(&world, world.eu, candidate, Purpose::TalentPool)
        .await
        .unwrap();
    assert_eq!(
        ConsentState::of(Some(&row), expiry - days(1), 1, false).status,
        ConsentStatus::Active
    );
    assert_eq!(
        ConsentState::of(Some(&row), expiry, 1, false).status,
        ConsentStatus::Expired
    );

    assert_eq!(
        sweep_at(&world, expiry - days(1)).await,
        SweepReport::default()
    );
    assert!(
        anonymized_at(&world, world.eu, candidate).await.is_none(),
        "the live grant keeps the candidate although retention ended"
    );

    let report = sweep_at(&world, expiry).await;
    assert_eq!(report.expired_grants, 1);
    assert_eq!(report.retention_anonymized, 1);
    assert_eq!(
        anonymized_at(&world, world.eu, candidate).await,
        Some(expiry)
    );
    assert_eq!(
        latest(&world, world.eu, candidate, Purpose::TalentPool)
            .await
            .unwrap()
            .action,
        ConsentAction::Expired
    );
}

#[tokio::test]
async fn retention_preserves_a_candidate_whose_grant_commits_during_batch_selection() {
    let (_db, pool, root) = database().await;
    let world = World::new(&pool, "grant-during-sweep", root).await;
    let t0 = start();
    let now = t0 + days(20);
    let candidate = world
        .seed(world.eu, "grant-during-sweep", 5_000_000_000, t0)
        .await;
    set_retention(&world, candidate.id, t0 + days(10)).await;

    // A row lock alone would make the sweep skip the candidate. Pause the SELECT inside
    // its snapshot, before it locks the row, using a policy in this test's database.
    sqlx::raw_sql(
        "CREATE FUNCTION pause_retention_selection() RETURNS boolean LANGUAGE plpgsql AS $$
         BEGIN
             IF current_query() LIKE '%c.retention_until%FOR UPDATE OF c SKIP LOCKED%' THEN
                 PERFORM pg_advisory_xact_lock(1);
             END IF;
             RETURN true;
         END
         $$;
         CREATE POLICY pause_retention_selection ON candidates AS RESTRICTIVE
             FOR SELECT USING (pause_retention_selection());",
    )
    .execute(&pool)
    .await
    .unwrap();

    let mut writer = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(world.org.to_string())
        .execute(&mut *writer)
        .await
        .unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid() FROM pg_advisory_xact_lock(1)")
        .fetch_one(&mut *writer)
        .await
        .unwrap();
    sqlx::query("SELECT id FROM candidates WHERE organization_id = $1 AND id = $2 FOR UPDATE")
        .bind(world.org.as_uuid())
        .bind(candidate.id.as_uuid())
        .fetch_one(&mut *writer)
        .await
        .unwrap();

    let commit_grant = async {
        testing::until_someone_waits_on(&pool, pid).await;
        // Keep the candidate row unchanged. Only the ledger entry appears after the
        // sweep's snapshot, and the commit releases both locks.
        sqlx::query(
            "INSERT INTO privacy_consents (
                id, organization_id, business_unit_id, candidate_id, purpose, action,
                notice_pack_id, notice_version, notice_sha256, locale, source,
                evidence_message_id, expires_at, occurred_at
             ) VALUES (gen_random_uuid(), $1, $2, $3, 'talent_pool', 'granted',
                'generic', 1, repeat('a', 64), 'en-US', 'portal',
                'evidence@ats.veytor.test', to_timestamp($4::float8 / 1000000),
                to_timestamp($5::float8 / 1000000))",
        )
        .bind(world.org.as_uuid())
        .bind(world.eu.as_uuid())
        .bind(candidate.id.as_uuid())
        .bind((now + days(100)).as_microsecond())
        .bind(now.as_microsecond())
        .execute(&mut *writer)
        .await
        .unwrap();
        writer.commit().await.unwrap();
    };
    let (report, ()) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::join!(sweep_at(&world, now), commit_grant)
    })
    .await
    .expect("the grant commits while retention selection is paused");

    assert_eq!(anonymized_at(&world, world.eu, candidate.id).await, None);
    assert_eq!(report.retention_anonymized, 0);
    assert_eq!(
        audit_count(&pool, "retention.anonymized", candidate.id).await,
        0
    );
    assert!(
        testing::snapshot(&pool, "object_deletions")
            .await
            .is_empty()
    );
}

async fn futures_len(pool: &PgPool, ids: &[CandidateId]) -> Vec<usize> {
    let mut lens = Vec::new();
    for id in ids {
        lens.push(ledger_len(pool, *id).await);
    }
    lens
}

/// AC 6: a scheduled erasure runs once its hold ends; retention anonymization goes through the
/// same erasure, with a request of its own; a live talent pool grant keeps the data until it
/// expires (spec §6.4).
#[tokio::test]
async fn the_sweeper_runs_scheduled_erasures_and_anonymizes_ended_retention() {
    let (_db, pool, root) = database().await;
    let world = World::new(&pool, "sweeper", root).await;
    let t0 = start();
    let held = plain_candidate(&world, world.us, t0, t0 + days(365)).await;
    let ended = plain_candidate(&world, world.eu, t0, t0 + days(10)).await;
    let pooled = plain_candidate(&world, world.eu, t0, t0 + days(10)).await;
    grant(&world, world.eu, pooled, t0, t0 + days(100)).await;

    let receipt = erase(&world, world.us, held, t0).await;
    assert_eq!(receipt.status, ErasureStatus::Scheduled);
    assert_eq!(receipt.execute_after, Some(t0 + days(365)));

    let report = sweep_at(&world, t0 + days(11)).await;
    assert_eq!(
        (report.scheduled_erasures, report.retention_anonymized),
        (0, 1)
    );
    assert!(anonymized_at(&world, world.eu, ended).await.is_some());
    assert!(
        anonymized_at(&world, world.eu, pooled).await.is_none(),
        "the talent pool keeps it"
    );
    assert!(
        anonymized_at(&world, world.us, held).await.is_none(),
        "the hold still runs"
    );
    assert_eq!(audit_count(&pool, "retention.anonymized", ended).await, 1);
    assert_eq!(audit_count(&pool, "erasure.completed", ended).await, 0);
    let requests = erasure_support::rows_about(&pool, "privacy_requests", ended.as_uuid()).await;
    assert_eq!(requests.len(), 1);
    assert!(
        requests[0].contains("\"requested_by\":\"system\"")
            && requests[0].contains("\"status\":\"completed\"")
    );

    let report = sweep_at(&world, t0 + days(101)).await;
    assert_eq!((report.expired_grants, report.retention_anonymized), (1, 1));
    assert!(anonymized_at(&world, world.eu, pooled).await.is_some());

    assert_eq!(sweep_at(&world, t0 + days(364)).await.scheduled_erasures, 0);
    let report = sweep_at(&world, t0 + days(366)).await;
    assert_eq!(
        (report.scheduled_erasures, report.retention_anonymized),
        (1, 0)
    );
    assert_eq!(
        anonymized_at(&world, world.us, held).await,
        Some(t0 + days(366))
    );
    assert_eq!(audit_count(&pool, "erasure.scheduled", held).await, 1);
    assert_eq!(audit_count(&pool, "erasure.completed", held).await, 1);
    assert_eq!(audit_count(&pool, "retention.anonymized", held).await, 0);
    let rows = testing::snapshot(&pool, "audit_logs").await;
    let completed = rows
        .iter()
        .find(|row| row.contains("erasure.completed") && row.contains(&held.to_string()))
        .unwrap();
    assert!(completed.contains("\"kind\": \"system\""), "{completed}");
    // Nothing is left but the three erasures' outbox rows, which no deletion job ran for here:
    // older than a day, they are enqueued again.
    assert_eq!(
        sweep_at(&world, t0 + days(500)).await,
        SweepReport {
            deletions_enqueued: 3,
            ..SweepReport::default()
        }
    );
}

/// AC 4: a failure after the commit leaves the deletions in the outbox; a later job run deletes
/// them, and so does the job the sweeper enqueues again once they are a day old.
#[tokio::test]
async fn a_failed_deletion_waits_in_the_outbox_until_a_later_run() {
    let (_db, pool, root) = database().await;
    let world = World::new(&pool, "outbox", root).await;
    let t0 = start();
    let first = world.seed(world.eu, "outboxfirst", 4_000_000_001, t0).await;
    let second = world
        .seed(world.eu, "outboxsecond", 4_000_000_002, t0)
        .await;
    system_execute(
        &pool,
        "UPDATE candidates SET retention_until = now() + interval '20 years' WHERE organization_id = $1",
        world.org.as_uuid(),
    )
    .await;
    let job = jobs::delete_objects_job(
        pool.clone(),
        Some(world.store.clone() as Arc<dyn ObjectStore>),
    )
    .await
    .unwrap();

    // The erasure commits with its outbox row and its job; the job then fails.
    world.store.fail_deletes(true);
    let receipt = erase(&world, world.eu, first.id, t0).await;
    assert_eq!(enqueued(&pool, receipt.request_id).await, 1);
    let payload = task_inputs(&pool).await;
    assert_eq!(
        payload[0]["step_input"],
        serde_json::json!({
            "organization_id": world.org.as_uuid(),
            "erasure_request_id": receipt.request_id,
        }),
        "the payload holds IDs only"
    );
    job.worker().process_next_task().await.unwrap();
    assert_eq!(outbox(&pool).await, 1);
    assert!(world.stored_bytes_contain("outboxfirst"));

    // A later run, once the next attempt is due, deletes the object, then its row.
    world.store.fail_deletes(false);
    system_execute(
        &pool,
        "UPDATE object_deletions SET next_attempt_at = now() WHERE organization_id = $1",
        world.org.as_uuid(),
    )
    .await;
    assert_eq!(world.delete_objects(receipt.request_id).await, Ok(1));
    assert_eq!(outbox(&pool).await, 0);
    assert!(!world.stored_bytes_contain("outboxfirst"));
    assert_eq!(
        world.delete_objects(receipt.request_id).await,
        Ok(0),
        "nothing left"
    );

    // A job lost after the commit: the sweeper enqueues it again once the row is a day old.
    let receipt = erase(&world, world.eu, second.id, t0).await;
    sqlx::query("DELETE FROM underway.task WHERE task_queue_name = $1")
        .bind(DELETE_OBJECTS_JOB)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(outbox(&pool).await, 1);
    assert!(
        sweep::organizations_due(&pool, t0 + SignedDuration::from_hours(23))
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        sweep_at(&world, t0 + SignedDuration::from_hours(23))
            .await
            .deletions_enqueued,
        0
    );
    assert_eq!(
        sweep::organizations_due(&pool, t0 + SignedDuration::from_hours(25))
            .await
            .unwrap(),
        [world.org]
    );
    assert_eq!(
        sweep_at(&world, t0 + SignedDuration::from_hours(25))
            .await
            .deletions_enqueued,
        1
    );
    assert_eq!(enqueued(&pool, receipt.request_id).await, 1);
    job.worker().process_next_task().await.unwrap();
    assert_eq!(outbox(&pool).await, 0);
    assert!(!world.stored_bytes_contain("outboxsecond"));
    assert!(
        world
            .store
            .head(&candidate_file_key(world.org.as_uuid(), second.id))
            .await
            .is_err()
    );
}

async fn outbox(pool: &PgPool) -> usize {
    testing::snapshot(pool, "object_deletions").await.len()
}

async fn task_inputs(pool: &PgPool) -> Vec<Value> {
    sqlx::query_scalar(
        "SELECT input FROM underway.task WHERE task_queue_name = $1 ORDER BY created_at",
    )
    .bind(DELETE_OBJECTS_JOB)
    .fetch_all(pool)
    .await
    .unwrap()
}

async fn enqueued(pool: &PgPool, request: Uuid) -> usize {
    task_inputs(pool)
        .await
        .iter()
        .filter(|input| input["step_input"]["erasure_request_id"] == serde_json::json!(request))
        .count()
}

/// AC 6: only organizations with due work are listed for a sweep job.
#[tokio::test]
async fn only_organizations_with_due_work_get_a_sweep() {
    let (_db, pool, root) = database().await;
    let t0 = start();
    let now = t0 + days(40);
    let far = t0 + days(3650);
    let idle = World::new(&pool, "idle", root.clone()).await;
    plain_candidate(&idle, idle.eu, t0, far).await;
    let withdrawn = plain_candidate(&idle, idle.eu, t0, far).await;
    grant(&idle, idle.eu, withdrawn, t0, t0 + days(30)).await;
    append_consent(
        &pool,
        idle.org,
        idle.eu,
        withdrawn,
        Purpose::TalentPool,
        ConsentAction::Withdrawn,
        1,
        None,
        t0 + days(1),
    )
    .await;
    let held = plain_candidate(&idle, idle.us, t0, far).await;
    erase(&idle, idle.us, held, t0 + days(30)).await;

    let retention = World::new(&pool, "retention", root.clone()).await;
    plain_candidate(&retention, retention.eu, t0, t0 + days(39)).await;
    let scheduled = World::new(&pool, "scheduled", root.clone()).await;
    let id = plain_candidate(&scheduled, scheduled.us, t0 - days(360), far).await;
    erase(&scheduled, scheduled.us, id, t0).await;
    let expiring = World::new(&pool, "expiring", root.clone()).await;
    let id = plain_candidate(&expiring, expiring.eu, t0, far).await;
    grant(&expiring, expiring.eu, id, t0, t0 + days(30)).await;

    let mut expected = vec![retention.org, scheduled.org, expiring.org];
    expected.sort();
    assert_eq!(
        sweep::organizations_due(&pool, now).await.unwrap(),
        expected
    );
    assert_eq!(sweep_at(&idle, now).await, SweepReport::default());
    for world in [&retention, &scheduled, &expiring] {
        assert_ne!(sweep_at(world, now).await, SweepReport::default());
    }
    assert!(
        sweep::organizations_due(&pool, now)
            .await
            .unwrap()
            .is_empty()
    );
}

/// AC 6: two sweeps at once, a sweep that crashes in the middle of its first batch, and one that
/// crashes after its first batch committed, each followed by a second sweep, leave the result of
/// one clean sweep: each candidate anonymized once, with one request and one
/// `retention.anonymized`, without skipping or repeating work.
#[tokio::test]
async fn concurrent_and_crashed_sweeps_leave_the_result_of_one_clean_sweep() {
    let (_db, pool, root) = database().await;
    let t0 = start();
    let now = t0 + days(20);
    // Many candidates whose retention ended.
    const DUE: usize = 130;
    let mut worlds = Vec::new();
    for slug in ["clean", "concurrent", "crashed", "crashed-late"] {
        let world = World::new(&pool, slug, root.clone()).await;
        let mut ids = Vec::new();
        for _ in 0..DUE {
            ids.push(plain_candidate(&world, world.eu, t0, t0 + days(10)).await);
        }
        ids.sort();
        worlds.push((world, ids));
    }

    let (clean, _) = &worlds[0];
    assert_eq!(sweep_at(clean, now).await.retention_anonymized, DUE as u64);

    let (concurrent, _) = &worlds[1];
    let (a, b) = tokio::join!(
        sweep::sweep_organization(&concurrent.erasure, concurrent.org, now),
        sweep::sweep_organization(&concurrent.erasure, concurrent.org, now),
    );
    assert_eq!(
        a.unwrap().retention_anonymized + b.unwrap().retention_anonymized,
        DUE as u64
    );

    let (crashed, ids) = &worlds[2];
    crashed.failing.fail_for(ids[50]);
    let report = sweep::sweep_organization(&crashed.erasure, crashed.org, now)
        .await
        .unwrap();
    assert_eq!(
        (report.retention_anonymized, report.skipped_candidates),
        (DUE as u64 - 1, 1),
        "the failed erasure rolled back, and the sweep went on without the failing candidate"
    );
    for (index, id) in ids.iter().enumerate() {
        assert_eq!(
            anonymized_at(crashed, crashed.eu, *id).await.is_some(),
            index != 50,
            "only the failing candidate stays due (candidate {index})"
        );
    }
    crashed.failing.disarm();
    assert_eq!(sweep_at(crashed, now).await.retention_anonymized, 1);

    // Candidates run in ID order: the 121st fails after the 120 before it committed.
    let (late, ids) = &worlds[3];
    late.failing.fail_for(ids[120]);
    let report = sweep::sweep_organization(&late.erasure, late.org, now)
        .await
        .unwrap();
    assert_eq!(
        (report.retention_anonymized, report.skipped_candidates),
        (DUE as u64 - 1, 1)
    );
    late.failing.disarm();
    assert_eq!(sweep_at(late, now).await.retention_anonymized, 1);

    for (world, ids) in &worlds {
        for id in ids {
            assert_eq!(anonymized_at(world, world.eu, *id).await, Some(now));
            assert_eq!(
                erasure_support::rows_about(&pool, "privacy_requests", id.as_uuid())
                    .await
                    .len(),
                1
            );
            assert_eq!(audit_count(&pool, "retention.anonymized", *id).await, 1);
        }
        assert_eq!(sweep_at(world, now).await, SweepReport::default());
    }
}

/// AC 5: the number of candidates per business unit and per creation month is the same before
/// and after erasures, by staff, by the candidate, and by the sweeper.
#[tokio::test]
async fn funnel_counts_survive_every_kind_of_erasure() {
    let (_db, pool, root) = database().await;
    let world = World::new(&pool, "funnel", root).await;
    let months: [Timestamp; 3] = [
        "2026-09-15T10:00:00Z".parse().unwrap(),
        "2026-10-15T10:00:00Z".parse().unwrap(),
        "2026-11-15T10:00:00Z".parse().unwrap(),
    ];
    let mut candidates = Vec::new();
    for (index, at) in months.iter().enumerate() {
        for unit in [world.eu, world.us] {
            for n in 0..=index {
                let seeded = world
                    .seed(
                        unit,
                        &format!("funnel{index}x{n}{}", Uuid::new_v4().simple()),
                        5_000_000_000 + (index * 10 + n) as u64,
                        *at,
                    )
                    .await;
                candidates.push(seeded);
            }
        }
    }
    let before = funnel(&pool).await;
    assert_eq!(before.values().sum::<i64>(), candidates.len() as i64);

    let now = start();
    for (index, candidate) in candidates.iter().enumerate() {
        let requester = match index % 3 {
            0 => Requester::Staff(world.owner),
            1 => Requester::Candidate {
                session_id: candidate.session,
                evidence_message_id: "sign-in@ats.veytor.test".to_owned(),
            },
            _ => continue,
        };
        let mut tx = testing::tenant_tx(&pool, world.org).await;
        world
            .erasure
            .erase(
                &mut tx,
                &CandidateRef {
                    business_unit_id: candidate.unit,
                    candidate_id: candidate.id,
                    at: now,
                },
                requester,
                None,
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
    // The rest end their retention; the US holds end too.
    sweep_at(&world, now + days(800)).await;
    let mut erased = 0;
    for candidate in &candidates {
        erased += usize::from(
            anonymized_at(&world, candidate.unit, candidate.id)
                .await
                .is_some(),
        );
    }
    assert_eq!(erased, candidates.len());
    assert_eq!(funnel(&pool).await, before);
}

/// Candidates per business unit and creation month, read in system scope.
async fn funnel(pool: &PgPool) -> BTreeMap<(Uuid, String), i64> {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    let rows: Vec<(Uuid, String, i64)> = sqlx::query_as(
        "SELECT business_unit_id, to_char(created_at AT TIME ZONE 'UTC', 'YYYY-MM'), count(*)
         FROM candidates GROUP BY 1, 2",
    )
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    rows.into_iter()
        .map(|(unit, month, count)| ((unit, month), count))
        .collect()
}

/// One candidate whose erasure always fails must not stop the sweep: the batch rolls back, the
/// other candidate is erased, the failing one is counted as skipped and stays due for the next
/// run.
#[tokio::test]
async fn a_candidate_whose_erasure_always_fails_is_skipped_and_the_rest_are_erased() {
    let (_db, pool, root) = database().await;
    let world = World::new(&pool, "failing", root).await;
    let t0 = start();
    let ended = t0 + days(10);
    let failing = plain_candidate(&world, world.eu, t0, ended).await;
    let healthy = plain_candidate(&world, world.eu, t0, ended).await;
    sqlx::raw_sql(&format!(
        "CREATE FUNCTION refuse_erasure() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             IF NEW.id = '{failing}' AND NEW.anonymized_at IS NOT NULL THEN
                 RAISE EXCEPTION 'erasure refused';
             END IF;
             RETURN NEW;
         END;
         $$;
         CREATE TRIGGER refuse_erasure BEFORE UPDATE ON candidates
             FOR EACH ROW EXECUTE FUNCTION refuse_erasure();"
    ))
    .execute(&pool)
    .await
    .unwrap();

    let report = sweep_at(&world, t0 + days(11)).await;
    assert_eq!(
        (report.retention_anonymized, report.skipped_candidates),
        (1, 1)
    );
    assert!(anonymized_at(&world, world.eu, healthy).await.is_some());
    assert!(anonymized_at(&world, world.eu, failing).await.is_none());

    // The next run tries the failing candidate again: it is still due.
    let report = sweep_at(&world, t0 + days(12)).await;
    assert_eq!(
        (report.retention_anonymized, report.skipped_candidates),
        (0, 1)
    );
}

async fn change_fixture(world: &World, sql: &str, id: Uuid) {
    let mut tx = world.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(world.org.as_uuid().to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    let result = sqlx::query(sql)
        .bind(world.org.as_uuid())
        .bind(id)
        .execute(&mut *tx)
        .await
        .unwrap();
    assert_eq!(result.rows_affected(), 1);
    tx.commit().await.unwrap();
}

async fn later_activity(world: &World, id: CandidateId) {
    change_fixture(
        world,
        "UPDATE candidates SET last_activity_at = last_activity_at + interval '10 days'
        WHERE organization_id=$1 AND id=$2",
        id.as_uuid(),
    )
    .await;
}

async fn scheduled_request(
    world: &World,
    unit: BusinessUnitId,
    id: CandidateId,
    request: Uuid,
) -> ats_core::privacy::requests::PrivacyRequest {
    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    let stored = repo::privacy_requests::find(&mut tx, unit, request, Some(id))
        .await
        .unwrap()
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        stored.status,
        ats_core::privacy::requests::RequestStatus::Scheduled
    );
    stored
}

#[tokio::test]
async fn later_activity_defers_a_due_erasure_once() {
    let (_db, pool, root) = database().await;
    let world = World::new(&pool, "later", root).await;
    let t = start();
    let id = plain_candidate(&world, world.us, t, t + days(800)).await;
    let first = erase(&world, world.us, id, t).await;
    assert_eq!(first.execute_after, Some(t + days(365)));
    later_activity(&world, id).await;
    let due = t + days(365);
    assert_eq!(sweep_at(&world, due).await.scheduled_erasures, 0);
    assert_eq!(anonymized_at(&world, world.us, id).await, None);
    let moved = scheduled_request(&world, world.us, id, first.request_id).await;
    assert_eq!(moved.execute_after, Some(t + days(375)));
    assert_eq!(sweep_at(&world, due).await.scheduled_erasures, 0);
    assert_eq!(audit_count(&pool, "erasure.scheduled", id).await, 2);
    assert_eq!(sweep_at(&world, t + days(375)).await.scheduled_erasures, 1);
    assert!(anonymized_at(&world, world.us, id).await.is_some());
}

#[tokio::test]
async fn country_alone_can_extend_a_hold_for_either_the_unit_or_the_candidate() {
    let (_db, pool, root) = database().await;
    for unit_moves in [true, false] {
        let mut world = World::new(
            &pool,
            if unit_moves {
                "unit-change"
            } else {
                "residence-change"
            },
            root.clone(),
        )
        .await;
        // The shipped packs have only one positive hold. Give DE a shorter one.
        world.erasure = world.erasure.with_test_profiles(|country| {
            let mut profile =
                ats_core::country_packs::CountryPackRegistry::privacy_profile(country);
            if country.as_str() == "DE" {
                profile.legal_hold_days = 30;
            }
            profile
        });
        let t = start();
        let id = plain_candidate(&world, world.eu, t, t + days(800)).await;
        let first = erase(&world, world.eu, id, t).await;
        assert_eq!(first.execute_after, Some(t + days(30)));
        if unit_moves {
            change_fixture(
                &world,
                "UPDATE business_units SET country_code='US' WHERE organization_id=$1 AND id=$2",
                world.eu.as_uuid(),
            )
            .await;
        } else {
            change_fixture(
                &world,
                "UPDATE candidates SET country_code='US' WHERE organization_id=$1 AND id=$2",
                id.as_uuid(),
            )
            .await;
        }
        let due = t + days(30);
        assert_eq!(sweep_at(&world, due).await.scheduled_erasures, 0);
        let receipt = scheduled_request(&world, world.eu, id, first.request_id).await;
        assert_eq!(receipt.execute_after, Some(t + days(365)));
        assert_eq!(sweep_at(&world, t + days(365)).await.scheduled_erasures, 1);
    }
}

#[tokio::test]
async fn removing_the_hold_never_advances_erasure_and_a_locked_row_waits_for_the_next_run() {
    let (_db, pool, root) = database().await;
    let world = World::new(&pool, "removed", root).await;
    let t = start();
    let id = plain_candidate(&world, world.us, t, t + days(800)).await;
    let due = t + days(365);
    assert_eq!(
        erase(&world, world.us, id, t).await.execute_after,
        Some(due)
    );
    later_activity(&world, id).await;
    change_fixture(
        &world,
        "UPDATE business_units SET country_code='DE' WHERE organization_id=$1 AND id=$2",
        world.us.as_uuid(),
    )
    .await;
    let early = due - SignedDuration::from_hours(7);
    assert_eq!(sweep_at(&world, early).await.scheduled_erasures, 0);
    assert_eq!(
        erase(&world, world.us, id, early).await.execute_after,
        Some(due)
    );
    let mut lock = testing::tenant_tx(&pool, world.org).await;
    repo::candidates::get_for_update(&mut lock, world.us, id)
        .await
        .unwrap()
        .unwrap();
    let skipped = tokio::time::timeout(std::time::Duration::from_secs(10), sweep_at(&world, due))
        .await
        .unwrap();
    assert_eq!(skipped.scheduled_erasures, 0);
    lock.commit().await.unwrap();
    assert_eq!(sweep_at(&world, due).await.scheduled_erasures, 1);
    assert_eq!(anonymized_at(&world, world.us, id).await, Some(due));
}

#[tokio::test]
async fn a_sweep_racing_a_staff_retry_commits_one_move_and_its_audit_trail() {
    let (_db, pool, root) = database().await;
    let world = World::new(&pool, "due-race", root).await;
    let t = start();
    let id = plain_candidate(&world, world.us, t, t + days(800)).await;
    let first = erase(&world, world.us, id, t).await;
    later_activity(&world, id).await;
    let due = t + days(365);
    let (report, retry) = tokio::join!(sweep_at(&world, due), erase(&world, world.us, id, due));
    assert_eq!(report.scheduled_erasures, 0);
    assert_eq!(retry.status, ErasureStatus::Scheduled);
    assert_eq!(retry.request_id, first.request_id);
    assert_eq!(retry.execute_after, Some(t + days(375)));
    let moves: Vec<Value> = testing::snapshot(&pool, "audit_logs")
        .await
        .into_iter()
        .map(|row| serde_json::from_str::<Value>(&row).unwrap())
        .filter(|row| {
            row["action"] == "erasure.scheduled"
                && !row["details"]["previous_execute_after"].is_null()
        })
        .collect();
    assert_eq!(moves.len(), 1);
    assert_eq!(
        moves[0]["details"],
        serde_json::json!({"request_id":first.request_id,"previous_execute_after":due.to_string(),"execute_after":(t+days(375)).to_string()})
    );
    assert_eq!(audit_count(&pool, "erasure.scheduled", id).await, 2);
}

/// Records the order in which the sweep writes to each candidate, and pauses the write for
/// `pause` until the advisory lock is free. `event` names the trigger's event and `id` the
/// column of the written row that holds the candidate's ID.
async fn record_sweep_order(pool: &PgPool, event: &str, id: &str, pause: CandidateId) {
    sqlx::raw_sql(&format!(
        "CREATE TABLE sweep_order (position serial PRIMARY KEY, candidate uuid NOT NULL);
         CREATE FUNCTION record_sweep_order() RETURNS trigger LANGUAGE plpgsql
             SECURITY DEFINER AS $$
         BEGIN
             IF NEW.{id} = '{pause}' THEN
                 PERFORM pg_advisory_xact_lock(1);
             END IF;
             INSERT INTO sweep_order (candidate) VALUES (NEW.{id});
             RETURN NEW;
         END;
         $$;
         CREATE TRIGGER record_sweep_order {event}
             FOR EACH ROW EXECUTE FUNCTION record_sweep_order();",
        pause = pause.as_uuid()
    ))
    .execute(pool)
    .await
    .unwrap();
}

/// Sweeps at `now` while another transaction holds `held`'s row, and releases that row when the
/// sweep has passed it and is paused on a later candidate. Returns the report and the order of
/// the recorded writes.
async fn sweep_releasing_a_held_candidate(
    world: &World,
    held: CandidateId,
    now: Timestamp,
) -> (SweepReport, Vec<CandidateId>) {
    let mut holder = world.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(world.org.to_string())
        .execute(&mut *holder)
        .await
        .unwrap();
    sqlx::query("SELECT id FROM candidates WHERE organization_id = $1 AND id = $2 FOR UPDATE")
        .bind(world.org.as_uuid())
        .bind(held.as_uuid())
        .fetch_one(&mut *holder)
        .await
        .unwrap();
    let mut pause = world.pool.begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid() FROM pg_advisory_xact_lock(1)")
        .fetch_one(&mut *pause)
        .await
        .unwrap();

    let release = async {
        testing::until_someone_waits_on(&world.pool, pid).await;
        holder.rollback().await.unwrap();
        pause.commit().await.unwrap();
    };
    let (report, ()) = tokio::join!(sweep_at(world, now), release);

    let order: Vec<Uuid> =
        sqlx::query_scalar("SELECT candidate FROM sweep_order ORDER BY position")
            .fetch_all(&world.pool)
            .await
            .unwrap();
    (
        report,
        order.into_iter().map(CandidateId::from_uuid).collect(),
    )
}

/// `count` due candidates in the order the sweep selects them.
async fn due_candidates(world: &World, count: usize) -> Vec<CandidateId> {
    let t0 = start();
    let mut ids = Vec::with_capacity(count);
    for _ in 0..count {
        ids.push(plain_candidate(world, world.eu, t0, t0 + days(10)).await);
    }
    ids.sort_by_key(|id| id.as_uuid());
    ids
}

/// Each selection continues after the last candidate it took, so a run does not read the
/// finished ones again. A candidate held when its turn came is erased by the next pass of the
/// same run.
#[tokio::test]
async fn an_erasure_selection_continues_after_the_last_candidate_and_returns_to_a_held_one() {
    let (_db, pool, root) = database().await;
    let world = World::new(&pool, "held-erasure", root).await;
    let ids = due_candidates(&world, 3).await;
    record_sweep_order(
        &pool,
        "BEFORE UPDATE OF anonymized_at ON candidates",
        "id",
        ids[1],
    )
    .await;

    let (report, order) =
        sweep_releasing_a_held_candidate(&world, ids[0], start() + days(11)).await;

    assert_eq!(order, [ids[1], ids[2], ids[0]]);
    assert_eq!(
        (report.retention_anonymized, report.skipped_candidates),
        (3, 0)
    );
}

/// The same for consent expiry, whose selections take [`sweep::BATCH_SIZE`] candidates.
#[tokio::test]
async fn an_expiry_selection_continues_after_the_last_batch_and_returns_to_a_held_candidate() {
    let (_db, pool, root) = database().await;
    let world = World::new(&pool, "held-expiry", root).await;
    let t0 = start();
    let far = t0 + days(3650);
    let batch = usize::try_from(sweep::BATCH_SIZE).unwrap();
    // The held candidate, one full batch, and one for the batch after it.
    let mut ids = Vec::with_capacity(batch + 2);
    for _ in 0..batch + 2 {
        ids.push(plain_candidate(&world, world.eu, t0, far).await);
    }
    ids.sort_by_key(|id| id.as_uuid());
    for id in &ids {
        grant(&world, world.eu, *id, t0, t0 + days(30)).await;
    }
    record_sweep_order(
        &pool,
        "BEFORE INSERT ON privacy_consents",
        "candidate_id",
        ids[1],
    )
    .await;

    let (report, order) = sweep_releasing_a_held_candidate(&world, ids[0], t0 + days(31)).await;

    let mut expected = ids[1..].to_vec();
    expected.push(ids[0]);
    assert_eq!(order, expected);
    assert_eq!(report.expired_grants, (batch + 2) as u64);
}
