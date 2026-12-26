//! `candidates.search_key`, the stored folded copy of the name and the email (ADR 0008 section
//! 6). It is personal data: it follows its source on every write, and erasure and retention
//! empty it in the statement that clears the two.

mod erasure_support;

use std::borrow::Cow;
use std::sync::Arc;

use ats_core::candidates::{CandidateDraft, ValidCandidate, ValidationContext, validate};
use ats_core::country_packs::CountryCode;
use ats_core::db::{self, MIGRATOR};
use ats_core::ids::{CandidateId, OrganizationId, UserId};
use ats_core::privacy::erasure::Requester;
use ats_core::privacy::registry::CandidateRef;
use ats_core::privacy::sweep;
use ats_core::repo;
use ats_core::repo::candidates::CreatedBy;
use ats_core::testing::{self, TestDatabase};
use erasure_support::{World, dump_database, system_execute};
use jiff::{SignedDuration, Timestamp};
use proptest::prelude::*;
use proptest::test_runner::{Config, TestRunner};
use sqlx::PgPool;
use sqlx::migrate::Migrator;

const KEY_MIGRATION: i64 = 20_261_231_000_800;
/// The rows whose stored key is not the fold of their name and email.
const STALE: &str = "SELECT count(*) FROM candidates WHERE search_key IS DISTINCT FROM
     public.talvoro_candidate_search_key(full_name, email)";

fn at() -> Timestamp {
    "2026-12-01T10:00:00Z".parse().unwrap()
}

async fn migrated() -> (TestDatabase, PgPool) {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    (database, pool)
}

async fn count(pool: &PgPool, sql: &str) -> i64 {
    testing::system_scalar(pool, &format!("SELECT ({sql})::text"))
        .await
        .unwrap()
        .parse()
        .unwrap()
}

fn valid(org: OrganizationId, name: &str, email: &str) -> ValidCandidate {
    validate(
        CandidateDraft {
            full_name: name.to_owned(),
            email: Some(email.to_owned()),
            phone: None,
            phone_country_code: None,
            tax_id: None,
            linkedin_url: None,
            postal_code: None,
            country_code: None,
            locale: None,
        },
        &ValidationContext {
            organization: org,
            unit_country: CountryCode::parse("DE").unwrap(),
            keys: &testing::digest_keys(),
        },
    )
    .unwrap()
}

