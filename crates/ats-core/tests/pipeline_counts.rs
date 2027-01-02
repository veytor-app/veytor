//! The board's stored stage counts (ADR 0008 §6, spec §7.9 rule 4) against PostgreSQL: every
//! path that writes, archives or erases applications, the fold, the backfill and the rebuild.
//! Every comparison is with a recount of `applications`.

use std::borrow::Cow;
use std::sync::Arc;

use ats_core::auth::OrgRole;
use ats_core::db::{self, MIGRATOR};
use ats_core::ids::{
    ApplicationId, BusinessUnitId, CandidateId, JobId, OrganizationId, PipelineStageId, UserId,
};
use ats_core::pipeline::applications::{self, Dispatch, Intake, Move, MoveItem};
use ats_core::pipeline::{counts, stages};
use ats_core::privacy::erasure::{Erasure, Requester};
use ats_core::privacy::registry::CandidateRef;
use ats_core::privacy::sweep;
use ats_core::repo::candidates::CreatedBy;
use ats_core::testing::{self, TestDatabase, pipeline::TestStageEntryQueue};
use jiff::Timestamp;
use proptest::prelude::*;
use proptest::test_runner::{Config, TestRunner};
use sqlx::PgPool;
use sqlx::migrate::Migrator;
use uuid::Uuid;

const COUNTS_MIGRATION: i64 = 20261230000400;
/// Adds columns to `jobs` that today's `move_stage` reads, so a schema that stops before the
/// counts migration needs it too.
const JOB_COLUMNS_MIGRATION: i64 = 20270102000600;
const REBUILD_MARKER: &str = "<!-- rebuild-stage-counts -->";

fn at() -> Timestamp {
    "2026-01-01T00:00:00Z".parse().unwrap()
}

fn later() -> Timestamp {
    "2028-01-01T00:00:00Z".parse().unwrap()
}

#[derive(Clone)]
struct World {
    pool: PgPool,
    org: OrganizationId,
    unit: BusinessUnitId,
    user: UserId,
    job: JobId,
    applied: PipelineStageId,
    interview: PipelineStageId,
    application: Uuid,
    candidate: CandidateId,
    queue: TestStageEntryQueue,
    _database: Arc<TestDatabase>,
}

async fn database() -> (Arc<TestDatabase>, PgPool) {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    (Arc::new(database), pool)
}

impl World {
    async fn new() -> Self {
        let (database, pool) = database().await;
        Self::organization(database, pool, "stage-counts").await
    }

    async fn organization(database: Arc<TestDatabase>, pool: PgPool, slug: &str) -> Self {
        let (org, unit) = testing::create_organization(&pool, slug).await;
        let user = testing::insert_user(
            &pool,
            org,
            &format!("owner@{slug}.example.test"),
            OrgRole::Owner,
            None,
        )
        .await;
        let candidate = testing::insert_candidate(
            &pool,
            org,
            unit,
            user,
            "Candidate",
            &format!("first@{slug}.example.test"),
            at(),
        )
        .await;
        let fixture =
            testing::pipeline::insert_application(&pool, org, unit, candidate, user, at()).await;
        testing::system_execute(
            &pool,
            &format!(
                "UPDATE jobs SET status = 'open', opened_at = now() WHERE id = '{}'",
                fixture.job_id
            ),
        )
        .await;
        let queue = testing::pipeline::stage_entry_queue(&pool).await;
        Self {
            pool,
            org,
            unit,
            user,
            job: JobId::from_uuid(fixture.job_id),
            applied: PipelineStageId::from_uuid(fixture.applied_stage_id),
            interview: PipelineStageId::from_uuid(fixture.interview_stage_id),
            application: fixture.application_id,
            candidate,
            queue,
            _database: database,
        }
    }

