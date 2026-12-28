//! ATS-001 S4 AC 1 and AC 7 on a real PostgreSQL 17 database, as a role that cannot bypass
//! row-level security.
//!
//! - AC 1: the database rejects a membership whose user and unit belong to different
//!   organizations.
//! - AC 7 (REL-01): every business-unit query of the repository layer filters on both
//!   `organization_id` and `business_unit_id`. Proven through the repository API, not by reading
//!   the SQL: each function runs in a tenant transaction where row-level security lets every row
//!   through, so only the queries' own filters keep other organizations and other units out.
//!   The test also checks it ran every query the modules list as unit queries, so a new one
//!   cannot be added without being covered here.

use std::collections::BTreeSet;

use ats_core::auth::OrgRole;
use ats_core::auth::permissions::{BusinessUnitFilter, BusinessUnitRole};
use ats_core::business_units::{BrandingConfig, BusinessUnitDraft, validate};
use ats_core::db;
use ats_core::ids::{BusinessUnitId, OrganizationId};
use ats_core::repo;
use ats_core::testing::{self, TestDatabase};
use jiff::Timestamp;
use sqlx::PgPool;

fn now() -> Timestamp {
    "2026-12-01T10:00:00Z".parse().unwrap()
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

fn valid(name: &str, country: &str) -> ats_core::business_units::ValidBusinessUnit {
    validate(BusinessUnitDraft {
        name: name.to_owned(),
        country_code: country.to_owned(),
        tax_id: None,
        currency_code: None,
        distance_unit: None,
        is_external_client: true,
        branding_config: BrandingConfig::default(),
        privacy_contact_email: None,
        retention_days: None,
        industry_vertical: None,
        company_summary: None,
        website_url: None,
    })
    .unwrap()
}

/// Every `business_units` and membership row, read in system scope.
async fn rows(pool: &PgPool) -> Vec<String> {
    let mut rows = testing::snapshot(pool, "business_units").await;
    rows.extend(testing::snapshot(pool, "business_unit_memberships").await);
    rows.extend(testing::snapshot(pool, "organizations").await);
    rows
}

/// The row of `id` in `business_units`, read in system scope.
async fn unit_row(pool: &PgPool, id: BusinessUnitId) -> String {
    testing::snapshot(pool, "business_units")
        .await
        .into_iter()
        .find(|row| row.contains(&id.to_string()))
        .expect("the unit exists")
}

#[tokio::test]
async fn the_database_rejects_a_membership_across_organizations() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let (a, a_unit) = testing::create_organization(&pool, "org-a").await;
    let (b, b_unit) = testing::create_organization(&pool, "org-b").await;
    let a_user = testing::insert_user(&pool, a, "ana@example.com", OrgRole::Member, None).await;
    let b_user = testing::insert_user(&pool, b, "bo@example.com", OrgRole::Member, None).await;

    // A user of A in a unit of B, labelled as either organization.
    for (organization, user, unit) in [
        (a, a_user, b_unit),
        (b, a_user, b_unit),
        (a, b_user, a_unit),
    ] {
        let err = testing::try_insert_membership(
            &pool,
            organization,
            user,
            unit,
            BusinessUnitRole::Recruiter,
        )
        .await
        .expect_err("a membership across organizations");
        let sqlx::Error::Database(err) = err else {
            panic!("expected a database error, got {err:?}");
        };
        assert_eq!(
            err.code().as_deref(),
            Some("23503"),
            "a foreign key violation"
        );
    }
    // The same user and unit in one organization is accepted.
    testing::try_insert_membership(&pool, a, a_user, a_unit, BusinessUnitRole::Recruiter)
        .await
        .expect("a membership inside one organization");
    let duplicate =
        testing::try_insert_membership(&pool, a, a_user, a_unit, BusinessUnitRole::Interviewer)
            .await;
    assert!(duplicate.is_err(), "one role per user per unit");
    assert_eq!(
        testing::snapshot(&pool, "business_unit_memberships")
            .await
            .len(),
        1
    );
}

