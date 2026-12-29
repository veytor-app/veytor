//! Career site publish and rollback (spec §7.5) on a real PostgreSQL 17 database, and the
//! REL-01 filters of the revision queries.

use ats_core::auth::OrgRole;
use ats_core::career_site::public::{get_site, list_sites};
use ats_core::career_site::publish::{Publish, PublishOutcome, publish};
use ats_core::db;
use ats_core::ids::{BusinessUnitId, CareerSiteRevisionId, OrganizationId, UserId};
use ats_core::jobs::public::PublicError;
use ats_core::privacy::audit::Actor;
use ats_core::repo::career_site_public;
use ats_core::repo::career_site_revisions::{self as revisions, NewRevision};
use ats_core::testing::{self, TestDatabase};
use jiff::Timestamp;
use sqlx::PgPool;

fn now() -> Timestamp {
    "2026-12-21T10:00:00Z".parse().unwrap()
}

async fn migrated(test_db: &TestDatabase) -> PgPool {
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    pool
}

struct Site {
    organization: OrganizationId,
    unit: BusinessUnitId,
    author: UserId,
}

async fn site(pool: &PgPool, name: &str) -> Site {
    let (organization, unit) = testing::create_organization(pool, name).await;
    let author = testing::insert_user(
        pool,
        organization,
        &format!("{name}@example.com"),
        OrgRole::Owner,
        None,
    )
    .await;
    Site {
        organization,
        unit,
        author,
    }
}