    /// Staff intake, the production function.
    async fn intake(&self) -> Uuid {
        let candidate = testing::insert_candidate(
            &self.pool,
            self.org,
            self.unit,
            self.user,
            "Another",
            &format!("{}@example.test", Uuid::new_v4().simple()),
            at(),
        )
        .await;
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        let application = applications::create(
            &mut tx,
            self.unit,
            Intake {
                job: self.job,
                candidate,
                created_by: CreatedBy::User(self.user),
                dispatch: Dispatch::Hold,
                source: "staff",
                referral_link: None,
                trace_id: None,
                at: at(),
            },
            &self.queue,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        application.as_uuid()
    }

    /// A single or bulk move, the production function.
    async fn move_applications(&self, items: &[(Uuid, PipelineStageId)], to: PipelineStageId) {
        let mut moves = Vec::with_capacity(items.len());
        for &(application, from_stage) in items {
            let revision = format!("SELECT revision FROM applications WHERE id = '{application}'");
            moves.push(MoveItem {
                application: ApplicationId::from_uuid(application),
                from_stage,
                expected_revision: number(&self.pool, &revision).await,
            });
        }
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        applications::move_stage(
            &mut tx,
            self.unit,
            Move {
                job: Some(self.job),
                to_stage: to,
                items: moves,
                moved_by: CreatedBy::User(self.user).into(),
                trace_id: None,
                at: at(),
                candidate_message_provenance: None,
            },
            &self.queue,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }

    /// The stored count of `stage`.
    async fn stored(&self, stage: PipelineStageId) -> i64 {
        number(
            &self.pool,
            &format!(
                "SELECT coalesce(sum(delta), 0)::bigint FROM pipeline_stage_count_entries
                 WHERE stage_id = '{}'",
                stage.as_uuid()
            ),
        )
        .await
    }

    async fn rows(&self) -> i64 {
        number(
            &self.pool,
            "SELECT count(*) FROM pipeline_stage_count_entries",
        )
        .await
    }
}

async fn number(pool: &PgPool, sql: &str) -> i64 {
    testing::system_scalar(pool, &format!("SELECT ({sql})::text"))
        .await
        .expect("a number")
        .parse()
        .expect("a whole number")
}

async fn assert_exact(pool: &PgPool) {
    assert_eq!(number(pool, counts::RECOUNT_DIFFERENCES).await, 0);
}

#[tokio::test]
async fn the_migration_backfills_two_organizations_under_forced_row_level_security() {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    let previous = Migrator {
        migrations: Cow::Owned(
            MIGRATOR
                .iter()
                .filter(|migration| migration.version < COUNTS_MIGRATION)
                .cloned()
                .collect(),
        ),
        ..Migrator::DEFAULT
    };
    previous.run(&pool).await.unwrap();
    for slug in ["first", "second"] {
        let (org, unit) = testing::create_organization(&pool, slug).await;
        let user = UserId::new();
        let candidate = testing::insert_candidate(
            &pool,
            org,
            unit,
            user,
            "Candidate",
            &format!("one@{slug}.example.test"),
            at(),
        )
        .await;
        let fixture =
            testing::pipeline::insert_application(&pool, org, unit, candidate, user, at()).await;
        let second = testing::insert_candidate(
            &pool,
            org,
            unit,
            user,
            "Candidate",
            &format!("two@{slug}.example.test"),
            at(),
        )
        .await;
        testing::system_execute(
            &pool,
            &format!(
                "INSERT INTO applications (id, organization_id, business_unit_id, job_id,
                     candidate_id, current_stage_id, stage_entered_at, source, created_by,
                     created_at, updated_at)
                 SELECT gen_random_uuid(), organization_id, business_unit_id, job_id, '{}',
                        '{}', stage_entered_at, source, created_by, created_at, updated_at
                 FROM applications WHERE id = '{}'",
                second.as_uuid(),
                fixture.interview_stage_id,
                fixture.application_id
            ),
        )
        .await;
    }
    let mut connection = pool.acquire().await.unwrap();
    let privileged: bool = sqlx::query_scalar(
        "SELECT rolsuper OR rolbypassrls FROM pg_roles WHERE rolname = current_user",
    )
    .fetch_one(&mut *connection)
    .await
    .unwrap();
    assert!(!privileged, "the migration owner is subject to forced RLS");
    MIGRATOR.run_direct(&mut *connection).await.unwrap();
    drop(connection);

    assert_exact(&pool).await;
    let folded = "SELECT count(*) FROM pipeline_stage_count_entries WHERE folded AND delta = 1";
    assert_eq!(number(&pool, folded).await, 4);
}

/// Where a role or database defaults to REPEATABLE READ, a move that commits while the
/// migration waits for its lock must still be in the backfill.
#[tokio::test]
async fn the_backfill_counts_a_move_committed_while_the_migration_waits() {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    let previous = Migrator {
        migrations: Cow::Owned(
            MIGRATOR
                .iter()
                .filter(|migration| {
                    migration.version < COUNTS_MIGRATION
                        || migration.version == JOB_COLUMNS_MIGRATION
                })
                .cloned()
                .collect(),
        ),
        ..Migrator::DEFAULT
    };
    previous.run(&pool).await.unwrap();
    underway::run_migrations(&pool).await.unwrap();
    let (org, unit) = testing::create_organization(&pool, "isolation").await;
    let user = UserId::new();
    let candidate = testing::insert_candidate(
        &pool,
        org,
        unit,
        user,
        "Candidate",
        "one@isolation.example.test",
        at(),
    )
    .await;
    let fixture =
        testing::pipeline::insert_application(&pool, org, unit, candidate, user, at()).await;

    let queue = testing::pipeline::stage_entry_queue(&pool).await;
    let mut moving = testing::tenant_tx(&pool, org).await;
    applications::move_stage(
        &mut moving,
        unit,
        Move {
            job: Some(JobId::from_uuid(fixture.job_id)),
            to_stage: PipelineStageId::from_uuid(fixture.interview_stage_id),
            items: vec![MoveItem {
                application: ApplicationId::from_uuid(fixture.application_id),
                from_stage: PipelineStageId::from_uuid(fixture.applied_stage_id),
                expected_revision: 0,
            }],
            moved_by: CreatedBy::User(user).into(),
            trace_id: None,
            at: at(),
            candidate_message_provenance: None,
        },
        &queue,
    )
    .await
    .unwrap();
    let mut connection = pool.acquire().await.unwrap();
    sqlx::query("SET default_transaction_isolation TO 'repeatable read'")
        .execute(&mut *connection)
        .await
        .unwrap();
    let migration = tokio::spawn(async move {
        MIGRATOR.run_direct(&mut *connection).await.unwrap();
        // The connection keeps the default it was given, so it does not return to the pool.
        drop(connection.detach());
    });
    let blocked = "SELECT count(*) FROM pg_locks
                   WHERE NOT granted AND relation = 'applications'::regclass";
    while number(&pool, blocked).await == 0 {
        assert!(!migration.is_finished(), "the migration did not wait");
        tokio::task::yield_now().await;
    }
    moving.commit().await.unwrap();
    migration.await.unwrap();

    assert_exact(&pool).await;
}

#[tokio::test]
async fn staff_intake_moves_bulk_moves_and_an_archive_keep_every_count_exact() {
    let world = World::new().await;
    assert_exact(&world.pool).await;

    let second = world.intake().await;
    assert_exact(&world.pool).await;
    assert_eq!(world.stored(world.applied).await, 2);

    world
        .move_applications(&[(world.application, world.applied)], world.interview)
        .await;
    assert_exact(&world.pool).await;
    assert_eq!(world.stored(world.interview).await, 1);

    let third = world.intake().await;
    let before = world.rows().await;
    world
        .move_applications(
            &[(second, world.applied), (third, world.applied)],
            world.interview,
        )
        .await;
    assert_exact(&world.pool).await;
    // The bulk move is one statement: one row for each of its two stages.
    assert_eq!(world.rows().await - before, 2);
    assert_eq!(world.stored(world.applied).await, 0);

    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    stages::archive(&mut tx, world.unit, world.job, world.applied, later())
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_exact(&world.pool).await;
}

#[tokio::test]
async fn candidate_erasure_keeps_every_count_exact() {
    let world = World::new().await;
    let erasure = Erasure::new(world.pool.clone(), testing::digest_keys());
    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    erasure
        .erase(
            &mut tx,
            &CandidateRef {
                business_unit_id: world.unit,
                candidate_id: world.candidate,
                at: later(),
            },
            Requester::Staff(world.user),
            None,
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_exact(&world.pool).await;
}

#[tokio::test]
async fn the_retention_sweep_keeps_every_count_exact() {
    let world = World::new().await;
    let erasure = Erasure::new(world.pool.clone(), testing::digest_keys());
    let report = sweep::sweep_organization(&erasure, world.org, later())
        .await
        .unwrap();
    let anonymized = number(
        &world.pool,
        "SELECT count(*) FROM candidates WHERE anonymized_at IS NOT NULL",
    )
    .await;
    assert_eq!(anonymized, 1, "{report:?}");
    assert_exact(&world.pool).await;
}

/// There is no import yet: one `INSERT … SELECT` of many rows stands for it. Deletes are
/// counted too, though no path deletes an application today.
#[tokio::test]
async fn a_multi_row_insert_and_a_delete_are_counted_and_an_unchanged_stage_writes_nothing() {
    let world = World::new().await;
    for _ in 0..3 {
        world.intake().await;
    }
    testing::system_execute(&world.pool, "DELETE FROM stage_automation_runs").await;
    let before = world.rows().await;
    testing::system_execute(
        &world.pool,
        "UPDATE applications SET updated_at = updated_at + interval '1 second'",
    )
    .await;
    assert_eq!(world.rows().await, before);

    // Copy the job's applications into a second job, in one statement.
    let copy = testing::pipeline::insert_job(&world.pool, world.org, world.unit).await;
    testing::system_execute(
        &world.pool,
        &format!(
            "WITH stage AS (
                 INSERT INTO pipeline_stages (id, organization_id, business_unit_id, job_id,
                     category, default_key, position, created_at, updated_at)
                 SELECT gen_random_uuid(), organization_id, business_unit_id, '{copy}',
                        category, default_key, position, created_at, updated_at
                 FROM pipeline_stages WHERE id = '{}'
                 RETURNING id
             )
             INSERT INTO applications (id, organization_id, business_unit_id, job_id,
                 candidate_id, current_stage_id, stage_entered_at, source, created_by,
                 created_at, updated_at)
             SELECT gen_random_uuid(), a.organization_id, a.business_unit_id, '{copy}',
                    a.candidate_id, stage.id, a.stage_entered_at, a.source, a.created_by,
                    a.created_at, a.updated_at
             FROM applications a, stage",
            world.applied.as_uuid()
        ),
    )
    .await;
    assert_eq!(world.rows().await, before + 1);
    assert_exact(&world.pool).await;

    testing::system_execute(
        &world.pool,
        &format!("DELETE FROM applications WHERE job_id = '{copy}'"),
    )
    .await;
    assert_exact(&world.pool).await;
}

#[tokio::test]
async fn a_fold_leaves_one_row_per_stage_and_none_for_a_stage_that_sums_to_zero() {
    let world = World::new().await;
    let second = world.intake().await;
    world
        .move_applications(&[(world.application, world.applied)], world.interview)
        .await;
    world
        .move_applications(&[(second, world.applied)], world.interview)
        .await;
    assert_eq!(counts::fold(&world.pool).await.unwrap(), 1);
    assert_exact(&world.pool).await;
    // The applied stage sums to zero and has no row; the interview stage has one.
    assert_eq!(world.rows().await, 1);
    assert_eq!(world.stored(world.interview).await, 2);
    // Nothing new: no job to fold.
    assert_eq!(counts::fold(&world.pool).await.unwrap(), 0);
}

#[tokio::test]
async fn two_folds_at_once_consume_each_row_once() {
    let world = World::new().await;
    world.intake().await;
    // The first fold stops before it commits, holding the rows it deleted.
    testing::system_execute(
        &world.pool,
        "CREATE FUNCTION stop_fold() RETURNS trigger LANGUAGE plpgsql AS
             $$ BEGIN PERFORM pg_advisory_xact_lock(42); RETURN NEW; END $$",
    )
    .await;
    testing::system_execute(
        &world.pool,
        "CREATE TRIGGER stop_fold BEFORE INSERT ON pipeline_stage_count_entries
             FOR EACH ROW WHEN (NEW.folded) EXECUTE FUNCTION stop_fold()",
    )
    .await;
    let mut holder = testing::tenant_tx(&world.pool, world.org).await;
    let holder_pid = testing::backend_pid(&mut holder).await;
    testing::execute_plain(&mut holder, "SELECT pg_advisory_xact_lock(42)").await;
    let pool = world.pool.clone();
    let mut first = tokio::spawn(async move { counts::fold(&pool).await });
    testing::until_waiters_on_or_done(&world.pool, holder_pid, 1, &mut first).await;

    // The second skips the held rows and ends while the first still waits.
    counts::fold(&world.pool).await.unwrap();
    assert!(!first.is_finished());
    assert_exact(&world.pool).await;

    drop(holder);
    first.await.unwrap().unwrap();
    assert_exact(&world.pool).await;
    assert_eq!(world.rows().await, 1);
}

#[tokio::test]
async fn a_fold_that_fails_changes_nothing() {
    let world = World::new().await;
    world.intake().await;
    testing::system_execute(
        &world.pool,
        "CREATE FUNCTION fail_fold() RETURNS trigger LANGUAGE plpgsql AS
             $$ BEGIN RAISE EXCEPTION 'injected'; END $$",
    )
    .await;
    testing::system_execute(
        &world.pool,
        "CREATE TRIGGER fail_fold BEFORE INSERT ON pipeline_stage_count_entries
             FOR EACH ROW WHEN (NEW.folded) EXECUTE FUNCTION fail_fold()",
    )
    .await;
    let before = world.rows().await;
    assert!(counts::fold(&world.pool).await.is_err());
    assert_eq!(world.rows().await, before);
    assert_exact(&world.pool).await;
}

/// The jobs are tried in the order of their waiting rows, so the two that cannot be folded come
/// before the one that can.
#[tokio::test]
async fn a_blocked_job_and_a_failing_job_do_not_stop_the_others() {
    let blocked = World::new().await;
    let database = blocked._database.clone();
    let failing = World::organization(database.clone(), blocked.pool.clone(), "failing").await;
    let healthy = World::organization(database, blocked.pool.clone(), "healthy").await;
    for _ in 0..2 {
        blocked.intake().await;
    }
    failing.intake().await;
    let pool = &blocked.pool;
    sqlx::raw_sql(&format!(
        "CREATE FUNCTION refuse_fold() RETURNS trigger LANGUAGE plpgsql AS
             $$ BEGIN RAISE EXCEPTION 'refused'; END $$;
         CREATE TRIGGER refuse_fold BEFORE INSERT ON pipeline_stage_count_entries
             FOR EACH ROW WHEN (NEW.folded AND NEW.job_id = '{}')
             EXECUTE FUNCTION refuse_fold();",
        failing.job.as_uuid()
    ))
    .execute(pool)
    .await
    .unwrap();
    // The fold's own row references the job, so it waits for this lock.
    let mut holder = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *holder)
        .await
        .unwrap();
    sqlx::query("SELECT 1 FROM jobs WHERE id = $1 FOR UPDATE")
        .bind(blocked.job.as_uuid())
        .execute(&mut *holder)
        .await
        .unwrap();

