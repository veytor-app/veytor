//! Referral link storage guarantees under the application database role.

use ats_core::auth::OrgRole;
use ats_core::db;
use ats_core::ids::{BusinessUnitId, OrganizationId, UserId};
use ats_core::testing::{
    self, TestDatabase,
    pipeline::{insert_application, insert_job},
};
use sqlx::PgPool;
use uuid::Uuid;

const CHECK_VIOLATION: &str = "23514";
const UNIQUE_VIOLATION: &str = "23505";
const FOREIGN_KEY_VIOLATION: &str = "23503";
const RLS_VIOLATION: &str = "42501";

/// One organization with a referrer, and a candidate's application to one job.
struct Tenant {
    org: OrganizationId,
    unit: BusinessUnitId,
    referrer: UserId,
    job: Uuid,
    application: Uuid,
}

async fn database() -> (TestDatabase, PgPool) {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    (database, pool)
}

async fn tenant(pool: &PgPool, name: &str) -> Tenant {
    let (org, unit) = testing::create_organization(pool, name).await;
    let referrer = testing::insert_user(
        pool,
        org,
        &format!("referrer@{name}.example.test"),
        OrgRole::Member,
        None,
    )
    .await;
    let at = "2026-01-01T09:00:00Z".parse().unwrap();
    let candidate = testing::insert_candidate(
        pool,
        org,
        unit,
        referrer,
        "Example Candidate",
        &format!("{name}@example.test"),
        at,
    )
    .await;
    let fixture = insert_application(pool, org, unit, candidate, referrer, at).await;
    Tenant {
        org,
        unit,
        referrer,
        job: fixture.job_id,
        application: fixture.application_id,
    }
}

/// A transaction scoped to one organization.
async fn scoped(pool: &PgPool, org: OrganizationId) -> sqlx::Transaction<'_, sqlx::Postgres> {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(org.as_uuid().to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    tx
}

/// A 22-character code that differs for each `n`.
fn code_of(n: u32) -> String {
    format!("{n:022}")
}

/// Inserts a link of `t`'s referrer to `job`, as the organization `as_org`.
async fn link(
    pool: &PgPool,
    as_org: OrganizationId,
    t: &Tenant,
    job: Uuid,
    code: &str,
) -> Result<Uuid, sqlx::Error> {
    let id = Uuid::new_v4();
    let mut tx = scoped(pool, as_org).await;
    sqlx::query(
        "INSERT INTO referral_links (id, organization_id, business_unit_id, job_id,
             referrer_user_id, code, created_at)
         VALUES ($1, $2, $3, $4, $5, $6, now())",
    )
    .bind(id)
    .bind(t.org.as_uuid())
    .bind(t.unit.as_uuid())
    .bind(job)
    .bind(t.referrer.as_uuid())
    .bind(code)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(id)
}

async fn attribute(
    pool: &PgPool,
    t: &Tenant,
    source: &str,
    link: Option<Uuid>,
) -> Result<u64, sqlx::Error> {
    let mut tx = scoped(pool, t.org).await;
    let done = sqlx::query(
        "UPDATE applications SET source = $1, referral_link_id = $2
         WHERE organization_id = $3 AND id = $4",
    )
    .bind(source)
    .bind(link)
    .bind(t.org.as_uuid())
    .bind(t.application)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(done.rows_affected())
}

async fn submit(
    pool: &PgPool,
    t: &Tenant,
    source: &str,
    link: Option<Uuid>,
) -> Result<u64, sqlx::Error> {
    let mut tx = scoped(pool, t.org).await;
    let done = sqlx::query(
        "INSERT INTO application_submissions (id, organization_id, business_unit_id, job_id,
             reference, contact_key_kind, contact_key_digest, submitted_contact, upload,
             knockout_answers, knockout_flagged, privacy_notice, form_revision, source,
             referral_link_id, pending_consents, created_at)
         VALUES (gen_random_uuid(), $1, $2, $3, '0123ABCD', 'email', sha256('key'), '{}', '{}',
             '[]', false, '{}', 'r1', $4, $5, '[]', now())",
    )
    .bind(t.org.as_uuid())
    .bind(t.unit.as_uuid())
    .bind(t.job)
    .bind(source)
    .bind(link)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(done.rows_affected())
}

