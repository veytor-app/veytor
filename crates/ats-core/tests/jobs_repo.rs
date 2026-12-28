//! ATS-003 S1 AC 1 and AC 2 on a real PostgreSQL 17 database, as a role that cannot bypass
//! row-level security.
//!
//! - AC 2 (REL-01): every query of `repo::jobs` filters on both `organization_id` and
//!   `business_unit_id`. Proven through the repository API: each function runs in a tenant
//!   transaction where row-level security lets every row through, so only the queries' own
//!   filters keep other organizations and other units out. The test also checks it ran every
//!   query the module lists, so a new one cannot be added without being covered here.
//! - AC 1: the schema keeps a job's unit and an opening's job fixed, rejects a job or an opening
//!   whose unit or job belongs to another organization or unit, and has a `CHECK` constraint on
//!   every closed set and on the salary, status, and timestamp rules.

use ats_core::auth::OrgRole;
use ats_core::country_packs::{CountryCode, Currency};
use ats_core::db;
use ats_core::ids::{BusinessUnitId, JobId, JobOpeningId, OrganizationId, UserId};
use ats_core::jobs::drafts::{self, ContentInput, CriterionInput, ListCursor};
use ats_core::jobs::testing as jobs_testing;
use ats_core::jobs::{JobContent, JobStatus, OpeningStatus, SalaryPeriod};
use ats_core::repo;
use ats_core::repo::candidates::CreatedBy;
use ats_core::testing::{self, TestDatabase};
use jiff::Timestamp;
use sqlx::PgPool;

fn now() -> Timestamp {
    "2026-12-03T10:00:00Z".parse().unwrap()
}

fn later() -> Timestamp {
    "2026-12-04T08:30:00Z".parse().unwrap()
}

async fn migrated(test_db: &TestDatabase) -> PgPool {
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    let (superuser, bypass): (bool, bool) =
        sqlx::query_as("SELECT rolsuper, rolbypassrls FROM pg_roles WHERE rolname = current_user")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(
        !superuser && !bypass,
        "run as a role that cannot bypass RLS"
    );
    pool
}

fn content(title: &str) -> JobContent {
    let mut input = ContentInput::new(
        title.to_owned(),
        CountryCode::parse("BR").unwrap(),
        Currency::parse("BRL").unwrap(),
    );
    input.contract_type = Some("clt".to_owned());
    input.salary_min = Some(500_000);
    input.salary_max = Some(800_000);
    input.salary_period = Some(SalaryPeriod::Month);
    input.criteria = vec![CriterionInput {
        id: None,
        name: "Rust".to_owned(),
        description: "Production services.".to_owned(),
        weight: 100,
        must_have: true,
    }];
    drafts::validate(input).unwrap()
}

/// Every row of `table`, read in system scope.
async fn rows(pool: &PgPool, table: &str) -> Vec<String> {
    testing::snapshot(pool, table).await
}

struct World {
    a: OrganizationId,
    a1: BusinessUnitId,
    a2: BusinessUnitId,
    b: OrganizationId,
    b1: BusinessUnitId,
    a_user: UserId,
    /// A job in A's first unit, its sibling unit, and B's unit, each with one opening.
    in_a1: (JobId, JobOpeningId),
    in_a2: (JobId, JobOpeningId),
    in_b1: (JobId, JobOpeningId),
}

async fn world(pool: &PgPool) -> World {
    let (a, a1) = testing::create_organization(pool, "org-a").await;
    let a2 = testing::create_business_unit(pool, a, "second").await;
    let (b, b1) = testing::create_organization(pool, "org-b").await;
    let a_user = testing::insert_user(pool, a, "ana@example.com", OrgRole::Owner, None).await;
    let b_user = testing::insert_user(pool, b, "bo@example.com", OrgRole::Owner, None).await;
    let in_a1 = jobs_testing::insert_job(pool, a, a1, a_user, "In A1", now()).await;
    let in_a2 = jobs_testing::insert_job(pool, a, a2, a_user, "In A2", now()).await;
    let in_b1 = jobs_testing::insert_job(pool, b, b1, b_user, "In B1", now()).await;
    World {
        a,
        a1,
        a2,
        b,
        b1,
        a_user,
        in_a1,
        in_a2,
        in_b1,
    }
}