    // The bound only turns an unbounded wait into a failure.
    let run = tokio::time::timeout(std::time::Duration::from_secs(60), counts::fold(pool))
        .await
        .expect("the run waits for a lock only so long");
    assert!(run.is_err(), "{run:?}");

    let unfolded = |world: &World| {
        format!(
            "SELECT count(*) FROM pipeline_stage_count_entries WHERE NOT folded AND job_id = '{}'",
            world.job.as_uuid()
        )
    };
    assert_eq!(number(pool, &unfolded(&healthy)).await, 0);
    assert!(number(pool, &unfolded(&blocked)).await > 0);
    assert!(number(pool, &unfolded(&failing)).await > 0);
    holder.rollback().await.unwrap();
    assert_exact(pool).await;
}

#[tokio::test]
async fn another_organization_can_neither_read_nor_write_the_rows() {
    let world = World::new().await;
    let other = World::organization(
        world._database.clone(),
        world.pool.clone(),
        "stage-counts-other",
    )
    .await;
    let mine = world.org.as_uuid();
    let mut tx = world.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(other.org.as_uuid().to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    let seen: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pipeline_stage_count_entries WHERE organization_id = $1",
    )
    .bind(mine)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert_eq!(seen, 0);
    for sql in [
        "UPDATE pipeline_stage_count_entries SET delta = 9 WHERE organization_id = $1",
        "DELETE FROM pipeline_stage_count_entries WHERE organization_id = $1",
    ] {
        let changed = sqlx::query(sql).bind(mine).execute(&mut *tx).await.unwrap();
        assert_eq!(changed.rows_affected(), 0);
    }
    let refused = sqlx::query(
        "INSERT INTO pipeline_stage_count_entries
             (organization_id, business_unit_id, job_id, stage_id, delta)
         VALUES ($1, $2, $3, $4, 1)",
    )
    .bind(mine)
    .bind(world.unit.as_uuid())
    .bind(world.job.as_uuid())
    .bind(world.applied.as_uuid())
    .execute(&mut *tx)
    .await;
    assert_eq!(
        refused
            .unwrap_err()
            .as_database_error()
            .and_then(|error| error.code())
            .as_deref(),
        Some("42501")
    );
}

