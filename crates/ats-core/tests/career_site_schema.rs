//! Career site storage guarantees under the application database role.

use ats_core::db;
use ats_core::testing::{self, TestDatabase};
use sqlx::PgPool;
use uuid::Uuid;

async fn tenant(pool: &PgPool, organization: Uuid) -> sqlx::Transaction<'_, sqlx::Postgres> {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(organization.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    tx
}

#[tokio::test]
async fn revision_storage_forces_rls_even_for_its_nonprivileged_owner() {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();

    let (forced, enabled, privileged): (bool, bool, bool) = sqlx::query_as(
        "SELECT relforcerowsecurity, relrowsecurity, rolsuper OR rolbypassrls
         FROM pg_class JOIN pg_roles ON rolname = current_user
         WHERE pg_class.oid = 'career_site_revisions'::regclass",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!((forced, enabled, privileged), (true, true, false));

    let (first, first_unit) = testing::create_organization(&pool, "first-site").await;
    let (second, second_unit) = testing::create_organization(&pool, "second-site").await;
    let first_user = insert_author(&pool, first.as_uuid()).await;
    let second_user = insert_author(&pool, second.as_uuid()).await;
    let first_id = Uuid::new_v4();
    let second_id = Uuid::new_v4();
    for (org, unit, author, id) in [
        (first, first_unit, first_user, first_id),
        (second, second_unit, second_user, second_id),
    ] {
        let mut tx = tenant(&pool, org.as_uuid()).await;
        insert_revision(&mut tx, id, org.as_uuid(), unit.as_uuid(), author, None)
            .await
            .unwrap();
        let visible: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM career_site_revisions")
            .fetch_all(&mut *tx)
            .await
            .unwrap();
        assert_eq!(visible, [id]);
        tx.commit().await.unwrap();
    }
    let mut tx = tenant(&pool, first.as_uuid()).await;
    let deleted = sqlx::query("DELETE FROM career_site_revisions WHERE id = $1")
        .bind(second_id)
        .execute(&mut *tx)
        .await
        .unwrap();
    assert_eq!(deleted.rows_affected(), 0);
    let error = insert_revision(
        &mut tx,
        Uuid::new_v4(),
        second.as_uuid(),
        second_unit.as_uuid(),
        second_user,
        None,
    )
    .await
    .unwrap_err();
    assert_eq!(
        error.as_database_error().unwrap().code().as_deref(),
        Some("42501")
    );
    tx.rollback().await.unwrap();

    let visible: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM career_site_revisions")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert!(visible.is_empty());
}

async fn insert_author(pool: &PgPool, org: Uuid) -> Uuid {
    let author = Uuid::new_v4();
    let mut tx = tenant(pool, org).await;
    sqlx::query(
        "INSERT INTO users (id, organization_id, email, display_name, org_role, status, created_at)
         VALUES ($1, $2, 'author@example.test', 'Test Author', 'owner', 'active', now())",
    )
    .bind(author)
    .bind(org)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    author
}

async fn insert_revision(
    tx: &mut sqlx::PgConnection,
    id: Uuid,
    org: Uuid,
    unit: Uuid,
    author: Uuid,
    parent: Option<Uuid>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO career_site_revisions
         (id, organization_id, business_unit_id, status, parent_revision_id, language,
          career_site_schema_json, prompt_history_json, created_by, created_at)
         VALUES ($1, $2, $3, 'draft', $4, 'en-US', '{}', '[]', $5, now())",
    )
    .bind(id)
    .bind(org)
    .bind(unit)
    .bind(parent)
    .bind(author)
    .execute(tx)
    .await?;
    Ok(())
}