#[tokio::test]
async fn every_job_query_filters_on_the_organization_and_the_unit() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let w = world(&pool).await;
    let open = |organization: OrganizationId| {
        let pool = pool.clone();
        async move { testing::tenant_tx_without_row_level_security(&pool, organization).await }
    };

    // Row-level security really is open in this transaction.
    {
        let mut tx = open(w.a).await;
        assert_eq!(testing::count_rows(&mut tx, "jobs").await, 3);
        assert_eq!(testing::count_rows(&mut tx, "job_openings").await, 3);
        tx.commit().await.unwrap();
    }

    // get and get_for_update: only the named job of the named unit of the organization.
    let mut tx = open(w.a).await;
    for (unit, id, found) in [
        (w.a1, w.in_a1.0, true),
        (w.a1, w.in_a2.0, false),
        (w.a1, w.in_b1.0, false),
        (w.b1, w.in_b1.0, false),
        (w.a2, w.in_a1.0, false),
    ] {
        let got = repo::jobs::get(&mut tx, unit, id).await.unwrap();
        assert_eq!(got.map(|j| j.id), found.then_some(id), "get {unit} {id}");
        let locked = repo::jobs::get_for_update(&mut tx, unit, id).await.unwrap();
        assert_eq!(
            locked.map(|j| j.id),
            found.then_some(id),
            "lock {unit} {id}"
        );
        let many = repo::jobs::get_many(&mut tx, unit, &[id.as_uuid()])
            .await
            .unwrap();
        assert_eq!(
            many.first().map(|j| j.id),
            found.then_some(id),
            "get_many {unit} {id}"
        );
    }
    tx.commit().await.unwrap();

    // list and openings: the unit of the organization only.
    let mut tx = open(w.a).await;
    let listed: Vec<_> = repo::jobs::list(&mut tx, w.a1, None, None, 100)
        .await
        .unwrap()
        .into_iter()
        .map(|j| j.id)
        .collect();
    assert_eq!(listed, [w.in_a1.0]);
    assert!(
        repo::jobs::list(&mut tx, w.b1, None, None, 100)
            .await
            .unwrap()
            .is_empty()
    );
    let openings: Vec<_> = repo::jobs::openings(&mut tx, w.a1, &[w.in_a1.0, w.in_a2.0, w.in_b1.0])
        .await
        .unwrap()
        .into_iter()
        .map(|o| o.id)
        .collect();
    assert_eq!(openings, [w.in_a1.1]);
    assert!(
        repo::jobs::openings(&mut tx, w.b1, &[w.in_b1.0])
            .await
            .unwrap()
            .is_empty()
    );
    tx.commit().await.unwrap();

    // Writes addressed to another unit's or organization's job touch nothing.
    let before = (rows(&pool, "jobs").await, rows(&pool, "job_openings").await);
    let mut tx = open(w.a).await;
    for (unit, (job, opening)) in [(w.a1, w.in_a2), (w.a1, w.in_b1), (w.b1, w.in_b1)] {
        let taken = content("Taken over");
        assert!(
            repo::jobs::update_content(&mut tx, unit, job, &taken, later())
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            !repo::jobs::touch(&mut tx, unit, job, later())
                .await
                .unwrap()
        );
        assert!(
            !repo::jobs::set_opening_date(&mut tx, unit, job, opening, None)
                .await
                .unwrap()
        );
        assert_eq!(
            repo::jobs::remove_openings(&mut tx, unit, job, &[opening])
                .await
                .unwrap(),
            0
        );
    }
    tx.commit().await.unwrap();
    assert_eq!(
        (rows(&pool, "jobs").await, rows(&pool, "job_openings").await),
        before,
        "a write reached another unit's job"
    );

    // The same writes on the own job: content, date, a new opening, and a removal.
    let sibling = rows(&pool, "jobs")
        .await
        .into_iter()
        .find(|row| row.contains(&w.in_a2.0.to_string()))
        .unwrap();
    let mut tx = open(w.a).await;
    let job = w.in_a1.0;
    let renamed = content("Renamed");
    let updated = repo::jobs::update_content(&mut tx, w.a1, job, &renamed, later())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(updated.content, renamed);
    assert_eq!(updated.updated_at, later());
    assert_eq!(updated.created_at, now());
    let date = "2027-02-01".parse().unwrap();
    assert!(
        repo::jobs::set_opening_date(&mut tx, w.a1, job, w.in_a1.1, Some(date))
            .await
            .unwrap()
    );
    let added = JobOpeningId::new();
    repo::jobs::add_opening(&mut tx, w.a1, job, added, None, later())
        .await
        .unwrap();
    assert!(
        repo::jobs::touch(&mut tx, w.a1, job, later())
            .await
            .unwrap()
    );
    assert_eq!(
        repo::jobs::remove_openings(&mut tx, w.a1, job, &[w.in_a1.1])
            .await
            .unwrap(),
        1
    );
    let openings = repo::jobs::openings(&mut tx, w.a1, &[job]).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        openings.iter().map(|o| o.id).collect::<Vec<_>>(),
        [added],
        "the removed opening is gone"
    );
    assert_eq!(openings[0].status, OpeningStatus::Open);
    assert!(
        rows(&pool, "jobs").await.contains(&sibling),
        "the content write touched a sibling"
    );

    // create: always in the transaction's organization and the named unit, as a draft.
    let mut tx = open(w.a).await;
    let created = repo::jobs::create(
        &mut tx,
        w.a2,
        JobId::new(),
        &content("New"),
        CreatedBy::User(w.a_user),
        now(),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(created.business_unit_id, w.a2);
    assert_eq!(created.status, JobStatus::Draft);
    assert_eq!(created.created_by, CreatedBy::User(w.a_user));
    let row = rows(&pool, "jobs")
        .await
        .into_iter()
        .find(|row| row.contains(&created.id.to_string()))
        .unwrap();
    assert!(row.contains(&w.a.to_string()), "{row}");

    // A job that is not a draft keeps its content (the status condition is a backstop).
    jobs_testing::set_job_status(&pool, created.id, JobStatus::Open, later()).await;
    let mut tx = open(w.a).await;
    assert!(
        repo::jobs::update_content(&mut tx, w.a2, created.id, &content("Late"), later())
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        !repo::jobs::touch(&mut tx, w.a2, created.id, later())
            .await
            .unwrap()
    );
    // `valid_through` is the one change of an open job, and only through its own unit.
    let at = Some(later());
    assert!(
        repo::jobs::set_valid_through(&mut tx, w.a1, created.id, at, later())
            .await
            .unwrap()
            .is_none()
    );
    let extended = repo::jobs::set_valid_through(&mut tx, w.a2, created.id, at, later())
        .await
        .unwrap()
        .expect("the open job of the unit");
    assert_eq!(extended.content.valid_through, at);
    tx.commit().await.unwrap();

    // Every query of the module ran above.
    let ran = testing::recorded_queries();
    for query in repo::jobs::UNIT_QUERIES {
        assert!(ran.contains(query), "not exercised by this test:\n{query}");
    }
    let _ = w.b;
}