#[derive(Debug, Clone)]
enum Step {
    Intake,
    Move { pick: usize, to: usize },
    BulkMove { pick: usize, to: usize },
    Archive { stage: usize },
    Fold,
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        3 => Just(Step::Intake),
        4 => (any::<usize>(), 0..4usize).prop_map(|(pick, to)| Step::Move { pick, to }),
        2 => (any::<usize>(), 0..4usize).prop_map(|(pick, to)| Step::BulkMove { pick, to }),
        1 => (1..4usize).prop_map(|stage| Step::Archive { stage }),
        2 => Just(Step::Fold),
    ]
}

/// The stages of the job, the applied stage first.
async fn stage_ids(world: &World) -> Vec<PipelineStageId> {
    let ids = testing::system_scalar(
        &world.pool,
        &format!(
            "SELECT string_agg(id::text, ',' ORDER BY position) FROM pipeline_stages
             WHERE job_id = '{}' AND category = 'active'",
            world.job.as_uuid()
        ),
    )
    .await
    .expect("the job has stages");
    ids.split(',')
        .map(|id| PipelineStageId::from_uuid(id.parse().unwrap()))
        .collect()
}

async fn run_steps(world: &World, steps: Vec<Step>) {
    let stages_of_job = stage_ids(world).await;
    let mut held = vec![(world.application, world.applied)];
    let mut archived = vec![false; stages_of_job.len()];
    for step in steps {
        match step {
            Step::Intake => held.push((world.intake().await, stages_of_job[0])),
            Step::Move { pick, to } => {
                let slot = pick % held.len();
                if !archived[to] && held[slot].1 != stages_of_job[to] {
                    world
                        .move_applications(&[held[slot]], stages_of_job[to])
                        .await;
                    held[slot].1 = stages_of_job[to];
                }
            }
            Step::BulkMove { pick, to } => {
                let slots: Vec<usize> = (0..held.len())
                    .filter(|slot| (slot + pick) % 2 == 0)
                    .filter(|&slot| held[slot].1 != stages_of_job[to])
                    .collect();
                if !archived[to] && !slots.is_empty() {
                    let items: Vec<_> = slots.iter().map(|&slot| held[slot]).collect();
                    world.move_applications(&items, stages_of_job[to]).await;
                    for slot in slots {
                        held[slot].1 = stages_of_job[to];
                    }
                }
            }
            Step::Archive { stage } => {
                if !archived[stage] && held.iter().all(|(_, at)| *at != stages_of_job[stage]) {
                    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
                    stages::archive(
                        &mut tx,
                        world.unit,
                        world.job,
                        stages_of_job[stage],
                        later(),
                    )
                    .await
                    .unwrap();
                    tx.commit().await.unwrap();
                    archived[stage] = true;
                }
            }
            Step::Fold => {
                counts::fold(&world.pool).await.unwrap();
            }
        }
        assert_exact(&world.pool).await;
        for &stage in &stages_of_job {
            let recounted = held.iter().filter(|(_, at)| *at == stage).count();
            assert_eq!(world.stored(stage).await, i64::try_from(recounted).unwrap());
        }
    }
}

