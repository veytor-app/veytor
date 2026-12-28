//! Pipeline storage and upgrade contracts against PostgreSQL.

use std::borrow::Cow;

use ats_core::db::{self, MIGRATOR};
use ats_core::testing::{self, TestDatabase, pipeline::insert_job};
use sqlx::migrate::Migrator;
use uuid::Uuid;

const PIPELINE_MIGRATION: i64 = 20261224000000;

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

#[tokio::test]
async fn pipeline_rows_are_isolated_and_references_stay_inside_the_job() {
    use ats_core::ids::UserId;
    use ats_core::testing::pipeline::insert_application;

    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let (org, unit) = testing::create_organization(&pool, "pipeline-tenant").await;
    let (other_org, other_unit) = testing::create_organization(&pool, "other-tenant").await;
    let actor = UserId::new();
    let at = "2026-01-01T00:00:00Z".parse().unwrap();
    let candidate = testing::insert_candidate(
        &pool,
        org,
        unit,
        actor,
        "Example Candidate",
        "first@example.test",
        at,
    )
    .await;
    let other_candidate = testing::insert_candidate(
        &pool,
        other_org,
        other_unit,
        actor,
        "Other Candidate",
        "other@example.test",
        at,
    )
    .await;
    let first = insert_application(&pool, org, unit, candidate, actor, at).await;
    let second = insert_application(&pool, org, unit, candidate, actor, at).await;
    let other = insert_application(&pool, other_org, other_unit, other_candidate, actor, at).await;

    // Keep the connection in tenant scope and give every rejected operation a savepoint.
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(org.as_uuid().to_string())
        .execute(&mut *tx)
        .await
        .unwrap();

    for (table, id) in [
        ("pipeline_stages", other.applied_stage_id),
        ("applications", other.application_id),
        ("stage_transitions", other.transition_id),
    ] {
        let statement = format!("SELECT count(*) FROM {table} WHERE id = $1");
        let count: i64 = sqlx::query_scalar(&statement)
            .bind(id)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        assert_eq!(count, 0, "{table}");
    }
    let defaults: (bool, i16, i16) = sqlx::query_as(
        "SELECT automations_held, scorecards_requested, scorecards_submitted
         FROM applications WHERE organization_id = $1 AND id = $2",
    )
    .bind(org.as_uuid())
    .bind(first.application_id)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert_eq!(defaults, (false, 0, 0));

    use sqlx::Acquire as _;
    for (statement, value, row, expected) in [
        (
            "UPDATE applications SET current_stage_id = $1 WHERE id = $2",
            second.applied_stage_id,
            first.application_id,
            "23503",
        ),
        (
            "UPDATE applications SET candidate_id = $1 WHERE id = $2",
            other_candidate.as_uuid(),
            first.application_id,
            "23503",
        ),
        (
            "UPDATE applications SET organization_id = $1 WHERE id = $2",
            other_org.as_uuid(),
            first.application_id,
            "42501",
        ),
        (
            "UPDATE applications SET job_id = $1 WHERE id = $2",
            second.job_id,
            first.application_id,
            "23505",
        ),
        (
            "UPDATE pipeline_stages SET organization_id = $1 WHERE id = $2",
            other_org.as_uuid(),
            first.applied_stage_id,
            "42501",
        ),
    ] {
        let mut savepoint = tx.begin().await.unwrap();
        let error = sqlx::query(statement)
            .bind(value)
            .bind(row)
            .execute(&mut *savepoint)
            .await
            .unwrap_err();
        assert_eq!(
            error.as_database_error().unwrap().code().as_deref(),
            Some(expected),
            "{statement}"
        );
        savepoint.rollback().await.unwrap();
    }

    for (application_id, from_stage_id, to_stage_id) in [
        (
            second.application_id,
            first.applied_stage_id,
            first.interview_stage_id,
        ),
        (
            first.application_id,
            second.applied_stage_id,
            first.interview_stage_id,
        ),
        (
            first.application_id,
            first.applied_stage_id,
            second.interview_stage_id,
        ),
    ] {
        let mut savepoint = tx.begin().await.unwrap();
        let error = sqlx::query(
            "INSERT INTO stage_transitions
                (id, organization_id, business_unit_id, job_id, application_id, from_stage_id,
                 to_stage_id, moved_by, moved_at)
             VALUES (gen_random_uuid(), $1, $2, $3, $4, $5, $6,
                     jsonb_build_object('kind', 'user', 'id', $7::uuid), now())",
        )
        .bind(org.as_uuid())
        .bind(unit.as_uuid())
        .bind(first.job_id)
        .bind(application_id)
        .bind(from_stage_id)
        .bind(to_stage_id)
        .bind(actor.as_uuid())
        .execute(&mut *savepoint)
        .await
        .unwrap_err();
        assert_eq!(
            error.as_database_error().unwrap().code().as_deref(),
            Some("23503")
        );
        savepoint.rollback().await.unwrap();
    }
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn active_stage_positions_can_swap_but_cannot_commit_duplicates() {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let (org, unit) = testing::create_organization(&pool, "position-tenant").await;
    let job = insert_job(&pool, org, unit).await;
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(org.as_uuid().to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO pipeline_stages
            (id, organization_id, business_unit_id, job_id, category, name, position,
             created_at, updated_at)
         SELECT gen_random_uuid(), $1, $2, $3, 'active', stage.name, stage.position, now(), now()
         FROM (VALUES ('First', 'C'), ('Second', 'b')) AS stage(name, position)",
    )
    .bind(org.as_uuid())
    .bind(unit.as_uuid())
    .bind(job)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE pipeline_stages SET position = CASE WHEN position = 'C' THEN 'b' ELSE 'C' END
         WHERE organization_id = $1 AND job_id = $2",
    )
    .bind(org.as_uuid())
    .bind(job)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(org.as_uuid().to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE pipeline_stages SET position = 'C' WHERE organization_id = $1 AND job_id = $2",
    )
    .bind(org.as_uuid())
    .bind(job)
    .execute(&mut *tx)
    .await
    .unwrap();
    let error = tx.commit().await.unwrap_err();
    assert_eq!(
        error.as_database_error().unwrap().code().as_deref(),
        Some("23P01")
    );
}