#[tokio::test]
async fn the_unit_and_the_job_are_fixed_and_closed_sets_are_checked() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let w = world(&pool).await;
    let attempt = |sql: &'static str, id: uuid::Uuid, other: uuid::Uuid| {
        let pool = pool.clone();
        async move {
            let mut tx = testing::tenant_tx_without_row_level_security(&pool, w.a).await;
            let result = testing::try_execute(&mut tx, sql, id, other).await;
            drop(tx);
            result
        }
    };
    let job = w.in_a1.0.as_uuid();
    let opening = w.in_a1.1.as_uuid();

    // Another unit of the same organization, or a unit of another organization.
    for (sql, id, other) in [
        (
            "UPDATE jobs SET business_unit_id = $2 WHERE id = $1",
            job,
            w.a2.as_uuid(),
        ),
        (
            "UPDATE jobs SET organization_id = $2 WHERE id = $1",
            job,
            w.b.as_uuid(),
        ),
        (
            "UPDATE job_openings SET job_id = $2 WHERE id = $1",
            opening,
            w.in_a2.0.as_uuid(),
        ),
        (
            "UPDATE job_openings SET business_unit_id = $2 WHERE id = $1",
            opening,
            w.a2.as_uuid(),
        ),
    ] {
        let err = attempt(sql, id, other).await.unwrap_err();
        assert!(err.starts_with("23000: "), "{sql}: {err}");
    }

    // A job whose unit belongs to another organization, and an opening of a job of another
    // unit, are rejected by the composite foreign keys.
    let err = attempt(
        "INSERT INTO jobs (id, organization_id, business_unit_id, title, location_country_code,
             currency, created_by, created_at, updated_at)
         VALUES ($1, (SELECT organization_id FROM business_units WHERE id <> $2 LIMIT 1), $2,
             'X', 'BR', 'BRL', '{\"kind\":\"user\",\"id\":\"x\"}', now(), now())",
        JobId::new().as_uuid(),
        w.b1.as_uuid(),
    )
    .await
    .unwrap_err();
    assert!(err.starts_with("23503: "), "{err}");
    let err = attempt(
        "INSERT INTO job_openings (id, organization_id, business_unit_id, job_id, created_at)
         SELECT $1, organization_id, business_unit_id, $2, now()
         FROM jobs WHERE business_unit_id <> (SELECT business_unit_id FROM jobs WHERE id = $2)
         LIMIT 1",
        JobOpeningId::new().as_uuid(),
        job,
    )
    .await
    .unwrap_err();
    assert!(err.starts_with("23503: "), "{err}");

    // Every closed set, the salary rules, and the status timestamps.
    for sql in [
        "UPDATE jobs SET status = 'archived' WHERE id = $1 AND $2::uuid IS NOT NULL",
        "UPDATE jobs SET language = 'fr-FR' WHERE id = $1 AND $2::uuid IS NOT NULL",
        "UPDATE jobs SET workplace_type = 'moon' WHERE id = $1 AND $2::uuid IS NOT NULL",
        "UPDATE jobs SET autopilot_mode = 'auto' WHERE id = $1 AND $2::uuid IS NOT NULL",
        "UPDATE jobs SET contract_type = 'Full Time' WHERE id = $1 AND $2::uuid IS NOT NULL",
        "UPDATE jobs SET location_country_code = 'br' WHERE id = $1 AND $2::uuid IS NOT NULL",
        "UPDATE jobs SET location_subdivision_code = 'ZZ-01' WHERE id = $1 AND $2::uuid IS NOT NULL",
        "UPDATE jobs SET location_city = ' x' WHERE id = $1 AND $2::uuid IS NOT NULL",
        "UPDATE jobs SET currency = 'brl' WHERE id = $1 AND $2::uuid IS NOT NULL",
        "UPDATE jobs SET title = '' WHERE id = $1 AND $2::uuid IS NOT NULL",
        "UPDATE jobs SET salary_min_cents = 1 WHERE id = $1 AND $2::uuid IS NOT NULL",
        "UPDATE jobs SET salary_min_cents = 2, salary_max_cents = 1, salary_period = 'year'
         WHERE id = $1 AND $2::uuid IS NOT NULL",
        "UPDATE jobs SET salary_min_cents = -1, salary_max_cents = 1, salary_period = 'year'
         WHERE id = $1 AND $2::uuid IS NOT NULL",
        "UPDATE jobs SET salary_min_cents = 1, salary_max_cents = 100000000001,
             salary_period = 'year' WHERE id = $1 AND $2::uuid IS NOT NULL",
        "UPDATE jobs SET salary_min_cents = 1, salary_max_cents = 2 WHERE id = $1 AND $2::uuid IS NOT NULL",
        "UPDATE jobs SET salary_min_cents = 1, salary_max_cents = 2, salary_period = 'decade'
         WHERE id = $1 AND $2::uuid IS NOT NULL",
        "UPDATE jobs SET status = 'filled' WHERE id = $1 AND $2::uuid IS NOT NULL",
        "UPDATE jobs SET status = 'closed' WHERE id = $1 AND $2::uuid IS NOT NULL",
        "UPDATE jobs SET status = 'open' WHERE id = $1 AND $2::uuid IS NOT NULL",
        "UPDATE jobs SET filled_at = now() WHERE id = $1 AND $2::uuid IS NOT NULL",
        "UPDATE jobs SET description = repeat('x', 20001) WHERE id = $1 AND $2::uuid IS NOT NULL",
        "UPDATE jobs SET requirements_json = '[]' WHERE id = $1 AND $2::uuid IS NOT NULL",
        "UPDATE jobs SET knockout_questions = '{}' WHERE id = $1 AND $2::uuid IS NOT NULL",
        "UPDATE jobs SET scorecard_template = '{\"attributes\": {}}'
         WHERE id = $1 AND $2::uuid IS NOT NULL",
        "UPDATE jobs SET created_by = '{\"kind\":\"robot\",\"id\":\"x\"}'
         WHERE id = $1 AND $2::uuid IS NOT NULL",
    ] {
        let err = attempt(sql, job, uuid::Uuid::nil()).await.expect_err(sql);
        assert!(err.starts_with("23514: "), "{sql}: {err}");
    }
    for sql in [
        "UPDATE job_openings SET status = 'paused' WHERE id = $1 AND $2::uuid IS NOT NULL",
        "UPDATE job_openings SET status = 'filled' WHERE id = $1 AND $2::uuid IS NOT NULL",
        "UPDATE job_openings SET status = 'cancelled' WHERE id = $1 AND $2::uuid IS NOT NULL",
        "UPDATE job_openings SET filled_at = now() WHERE id = $1 AND $2::uuid IS NOT NULL",
    ] {
        let err = attempt(sql, opening, uuid::Uuid::nil())
            .await
            .expect_err(sql);
        assert!(err.starts_with("23514: "), "{sql}: {err}");
    }
    // The same changes with their timestamps are valid.
    for (sql, id) in [
        (
            "UPDATE jobs SET salary_min_cents = 0, salary_max_cents = 100000000000,
                 salary_period = 'hour', location_subdivision_code = 'US-CO'
             WHERE id = $1 AND $2::uuid IS NOT NULL",
            job,
        ),
        (
            "UPDATE jobs SET status = 'filled', opened_at = now(), filled_at = now()
             WHERE id = $1 AND $2::uuid IS NOT NULL",
            job,
        ),
        (
            "UPDATE job_openings SET status = 'cancelled', cancelled_at = now()
             WHERE id = $1 AND $2::uuid IS NOT NULL",
            opening,
        ),
    ] {
        assert_eq!(attempt(sql, id, uuid::Uuid::nil()).await, Ok(1), "{sql}");
    }
}