fn refusal<T: std::fmt::Debug>(result: Result<T, sqlx::Error>) -> String {
    let error = result.expect_err("the database must refuse the statement");
    error
        .as_database_error()
        .and_then(|error| error.code())
        .expect("a database error code")
        .into_owned()
}

#[tokio::test]
async fn referral_links_isolate_organizations() {
    let (_database, pool) = database().await;
    let first = tenant(&pool, "first").await;
    let second = tenant(&pool, "second").await;
    let id = link(&pool, first.org, &first, first.job, &code_of(1))
        .await
        .unwrap();

    let mut tx = scoped(&pool, second.org).await;
    let visible: i64 = sqlx::query_scalar("SELECT count(*) FROM referral_links")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(visible, 0);
    let deleted = sqlx::query("DELETE FROM referral_links")
        .execute(&mut *tx)
        .await
        .unwrap();
    assert_eq!(deleted.rows_affected(), 0);
    drop(tx);

    // Writing as the other organization is refused by the policy.
    assert_eq!(
        refusal(link(&pool, second.org, &first, first.job, &code_of(2)).await),
        RLS_VIOLATION
    );
    // An own row cannot name another organization's job, unit, or referrer, and no own row can
    // name another organization's link.
    for mixed in [
        Tenant {
            org: second.org,
            ..first
        },
        Tenant {
            referrer: first.referrer,
            ..second
        },
    ] {
        assert_eq!(
            refusal(link(&pool, second.org, &mixed, mixed.job, &code_of(3)).await),
            FOREIGN_KEY_VIOLATION
        );
    }
    assert_eq!(
        refusal(attribute(&pool, &second, "referral", Some(id)).await),
        FOREIGN_KEY_VIOLATION
    );
    assert_eq!(
        refusal(submit(&pool, &second, "referral", Some(id)).await),
        FOREIGN_KEY_VIOLATION
    );
}

#[tokio::test]
async fn a_referrer_has_one_link_per_job_and_every_code_is_unique() {
    let (_database, pool) = database().await;
    let t = tenant(&pool, "unique").await;
    let other_job = insert_job(&pool, t.org, t.unit).await;
    link(&pool, t.org, &t, t.job, &code_of(1)).await.unwrap();

    assert_eq!(
        refusal(link(&pool, t.org, &t, t.job, &code_of(2)).await),
        UNIQUE_VIOLATION
    );
    assert_eq!(
        refusal(link(&pool, t.org, &t, other_job, &code_of(1)).await),
        UNIQUE_VIOLATION
    );
    for code in ["short", "has-a-dash-in-the-code", &"a".repeat(23)] {
        assert_eq!(
            refusal(link(&pool, t.org, &t, other_job, code).await),
            CHECK_VIOLATION,
            "{code}"
        );
    }
    link(&pool, t.org, &t, other_job, &code_of(2))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_link_is_set_exactly_when_the_source_is_referral_and_is_of_the_same_job() {
    let (_database, pool) = database().await;
    let t = tenant(&pool, "source").await;
    let id = link(&pool, t.org, &t, t.job, &code_of(1)).await.unwrap();
    let other_job = insert_job(&pool, t.org, t.unit).await;
    let elsewhere = link(&pool, t.org, &t, other_job, &code_of(2))
        .await
        .unwrap();

    for (source, link, expected) in [
        ("referral", None, CHECK_VIOLATION),
        ("career_site", Some(id), CHECK_VIOLATION),
        ("referral", Some(elsewhere), FOREIGN_KEY_VIOLATION),
    ] {
        assert_eq!(
            refusal(attribute(&pool, &t, source, link).await),
            expected,
            "application {source}"
        );
        assert_eq!(
            refusal(submit(&pool, &t, source, link).await),
            expected,
            "submission {source}"
        );
    }
    assert_eq!(attribute(&pool, &t, "referral", Some(id)).await.unwrap(), 1);
    assert_eq!(submit(&pool, &t, "referral", Some(id)).await.unwrap(), 1);
    assert_eq!(attribute(&pool, &t, "career_site", None).await.unwrap(), 1);
    assert_eq!(submit(&pool, &t, "career_site", None).await.unwrap(), 1);
}