#[tokio::test]
async fn revision_references_and_publication_stay_within_their_scope() {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let (org, unit) = testing::create_organization(&pool, "site-revisions").await;
    let (other_org, _) = testing::create_organization(&pool, "other-site-revisions").await;
    let other_unit = testing::create_business_unit(&pool, org, "Other Unit").await;
    let author = insert_author(&pool, org.as_uuid()).await;
    let other_author = insert_author(&pool, other_org.as_uuid()).await;
    let first = Uuid::new_v4();
    let second = Uuid::new_v4();

    let mut tx = tenant(&pool, org.as_uuid()).await;
    insert_revision(&mut tx, first, org.as_uuid(), unit.as_uuid(), author, None)
        .await
        .unwrap();
    insert_revision(
        &mut tx,
        second,
        org.as_uuid(),
        unit.as_uuid(),
        author,
        Some(first),
    )
    .await
    .unwrap();
    sqlx::query(
        "UPDATE career_site_revisions SET status = 'published', published_at = now()
         WHERE organization_id = $1 AND business_unit_id = $2 AND id = $3",
    )
    .bind(org.as_uuid())
    .bind(unit.as_uuid())
    .bind(first)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();

    for (revision_unit, revision_author, parent) in [
        (other_unit.as_uuid(), author, Some(first)),
        (unit.as_uuid(), other_author, None),
    ] {
        let mut tx = tenant(&pool, org.as_uuid()).await;
        let error = insert_revision(
            &mut tx,
            Uuid::new_v4(),
            org.as_uuid(),
            revision_unit,
            revision_author,
            parent,
        )
        .await
        .unwrap_err();
        assert_eq!(
            error.as_database_error().unwrap().code().as_deref(),
            Some("23503")
        );
        tx.rollback().await.unwrap();
    }

    for (assignment, revision, code) in [
        (
            "status = 'published', published_at = now()",
            second,
            "23505",
        ),
        (
            "career_site_schema_json = '{\"version\": 1}'",
            first,
            "23514",
        ),
        ("status = 'archived', published_at = NULL", first, "23514"),
    ] {
        let mut tx = tenant(&pool, org.as_uuid()).await;
        let error = sqlx::query(&format!(
            "UPDATE career_site_revisions SET {assignment}
             WHERE organization_id = $1 AND business_unit_id = $2 AND id = $3",
        ))
        .bind(org.as_uuid())
        .bind(unit.as_uuid())
        .bind(revision)
        .execute(&mut *tx)
        .await
        .unwrap_err();
        assert_eq!(
            error.as_database_error().unwrap().code().as_deref(),
            Some(code)
        );
        tx.rollback().await.unwrap();
    }

    let mut tx = tenant(&pool, org.as_uuid()).await;
    sqlx::query(
        "UPDATE career_site_revisions SET status = 'archived'
         WHERE organization_id = $1 AND business_unit_id = $2 AND id = $3",
    )
    .bind(org.as_uuid())
    .bind(unit.as_uuid())
    .bind(first)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE career_site_revisions SET status = 'published', published_at = now()
         WHERE organization_id = $1 AND business_unit_id = $2 AND id = $3",
    )
    .bind(org.as_uuid())
    .bind(unit.as_uuid())
    .bind(second)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn slug_is_unique_per_organization_and_department_is_optional_bounded_text() {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let (first, first_unit) = testing::create_organization(&pool, "site-slugs-first").await;
    let (second, second_unit) = testing::create_organization(&pool, "site-slugs-second").await;
    let other_unit = testing::create_business_unit(&pool, first, "Other Unit").await;
    let job = testing::pipeline::insert_job(&pool, first, first_unit).await;

    for (org, unit) in [(first, first_unit), (second, second_unit)] {
        let mut tx = tenant(&pool, org.as_uuid()).await;
        let previous: Option<String> = sqlx::query_scalar(
            "SELECT career_site_slug FROM business_units WHERE organization_id = $1 AND id = $2",
        )
        .bind(org.as_uuid())
        .bind(unit.as_uuid())
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        assert_eq!(previous, None);
        update_slug(&mut tx, org.as_uuid(), unit.as_uuid(), "product")
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
    for (slug, code) in [
        ("product", "23505"),
        ("jobs", "23514"),
        ("-design", "23514"),
        ("Design", "23514"),
        ("ab", "23514"),
    ] {
        let mut tx = tenant(&pool, first.as_uuid()).await;
        let error = update_slug(&mut tx, first.as_uuid(), other_unit.as_uuid(), slug)
            .await
            .unwrap_err();
        assert_eq!(
            error.as_database_error().unwrap().code().as_deref(),
            Some(code)
        );
        tx.rollback().await.unwrap();
    }

    let mut tx = tenant(&pool, first.as_uuid()).await;
    let previous: Option<String> =
        sqlx::query_scalar("SELECT department FROM jobs WHERE organization_id = $1 AND id = $2")
            .bind(first.as_uuid())
            .bind(job)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    assert_eq!(previous, None);
    tx.rollback().await.unwrap();

    for value in ["", " Engineering", "Engineering\t", &"x".repeat(81)] {
        let mut tx = tenant(&pool, first.as_uuid()).await;
        let error =
            sqlx::query("UPDATE jobs SET department = $1 WHERE organization_id = $2 AND id = $3")
                .bind(value)
                .bind(first.as_uuid())
                .bind(job)
                .execute(&mut *tx)
                .await
                .unwrap_err();
        assert_eq!(
            error.as_database_error().unwrap().code().as_deref(),
            Some("23514")
        );
        tx.rollback().await.unwrap();
    }
}

async fn update_slug(
    tx: &mut sqlx::PgConnection,
    organization: Uuid,
    unit: Uuid,
    slug: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE business_units SET career_site_slug = $1 WHERE organization_id = $2 AND id = $3",
    )
    .bind(slug)
    .bind(organization)
    .bind(unit)
    .execute(tx)
    .await?;
    Ok(())
}