#[tokio::test]
async fn pages_follow_each_other_and_filter_on_the_status() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let w = world(&pool).await;
    let mut ids = vec![w.in_a1.0];
    for n in 0..6 {
        let (id, _) =
            jobs_testing::insert_job(&pool, w.a, w.a1, w.a_user, &format!("J{n}"), now()).await;
        ids.push(id);
    }
    let (late, _) = jobs_testing::insert_job(&pool, w.a, w.a1, w.a_user, "Late", later()).await;
    jobs_testing::set_job_status(&pool, late, JobStatus::Closed, later()).await;

    let mut tx = testing::tenant_tx(&pool, w.a).await;
    let mut seen = Vec::new();
    let mut after: Option<ListCursor> = None;
    loop {
        let page = repo::jobs::list(&mut tx, w.a1, None, after, 3)
            .await
            .unwrap();
        if page.is_empty() {
            break;
        }
        after = page.last().map(|job| job.cursor());
        seen.extend(page.into_iter().map(|job| job.id));
    }
    assert_eq!(seen.len(), 8);
    assert_eq!(seen[0], late, "newest first");
    let unique: std::collections::BTreeSet<_> = seen.iter().collect();
    assert_eq!(unique.len(), 8, "no repeats");
    let closed = repo::jobs::list(&mut tx, w.a1, Some(JobStatus::Closed), None, 100)
        .await
        .unwrap();
    assert_eq!(closed.iter().map(|j| j.id).collect::<Vec<_>>(), [late]);
    assert_eq!(closed[0].closed_at, Some(later()));
    let drafts = repo::jobs::list(&mut tx, w.a1, Some(JobStatus::Draft), None, 100)
        .await
        .unwrap();
    assert_eq!(drafts.len(), 7);
    tx.commit().await.unwrap();
}

