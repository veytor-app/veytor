//! Pipeline storage and upgrade contracts against PostgreSQL.

use std::borrow::Cow;

use ats_core::db::{self, MIGRATOR};
use ats_core::ids::{BusinessUnitId, OrganizationId};
use ats_core::testing::{self, TestDatabase};
use sqlx::PgPool;
use sqlx::migrate::Migrator;
use uuid::Uuid;

const PIPELINE_MIGRATION: i64 = 20261224000000;

async fn insert_job(pool: &PgPool, org: OrganizationId, unit: BusinessUnitId) -> Uuid {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(org.as_uuid().to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    let id = sqlx::query_scalar(
        "INSERT INTO jobs (id, organization_id, business_unit_id, title,
                           location_country_code, currency, created_by, created_at, updated_at)
         VALUES (gen_random_uuid(), $1, $2, 'Example job', 'US', 'USD',
                 jsonb_build_object('kind', 'user', 'id', gen_random_uuid()), now(), now())
         RETURNING id",
    )
    .bind(org.as_uuid())
    .bind(unit.as_uuid())
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    id
}

#[tokio::test]
async fn upgrade_backfills_jobs_without_leaking_system_access() {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    let previous = Migrator {
        migrations: Cow::Owned(
            MIGRATOR
                .iter()
                .filter(|migration| migration.version < PIPELINE_MIGRATION)
                .cloned()
                .collect(),
        ),
        ..Migrator::DEFAULT
    };
    previous.run(&pool).await.unwrap();
    let (first_org, first_unit) = testing::create_organization(&pool, "pipeline-first").await;
    let (second_org, second_unit) = testing::create_organization(&pool, "pipeline-second").await;
    let jobs = [
        (
            first_org,
            first_unit,
            insert_job(&pool, first_org, first_unit).await,
        ),
        (
            second_org,
            second_unit,
            insert_job(&pool, second_org, second_unit).await,
        ),
    ];

    let mut connection = pool.acquire().await.unwrap();
    let privileged: bool = sqlx::query_scalar(
        "SELECT rolsuper OR rolbypassrls FROM pg_roles WHERE rolname = current_user",
    )
    .fetch_one(&mut *connection)
    .await
    .unwrap();
    assert!(
        !privileged,
        "the migration owner must be subject to forced RLS"
    );
    MIGRATOR.run_direct(&mut *connection).await.unwrap();

    let without_scope: i64 = sqlx::query_scalar("SELECT count(*) FROM pipeline_stages")
        .fetch_one(&mut *connection)
        .await
        .unwrap();
    assert_eq!(without_scope, 0);

    let expected = [
        ("applied", "active", "C"),
        ("screening", "active", "O"),
        ("interview", "active", "b"),
        ("offer", "active", "n"),
        ("hired", "hired", "x"),
        ("rejected", "rejected", "y"),
    ];
    for (org, unit, job) in jobs {
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
            .bind(org.as_uuid().to_string())
            .execute(&mut *tx)
            .await
            .unwrap();
        let stages: Vec<(Uuid, Uuid, String, String, String, Option<String>)> = sqlx::query_as(
            "SELECT business_unit_id, job_id, default_key, category, position, name
             FROM pipeline_stages ORDER BY position",
        )
        .fetch_all(&mut *tx)
        .await
        .unwrap();
        assert_eq!(stages.len(), expected.len());
        for (stage, (key, category, position)) in stages.iter().zip(expected) {
            assert_eq!((&stage.0, &stage.1), (&unit.as_uuid(), &job));
            assert_eq!((&*stage.2, &*stage.3, &*stage.4), (key, category, position));
            assert_eq!(stage.5, None);
        }
    }
}