#[test]
fn generated_revision_references_obey_tenant_and_unit_scope() {
    use proptest::prelude::*;
    use proptest::test_runner::{Config, TestRunner};

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let database = runtime.block_on(TestDatabase::create());
    let (pool, scopes) = runtime.block_on(async {
        let pool = db::connect(&database.settings()).await.unwrap();
        db::migrate(&pool).await.unwrap();
        let mut scopes = Vec::new();
        for index in 0..3 {
            let (org, main_unit) =
                testing::create_organization(&pool, &format!("scope-{index}")).await;
            let extra_unit = testing::create_business_unit(&pool, org, "Second Unit").await;
            let author = insert_author(&pool, org.as_uuid()).await;
            let mut tx = tenant(&pool, org.as_uuid()).await;
            for unit in [main_unit, extra_unit] {
                let revision = Uuid::new_v4();
                insert_revision(
                    &mut tx,
                    revision,
                    org.as_uuid(),
                    unit.as_uuid(),
                    author,
                    None,
                )
                .await
                .unwrap();
                scopes.push((org.as_uuid(), unit.as_uuid(), author, revision));
            }
            tx.commit().await.unwrap();
        }
        (pool, scopes)
    });

    let scope = 0..scopes.len();
    let strategy = scope.clone().prop_flat_map(|target| {
        let reference = prop_oneof![2 => Just(target), 1 => scope.clone()];
        (
            Just(target),
            reference.clone(),
            reference.clone(),
            proptest::option::of(reference.clone()),
            reference,
        )
    });
    TestRunner::new(Config::with_cases(64))
        .run(&strategy, |(target, actor, unit, parent, author)| {
            runtime.block_on(async {
                let (organization, _, _, _) = scopes[target];
                let (actor_org, _, _, _) = scopes[actor];
                let (unit_org, unit_id, _, _) = scopes[unit];
                let (author_org, _, author_id, _) = scopes[author];
                let parent_id = parent.map(|index| scopes[index].3);
                let mut tx = tenant(&pool, actor_org).await;

                let visible: Vec<Uuid> =
                    sqlx::query_scalar("SELECT id FROM career_site_revisions ORDER BY id")
                        .fetch_all(&mut *tx)
                        .await
                        .unwrap();
                let mut expected: Vec<Uuid> = scopes
                    .iter()
                    .filter_map(|&(org, _, _, revision)| (org == actor_org).then_some(revision))
                    .collect();
                expected.sort_unstable();
                prop_assert_eq!(visible, expected);

                let result = insert_revision(
                    &mut tx,
                    Uuid::new_v4(),
                    organization,
                    unit_id,
                    author_id,
                    parent_id,
                )
                .await;
                tx.rollback().await.unwrap();
                let rejection = if actor_org != organization {
                    Some("42501")
                } else if unit_org != organization
                    || author_org != organization
                    || parent.is_some_and(|index| index != unit)
                {
                    Some("23503")
                } else {
                    None
                };
                let actual = result
                    .as_ref()
                    .err()
                    .and_then(|error| error.as_database_error().and_then(|error| error.code()));
                prop_assert_eq!(actual.as_deref(), rejection, "{:?}", result);
                Ok(())
            })
        })
        .unwrap();
    runtime.block_on(pool.close());
}