/// Staff intake, the production function.
async fn create(world: &World, name: &str, email: &str) -> CandidateId {
    let id = CandidateId::new();
    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    repo::candidates::create(
        &mut tx,
        &testing::digest_keys(),
        world.eu,
        id,
        &valid(world.org, name, email),
        CreatedBy::User(world.owner),
        at(),
        at() + SignedDuration::from_hours(24 * 365 * 20),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    id
}

async fn edit(world: &World, id: CandidateId, name: &str, email: &str) {
    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    repo::candidates::update(
        &mut tx,
        &testing::digest_keys(),
        world.eu,
        id,
        &valid(world.org, name, email),
        at(),
        at() + SignedDuration::from_hours(24 * 365 * 20),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
}

async fn erase(world: &World, id: CandidateId) {
    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    world
        .erasure
        .erase(
            &mut tx,
            &CandidateRef {
                business_unit_id: world.eu,
                candidate_id: id,
                at: at(),
            },
            Requester::Staff(world.owner),
            None,
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

/// Ends the candidate's retention and runs the sweeper.
async fn expire(world: &World, id: CandidateId) {
    system_execute(
        &world.pool,
        "UPDATE candidates SET retention_until = '2026-12-02T00:00:00Z' WHERE id = $1",
        id.as_uuid(),
    )
    .await;
    sweep::sweep_organization(
        &world.erasure,
        world.org,
        at() + SignedDuration::from_hours(72),
    )
    .await
    .unwrap();
}

async fn key_of(pool: &PgPool, id: CandidateId) -> String {
    testing::system_scalar(
        pool,
        &format!(
            "SELECT search_key FROM candidates WHERE id = '{}'",
            id.as_uuid()
        ),
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn the_migration_fills_the_rows_that_existed_before_it() {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    let previous = Migrator {
        migrations: Cow::Owned(
            MIGRATOR
                .iter()
                .filter(|migration| migration.version < KEY_MIGRATION)
                .cloned()
                .collect(),
        ),
        ..Migrator::DEFAULT
    };
    previous.run(&pool).await.unwrap();
    for slug in ["first", "second"] {
        let (org, unit) = testing::create_organization(&pool, slug).await;
        testing::insert_candidate(
            &pool,
            org,
            unit,
            UserId::new(),
            "Jos\u{e9} \u{c5}ngstr\u{f6}m",
            &format!("jose@{slug}.example.test"),
            at(),
        )
        .await;
    }

    db::migrate(&pool).await.unwrap();

    assert_eq!(count(&pool, STALE).await, 0);
    assert_eq!(
        count(
            &pool,
            "SELECT count(*) FROM candidates WHERE search_key LIKE 'jose angstrom jose@%'"
        )
        .await,
        2
    );
}

#[tokio::test]
async fn a_direct_write_of_the_key_is_refused() {
    let (_database, pool) = migrated().await;
    let (org, unit) = testing::create_organization(&pool, "direct").await;
    let id = testing::insert_candidate(
        &pool,
        org,
        unit,
        UserId::new(),
        "Ana Lima",
        "ana@example.test",
        at(),
    )
    .await;
    let mut tx = testing::tenant_tx(&pool, org).await;
    let error = testing::try_execute(
        &mut tx,
        "UPDATE candidates SET search_key = 'x' WHERE organization_id = $1 AND id = $2",
        org.as_uuid(),
        id.as_uuid(),
    )
    .await
    .unwrap_err();
    assert!(error.contains("can only be updated to DEFAULT"), "{error}");
}

#[tokio::test]
async fn another_organization_reads_no_search_key() {
    let (_database, pool) = migrated().await;
    let (org, unit) = testing::create_organization(&pool, "mine").await;
    let (other, _) = testing::create_organization(&pool, "theirs").await;
    testing::insert_candidate(
        &pool,
        org,
        unit,
        UserId::new(),
        "Ana Lima",
        "ana@example.test",
        at(),
    )
    .await;
    for (organization, expected) in [(org, 1), (other, 0)] {
        let mut tx = testing::tenant_tx(&pool, organization).await;
        // The statement asks for every row: the policy alone keeps it to the organization.
        let read = testing::try_execute(
            &mut tx,
            "SELECT 1 FROM candidates WHERE search_key LIKE '%lima%'
             AND (organization_id = $1 OR organization_id <> $2)",
            organization.as_uuid(),
            other.as_uuid(),
        )
        .await
        .unwrap();
        assert_eq!(read, expected);
    }
}

#[tokio::test]
async fn erasure_and_retention_leave_neither_the_values_nor_their_folded_forms() {
    let (_database, pool) = migrated().await;
    let root = Arc::new(tempfile::tempdir().unwrap());
    let world = World::new(&pool, "erased-key", root).await;
    let erased = create(
        &world,
        "Jos\u{e9} \u{c9}rasable",
        "erased.person@example.test",
    )
    .await;
    let expired = create(
        &world,
        "Zo\u{eb} \u{d8}xpired",
        "expired.person@example.test",
    )
    .await;
    assert_eq!(
        key_of(&pool, erased).await,
        "jose erasable erased.person@example.test"
    );

    erase(&world, erased).await;
    expire(&world, expired).await;

    for id in [erased, expired] {
        assert_eq!(key_of(&pool, id).await, " ");
    }
    let dump = dump_database(&pool).await.to_lowercase();
    for needle in [
        "jos\u{e9}",
        "jose",
        "rasable",
        "erased.person",
        "zo\u{eb}",
        "zoe ",
        "xpired",
        "expired.person",
    ] {
        assert!(!dump.contains(needle), "a table still holds {needle}");
    }
}

/// After a change of the folding rules, `SET EXPRESSION` recomputes every key
/// (`docs/deployment/database.md`).
#[tokio::test]
async fn set_expression_refolds_the_stored_keys() {
    let (_database, pool) = migrated().await;
    let (org, unit) = testing::create_organization(&pool, "refold").await;
    testing::insert_candidate(
        &pool,
        org,
        unit,
        UserId::new(),
        "Qarl Refold",
        "qarl@example.test",
        at(),
    )
    .await;
    let found = "SELECT count(*) FROM candidates WHERE search_key LIKE '%karl%'";
    sqlx::query(
        "CREATE OR REPLACE FUNCTION public.talvoro_candidate_search_key(full_name text, email text)
         RETURNS text LANGUAGE sql IMMUTABLE PARALLEL SAFE
         RETURN translate(public.talvoro_search_fold(coalesce($1, '') || ' ' || coalesce($2, '')),
                          'q', 'k')",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(count(&pool, found).await, 0);

    sqlx::query(
        "ALTER TABLE candidates ALTER COLUMN search_key
         SET EXPRESSION AS (public.talvoro_candidate_search_key(full_name, email))",
    )
    .execute(&pool)
    .await
    .unwrap();

    assert_eq!(count(&pool, found).await, 1);
}

#[derive(Debug, Clone)]
enum Step {
    Create(String),
    Edit(usize, String),
    Erase(usize),
    Expire(usize),
}

fn name() -> impl Strategy<Value = String> {
    "[A-Za-z\u{e9}\u{c9}\u{f6}\u{df}\u{141}%_\\\\][a-z\u{e3}\u{301} ]{1,12}[a-z]"
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        3 => name().prop_map(Step::Create),
        2 => (any::<usize>(), name()).prop_map(|(index, name)| Step::Edit(index, name)),
        1 => any::<usize>().prop_map(Step::Erase),
        1 => any::<usize>().prop_map(Step::Expire),
    ]
}

#[test]
fn the_stored_key_equals_its_source_after_every_write() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (_database, pool) = runtime.block_on(migrated());
    let root = Arc::new(tempfile::tempdir().unwrap());
    let case = std::sync::atomic::AtomicUsize::new(0);
    TestRunner::new(Config {
        cases: 12,
        failure_persistence: None,
        ..Config::default()
    })
    .run(&prop::collection::vec(step(), 1..12), |steps| {
        let case = case.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        runtime.block_on(async {
            let world = World::new(&pool, &format!("key-{case}"), root.clone()).await;
            // The candidates that are not anonymized, and so can still be written.
            let mut live: Vec<CandidateId> = Vec::new();
            for (number, step) in steps.into_iter().enumerate() {
                let email = format!("P{number}.{case}@Example.test");
                match step {
                    Step::Create(name) => live.push(create(&world, &name, &email).await),
                    Step::Edit(index, name) if !live.is_empty() => {
                        edit(&world, live[index % live.len()], &name, &email).await;
                    }
                    Step::Erase(index) if !live.is_empty() => {
                        erase(&world, live.remove(index % live.len())).await;
                    }
                    Step::Expire(index) if !live.is_empty() => {
                        expire(&world, live.remove(index % live.len())).await;
                    }
                    Step::Edit(..) | Step::Erase(_) | Step::Expire(_) => {}
                }
                prop_assert_eq!(count(&pool, STALE).await, 0);
            }
            Ok(())
        })
    })
    .unwrap();
}