/// A target start date reads back as the date that was written whatever the session's
/// `DateStyle`: under `SQL, DMY` Postgres prints a date as `25/12/2026`, which is not ISO 8601.
#[tokio::test]
async fn target_start_dates_round_trip_under_a_non_iso_date_style() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let w = world(&pool).await;
    // The driver asks for `ISO, MDY` at startup, so the style is set after it connects.
    let dmy = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .after_connect(|conn, _| {
            Box::pin(async move {
                sqlx::query("SET DateStyle = 'SQL, DMY'")
                    .execute(conn)
                    .await
                    .map(|_| ())
            })
        })
        .connect_with(test_db.connect_options())
        .await
        .expect("connect with DateStyle SQL, DMY");
    let style: String = sqlx::query_scalar("SHOW DateStyle")
        .fetch_one(&dmy)
        .await
        .unwrap();
    assert_eq!(style, "SQL, DMY");

    let written = drafts::parse_date("2026-12-25").unwrap();
    let added = JobOpeningId::new();
    let mut tx = testing::tenant_tx(&dmy, w.a).await;
    repo::jobs::add_opening(&mut tx, w.a1, w.in_a1.0, added, Some(written), now())
        .await
        .unwrap();
    assert!(
        repo::jobs::set_opening_date(&mut tx, w.a1, w.in_a1.0, w.in_a1.1, Some(written))
            .await
            .unwrap()
    );
    let openings = repo::jobs::openings(&mut tx, w.a1, &[w.in_a1.0])
        .await
        .expect("read the openings back");
    tx.commit().await.unwrap();
    assert_eq!(openings.len(), 2);
    for opening in &openings {
        assert_eq!(opening.target_start_date, Some(written), "{:?}", opening.id);
    }
}