#[test]
fn stored_counts_equal_a_recount_after_every_step() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (database, pool) = runtime.block_on(database());
    let cases = std::cell::Cell::new(0);
    TestRunner::new(Config {
        cases: 8,
        max_shrink_iters: 32,
        ..Config::default()
    })
    .run(&proptest::collection::vec(step(), 1..25), |steps| {
        cases.set(cases.get() + 1);
        runtime.block_on(async {
            let slug = format!("steps-{}", cases.get());
            let world = World::organization(database.clone(), pool.clone(), &slug).await;
            run_steps(&world, steps).await;
        });
        Ok(())
    })
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reader_sees_exact_counts_beside_moves_and_two_folds() {
    let world = World::new().await;
    let mut applications = vec![world.application];
    for _ in 0..3 {
        applications.push(world.intake().await);
    }
    let movers: Vec<_> = applications
        .into_iter()
        .map(|application| {
            let world = world.clone();
            tokio::spawn(async move {
                for _ in 0..5 {
                    world
                        .move_applications(&[(application, world.applied)], world.interview)
                        .await;
                    world
                        .move_applications(&[(application, world.interview)], world.applied)
                        .await;
                }
            })
        })
        .collect();
    let folders: Vec<_> = (0..2)
        .map(|_| {
            let pool = world.pool.clone();
            tokio::spawn(async move {
                for _ in 0..20 {
                    counts::fold(&pool).await.unwrap();
                }
            })
        })
        .collect();
    loop {
        let done = movers.iter().all(|mover| mover.is_finished());
        let mut tx = world.pool.begin().await.unwrap();
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
            .execute(&mut *tx)
            .await
            .unwrap();
        // Two statements, one snapshot.
        let stored: i64 = sqlx::query_scalar(
            "SELECT coalesce(sum(delta), 0)::bigint FROM pipeline_stage_count_entries",
        )
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        let differences: i64 = sqlx::query_scalar(counts::RECOUNT_DIFFERENCES)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert_eq!((stored, differences), (4, 0));
        if done {
            break;
        }
    }
    for task in movers.into_iter().chain(folders) {
        task.await.unwrap();
    }
    assert_exact(&world.pool).await;
}