async fn set_slug(pool: &PgPool, site: &Site, slug: &str) {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(site.organization.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("UPDATE business_units SET career_site_slug = $1 WHERE id = $2")
        .bind(slug)
        .bind(site.unit.as_uuid())
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

async fn draft(pool: &PgPool, site: &Site) -> CareerSiteRevisionId {
    let id = CareerSiteRevisionId::new();
    let mut tx = testing::tenant_tx(pool, site.organization).await;
    revisions::insert(
        &mut tx,
        site.unit,
        &NewRevision {
            id,
            parent_revision_id: None,
            language: "en-US",
            document: "{}",
            prompt_history: "[]",
            created_by: site.author,
            created_at: now(),
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    id
}

async fn publish_in(
    pool: &PgPool,
    site: &Site,
    target: CareerSiteRevisionId,
    expected: Option<CareerSiteRevisionId>,
) -> PublishOutcome {
    let mut tx = testing::tenant_tx(pool, site.organization).await;
    let outcome = publish(
        &mut tx,
        Publish {
            unit: site.unit,
            target,
            expected,
            actor: Actor::User(site.author),
            trace_id: None,
            at: now(),
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    outcome
}

async fn status(pool: &PgPool, site: &Site, id: CareerSiteRevisionId) -> String {
    let mut tx = testing::tenant_tx(pool, site.organization).await;
    let revision = revisions::get(&mut tx, site.unit, id).await.unwrap();
    tx.commit().await.unwrap();
    revision.expect("the revision exists").status
}

async fn publish_audits(pool: &PgPool) -> usize {
    testing::snapshot(pool, "audit_logs")
        .await
        .iter()
        .filter(|row| row.contains("career_site.published"))
        .count()
}

#[tokio::test]
async fn publishing_an_earlier_revision_rolls_back_and_audits_each_change_once() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let site = site(&pool, "org-a").await;
    set_slug(&pool, &site, "site-a").await;
    let first = draft(&pool, &site).await;
    let second = draft(&pool, &site).await;

    for (target, expected) in [(first, None), (second, Some(first)), (first, Some(second))] {
        assert!(matches!(
            publish_in(&pool, &site, target, expected).await,
            PublishOutcome::Published(revision) if revision.id == target
        ));
    }
    assert_eq!(status(&pool, &site, first).await, "published");
    assert_eq!(status(&pool, &site, second).await, "archived");
    assert_eq!(publish_audits(&pool).await, 3);

    // A retried publish of the live revision changes and records nothing.
    assert!(matches!(
        publish_in(&pool, &site, first, Some(second)).await,
        PublishOutcome::Published(_)
    ));
    assert_eq!(publish_audits(&pool).await, 3);
}

#[tokio::test]
async fn a_refused_publish_changes_nothing() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let a = site(&pool, "org-a").await;
    let b = site(&pool, "org-b").await;
    let first = draft(&pool, &a).await;
    let second = draft(&pool, &a).await;

    assert!(matches!(
        publish_in(&pool, &a, first, None).await,
        PublishOutcome::SlugMissing
    ));
    set_slug(&pool, &a, "site-a").await;
    set_slug(&pool, &b, "site-b").await;
    assert!(matches!(
        publish_in(&pool, &b, first, None).await,
        PublishOutcome::NotFound
    ));
    assert_eq!(status(&pool, &a, first).await, "draft");
    assert_eq!(publish_audits(&pool).await, 0);

    publish_in(&pool, &a, first, None).await;
    assert!(matches!(
        publish_in(&pool, &a, second, None).await,
        PublishOutcome::Conflict { current } if current == Some(first)
    ));
    assert_eq!(status(&pool, &a, second).await, "draft");
    assert_eq!(publish_audits(&pool).await, 1);
}

#[tokio::test]
async fn revision_queries_filter_on_the_organization_and_the_unit() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let a = site(&pool, "org-a").await;
    let b = site(&pool, "org-b").await;
    let sibling = testing::create_business_unit(&pool, a.organization, "second").await;
    set_slug(&pool, &a, "site-a").await;
    let id = draft(&pool, &a).await;
    publish_in(&pool, &a, id, None).await;

    for (organization, unit) in [(b.organization, a.unit), (a.organization, sibling)] {
        let mut tx = testing::tenant_tx_without_row_level_security(&pool, organization).await;
        assert!(revisions::get(&mut tx, unit, id).await.unwrap().is_none());
        assert_eq!(revisions::published_id(&mut tx, unit).await.unwrap(), None);
        revisions::archive(&mut tx, unit, id).await.unwrap();
        let listed = revisions::list(&mut tx, unit, None, 10).await.unwrap();
        assert!(listed.is_empty());
        assert_eq!(
            revisions::latest_and_ever_published(&mut tx, unit)
                .await
                .unwrap(),
            (None, false)
        );
        assert!(!revisions::publish(&mut tx, unit, id, now()).await.unwrap());
        tx.commit().await.unwrap();
    }
    assert_eq!(status(&pool, &a, id).await, "published");

    let ran = testing::recorded_queries();
    for query in revisions::UNIT_QUERIES {
        assert!(ran.contains(query), "not exercised by this test:\n{query}");
    }
}

#[tokio::test]
async fn the_public_list_holds_only_the_organizations_published_sites() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let a = site(&pool, "org-a").await;
    let b = site(&pool, "org-b").await;
    set_slug(&pool, &a, "site-a").await;
    set_slug(&pool, &b, "site-b").await;
    let id = draft(&pool, &a).await;
    draft(&pool, &b).await;

    // A draft is not a site.
    assert!(matches!(
        list_sites(&pool, "org-a").await,
        Err(PublicError::NotFound)
    ));
    publish_in(&pool, &a, id, None).await;

    let sites = list_sites(&pool, "org-a").await.unwrap();
    assert_eq!(sites.len(), 1);
    assert_eq!(sites[0].career_site_slug, "site-a");
    assert_eq!(sites[0].display_name, "org-a");
    for slug in ["org-b", "org-unknown"] {
        assert!(matches!(
            list_sites(&pool, slug).await,
            Err(PublicError::NotFound)
        ));
    }

    // Another organization's site slug finds nothing.
    assert!(matches!(
        get_site(&pool, "org-a", "site-b").await,
        Err(PublicError::NotFound)
    ));

    // Its revision is a draft, so it has no talent pool form either.
    let intake = ats_core::fast_apply::talent_pool::form(
        &pool,
        &testing::digest_keys(),
        "https://ats.example.com",
        "org-b",
        "site-b",
        ats_core::country_packs::privacy::NoticeLocale::EnUs,
    )
    .await;
    assert!(matches!(intake, Err(PublicError::NotFound)));

    let ran = testing::recorded_queries();
    for query in career_site_public::QUERIES {
        assert!(ran.contains(query), "not exercised by this test:\n{query}");
    }
}