#[tokio::test]
async fn postgres_and_rust_order_generated_stage_keys_the_same_way() {
    use proptest::prelude::*;
    use proptest::strategy::ValueTree;
    use proptest::test_runner::TestRunner;

    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let (org, unit) = testing::create_organization(&pool, "key-order-tenant").await;
    let job = insert_job(&pool, org, unit).await;

    let collation: String = sqlx::query_scalar(
        "SELECT collation_name::text FROM information_schema.columns
         WHERE table_schema = 'public' AND table_name = 'pipeline_stages' AND column_name = 'position'",
    ).fetch_one(&pool).await.unwrap();
    assert_eq!(collation, "C");

    let mut keys = proptest::collection::vec("[0-9A-Za-z]{0,31}[1-9A-Za-z]", 128)
        .new_tree(&mut TestRunner::deterministic())
        .unwrap()
        .current();
    keys.extend(["C", "O", "b", "n", "x", "y"].map(str::to_owned));
    keys.sort_unstable();
    keys.dedup();
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(org.as_uuid().to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO pipeline_stages
            (id, organization_id, business_unit_id, job_id, category, name, position,
             created_at, updated_at)
         SELECT gen_random_uuid(), $1, $2, $3, 'active', 'Test stage', position, now(), now()
         FROM unnest($4::text[]) AS stage(position)",
    )
    .bind(org.as_uuid())
    .bind(unit.as_uuid())
    .bind(job)
    .bind(&keys)
    .execute(&mut *tx)
    .await
    .unwrap();
    let ordered: Vec<String> = sqlx::query_scalar(
        "SELECT position FROM pipeline_stages WHERE organization_id = $1 AND job_id = $2 ORDER BY position"
    ).bind(org.as_uuid()).bind(job).fetch_all(&mut *tx).await.unwrap();
    assert_eq!(ordered, keys);
}

#[tokio::test]
async fn board_and_search_indexes_match_the_storage_contract() {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();

    let indexes: Vec<(String, String)> = sqlx::query_as(
        "SELECT indexname::text, indexdef FROM pg_indexes
         WHERE schemaname = 'public' AND tablename = 'applications' ORDER BY indexname",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(indexes.len(), 10);
    // The ranking and re-score triggers look up one candidate's applications for each row written.
    assert!(indexes.iter().any(|(name, definition)| {
        name == "applications_candidate_lookup_idx"
            && definition.ends_with("USING btree (organization_id, candidate_id)")
    }));
    // The composite foreign key of an import row's application needs this one.
    assert!(indexes.iter().any(|(name, definition)| {
        name == "applications_unit_key"
            && definition.contains("(organization_id, business_unit_id, id)")
    }));
    for (name, clause) in [
        ("applications_board_idx", ""),
        (
            "applications_board_requested_idx",
            " WHERE (scorecards_requested > 0)",
        ),
        (
            "applications_board_submitted_idx",
            " WHERE (scorecards_submitted > 0)",
        ),
    ] {
        let definition = &indexes.iter().find(|(index, _)| index == name).unwrap().1;
        assert!(definition.ends_with(&format!(
            "USING btree (organization_id, business_unit_id, job_id, current_stage_id, stage_entered_at, id){clause}"
        )), "{definition}");
    }
    // The target that binds a Fast Apply document or submission to the application's candidate.
    let candidate_key = &indexes
        .iter()
        .find(|(index, _)| index == "applications_candidate_key")
        .unwrap()
        .1;
    assert!(
        candidate_key
            .ends_with("USING btree (organization_id, business_unit_id, candidate_id, id)"),
        "{candidate_key}"
    );
    // The count of the applications of each referral link.
    let referral = &indexes
        .iter()
        .find(|(index, _)| index == "applications_referral_link_idx")
        .unwrap()
        .1;
    assert!(
        referral.ends_with(
            "USING btree (organization_id, business_unit_id, referral_link_id) \
             WHERE (referral_link_id IS NOT NULL)"
        ),
        "{referral}"
    );
    // It replaces the unique index on the job and the candidate, so a move writes as many
    // indexes as before (ADR 0008 section 6).
    let job_candidate = &indexes
        .iter()
        .find(|(index, _)| index == "applications_job_candidate_key")
        .unwrap()
        .1;
    assert!(
        job_candidate.ends_with(
            "USING btree (organization_id, business_unit_id, job_id, candidate_id) \
             INCLUDE (current_stage_id, stage_entered_at, id)"
        ),
        "{job_candidate}"
    );
    assert!(
        job_candidate.starts_with("CREATE UNIQUE INDEX"),
        "{job_candidate}"
    );
    let search_index: String = sqlx::query_scalar(
        "SELECT indexdef FROM pg_indexes WHERE schemaname = 'public' AND indexname = 'candidates_search_idx'",
    ).fetch_one(&pool).await.unwrap();
    assert!(
        search_index
            .ends_with("USING gin (organization_id, business_unit_id, search_key gin_trgm_ops)"),
        "{search_index}"
    );
    for search in ["JOS\u{c9}", "Jos\u{e9}", "Jose\u{301}", "jose"] {
        let folded: String = sqlx::query_scalar("SELECT talvoro_search_fold($1)")
            .bind(search)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(folded, "jose");
    }
}