#[tokio::test]
async fn the_documented_rebuild_repairs_damaged_counts_in_two_organizations() {
    let world = World::new().await;
    let other = World::organization(
        world._database.clone(),
        world.pool.clone(),
        "stage-counts-other",
    )
    .await;
    testing::system_execute(
        &world.pool,
        &format!(
            "UPDATE pipeline_stage_count_entries SET delta = delta + 7
             WHERE organization_id = '{}'",
            world.org.as_uuid()
        ),
    )
    .await;
    testing::system_execute(
        &world.pool,
        &format!(
            "DELETE FROM pipeline_stage_count_entries WHERE organization_id = '{}'",
            other.org.as_uuid()
        ),
    )
    .await;
    assert_eq!(number(&world.pool, counts::RECOUNT_DIFFERENCES).await, 2);

    let guide = include_str!("../../../docs/deployment/database.md");
    let procedure = guide
        .split_once(REBUILD_MARKER)
        .and_then(|(_, rest)| rest.split_once("```sql\n"))
        .and_then(|(_, rest)| rest.split_once("```"))
        .map(|(sql, _)| sql)
        .expect("the guide holds the rebuild procedure");
    let mut connection = world.pool.acquire().await.unwrap();
    sqlx::raw_sql(procedure)
        .execute(&mut *connection)
        .await
        .unwrap();
    drop(connection);
    assert_exact(&world.pool).await;
}