#[tokio::test]
async fn every_business_unit_query_filters_on_the_organization_and_the_unit() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;

    // Inserted directly: two organizations, three units in A (one archived), one in B, and a
    // client reviewer in every unit.
    let (a, a1) = testing::create_organization(&pool, "org-a").await;
    let a2 = testing::create_business_unit(&pool, a, "second").await;
    let a3 = testing::create_business_unit(&pool, a, "archived").await;
    testing::set_business_unit_state(&pool, a3, true, true).await;
    let (b, b1) = testing::create_organization(&pool, "org-b").await;
    for (organization, unit) in [(a, a1), (a, a2), (a, a3), (b, b1)] {
        testing::set_business_unit_state(&pool, unit, unit == a3, true).await;
        let user = testing::insert_user(
            &pool,
            organization,
            &format!("{unit}@example.com"),
            OrgRole::Member,
            None,
        )
        .await;
        testing::insert_membership(
            &pool,
            organization,
            user,
            unit,
            BusinessUnitRole::ClientReviewer,
        )
        .await;
    }
    let b_user = testing::insert_user(&pool, b, "bo@example.com", OrgRole::Member, None).await;
    testing::insert_membership(&pool, b, b_user, b1, BusinessUnitRole::Recruiter).await;

    let open = |organization: OrganizationId| {
        let pool = pool.clone();
        async move { testing::tenant_tx_without_row_level_security(&pool, organization).await }
    };

    // Row-level security really is open in this transaction: a raw count sees both
    // organizations, so every result below comes from the repository's own filters.
    {
        let mut tx = open(a).await;
        let all = repo::business_units::list(&mut tx, &BusinessUnitFilter::All, true)
            .await
            .unwrap();
        assert_eq!(all.len(), 3, "the organization filter of list");
        tx.commit().await.unwrap();
        let visible: i64 = {
            let mut tx = testing::tenant_tx_without_row_level_security(&pool, a).await;
            let count = testing::count_rows(&mut tx, "business_units").await;
            tx.commit().await.unwrap();
            count
        };
        assert_eq!(visible, 4, "row-level security is open in this transaction");
    }

    // get: only the named unit of the transaction's organization.
    let mut tx = open(a).await;
    assert!(
        repo::business_units::get(&mut tx, b1)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        repo::business_units::get(&mut tx, a1)
            .await
            .unwrap()
            .unwrap()
            .id,
        a1
    );
    assert_eq!(
        repo::business_units::get(&mut tx, a3)
            .await
            .unwrap()
            .unwrap()
            .id,
        a3
    );
    tx.commit().await.unwrap();

    // get_for_update: likewise.
    let mut tx = open(a).await;
    assert!(
        repo::business_units::get_for_update(&mut tx, b1)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        repo::business_units::get_for_update(&mut tx, a1)
            .await
            .unwrap()
            .unwrap()
            .id,
        a1
    );
    tx.commit().await.unwrap();

    // country_code, country_code_for_share, and retention_for_share: likewise.
    let mut tx = open(a).await;
    for unit in [b1, a1] {
        let expected = (unit == a1).then(|| "US".to_owned());
        assert_eq!(
            repo::business_units::retention_for_share(&mut tx, unit)
                .await
                .unwrap(),
            expected.clone().map(|country| (country, None)),
            "{unit}"
        );
        assert_eq!(
            repo::business_units::country_code(&mut tx, unit)
                .await
                .unwrap(),
            expected,
            "{unit}"
        );
        assert_eq!(
            repo::business_units::country_code_for_share(&mut tx, unit)
                .await
                .unwrap(),
            expected,
            "{unit}"
        );
    }
    tx.commit().await.unwrap();

    // is_archived: another organization's unit is not found, so it counts as archived.
    let mut tx = open(a).await;
    for (unit, expected) in [(b1, true), (a1, false)] {
        assert_eq!(
            repo::business_units::is_archived(&mut tx, unit)
                .await
                .unwrap(),
            expected,
            "{unit}"
        );
    }
    tx.commit().await.unwrap();

    // career_site_slug: another organization's slug stays unread.
    for (organization, unit, slug) in [(a, a1, "site-a"), (b, b1, "site-b")] {
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
            .bind(organization.to_string())
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("UPDATE business_units SET career_site_slug = $1 WHERE id = $2")
            .bind(slug)
            .bind(unit.as_uuid())
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
    let mut tx = open(a).await;
    // Another organization's unit is not written.
    repo::business_units::set_career_site_slug(&mut tx, b1, "site-x")
        .await
        .unwrap();
    for (unit, expected) in [(b1, None), (a1, Some("site-a".to_owned()))] {
        assert_eq!(
            repo::business_units::career_site_slug(&mut tx, unit)
                .await
                .unwrap(),
            expected,
            "{unit}"
        );
    }
    tx.commit().await.unwrap();

    // list: the organization, and with `Only`, the named units.
    let mut tx = open(a).await;
    let only = BusinessUnitFilter::Only(BTreeSet::from([a1, b1]));
    let listed: Vec<_> = repo::business_units::list(&mut tx, &only, true)
        .await
        .unwrap()
        .into_iter()
        .map(|unit| unit.id)
        .collect();
    assert_eq!(listed, [a1]);
    let active: BTreeSet<_> = repo::business_units::list(&mut tx, &BusinessUnitFilter::All, false)
        .await
        .unwrap()
        .into_iter()
        .map(|unit| unit.id)
        .collect();
    assert_eq!(active, BTreeSet::from([a1, a2]));
    assert_eq!(
        repo::business_units::count_active(&mut tx).await.unwrap(),
        2
    );
    tx.commit().await.unwrap();

    // update: another organization's unit is untouched and reported missing; the own unit
    // changes, its sibling does not.
    let before = rows(&pool).await;
    let mut tx = open(a).await;
    assert!(
        repo::business_units::update(&mut tx, b1, &valid("Taken over", "BR"))
            .await
            .unwrap()
            .is_none()
    );
    tx.commit().await.unwrap();
    assert_eq!(
        rows(&pool).await,
        before,
        "update of another organization's unit"
    );
    let sibling = unit_row(&pool, a2).await;
    let mut tx = open(a).await;
    let updated = repo::business_units::update(&mut tx, a1, &valid("Renamed", "BR"))
        .await
        .unwrap()
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!((updated.id, updated.name.as_str()), (a1, "Renamed"));
    assert_eq!(
        unit_row(&pool, a2).await,
        sibling,
        "update touched a sibling unit"
    );

    // archive and unarchive: the same.
    let before = rows(&pool).await;
    let mut tx = open(a).await;
    assert!(
        !repo::business_units::archive(&mut tx, b1, now())
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
    testing::set_business_unit_state(&pool, b1, true, true).await;
    let before_unarchive = rows(&pool).await;
    let mut tx = open(a).await;
    assert!(!repo::business_units::unarchive(&mut tx, b1).await.unwrap());
    tx.commit().await.unwrap();
    assert_eq!(
        rows(&pool).await,
        before_unarchive,
        "unarchive of another organization's unit"
    );
    testing::set_business_unit_state(&pool, b1, false, true).await;
    assert_eq!(
        rows(&pool).await,
        before,
        "archive of another organization's unit"
    );

    let sibling = unit_row(&pool, a2).await;
    let mut tx = open(a).await;
    assert!(
        repo::business_units::archive(&mut tx, a1, now())
            .await
            .unwrap()
    );
    assert!(
        !repo::business_units::archive(&mut tx, a1, now())
            .await
            .unwrap()
    );
    assert!(repo::business_units::unarchive(&mut tx, a1).await.unwrap());
    assert!(!repo::business_units::unarchive(&mut tx, a1).await.unwrap());
    tx.commit().await.unwrap();
    assert_eq!(
        unit_row(&pool, a2).await,
        sibling,
        "archiving touched a sibling unit"
    );

    // create: always in the transaction's organization.
    let created_id = BusinessUnitId::new();
    let mut tx = open(a).await;
    let created = repo::business_units::create(&mut tx, created_id, &valid("New", "US"), now())
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(created.id, created_id);
    assert!(unit_row(&pool, created_id).await.contains(&a.to_string()));

    // Memberships: the count is per unit of the transaction's organization.
    let mut tx = open(a).await;
    for (unit, expected) in [(a1, 1), (a2, 1), (b1, 0)] {
        assert_eq!(
            repo::memberships::count_role_in_unit(&mut tx, unit, BusinessUnitRole::ClientReviewer)
                .await
                .unwrap(),
            expected,
            "{unit}"
        );
    }
    assert_eq!(
        repo::memberships::count_role_in_unit(&mut tx, b1, BusinessUnitRole::Recruiter)
            .await
            .unwrap(),
        0
    );
    assert!(
        repo::memberships::for_user(&mut tx, b_user)
            .await
            .unwrap()
            .is_empty()
    );
    tx.commit().await.unwrap();

    // Every unit query of the repository layer ran above.
    let ran = testing::recorded_queries();
    for query in repo::business_units::UNIT_QUERIES
        .iter()
        .chain(repo::memberships::UNIT_QUERIES.iter())
    {
        assert!(ran.contains(query), "not exercised by this test:\n{query}");
    }
}
