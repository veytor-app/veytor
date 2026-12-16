//! ATS-002 S2 AC 1, AC 2, and AC 4 on a real PostgreSQL 17 database, as a role that cannot
//! bypass row-level security.
//!
//! - AC 2 (REL-01): every query of `repo::candidates` filters on both `organization_id` and
//!   `business_unit_id`. Proven through the repository API: each function runs in a tenant
//!   transaction where row-level security lets every row through, so only the queries' own
//!   filters keep other organizations and other units out. The test also checks it ran every
//!   query the module lists, so a new one cannot be added without being covered here.
//! - AC 1: the schema keeps a candidate's unit fixed and its anonymization final, and rejects a
//!   candidate whose unit belongs to another organization.
//! - AC 4: an email is unique per unit among candidates that are not anonymized.

use ats_core::auth::OrgRole;
use ats_core::candidates::identity::KeyKind;
use ats_core::candidates::{
    CandidateDraft, ListCursor, ValidCandidate, ValidationContext, validate,
};
use ats_core::country_packs::CountryCode;
use ats_core::db;
use ats_core::ids::{BusinessUnitId, CandidateId, OrganizationId, UserId};
use ats_core::repo;
use ats_core::repo::candidates::{CreatedBy, WriteError};
use ats_core::testing::{self, TestDatabase};
use jiff::Timestamp;
use sqlx::PgPool;

fn now() -> Timestamp {
    "2026-12-01T10:00:00Z".parse().unwrap()
}

fn later() -> Timestamp {
    "2026-12-05T08:30:00Z".parse().unwrap()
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

fn draft(name: &str) -> CandidateDraft {
    CandidateDraft {
        full_name: name.to_owned(),
        email: None,
        phone: None,
        phone_country_code: None,
        tax_id: None,
        linkedin_url: None,
        country_code: None,
        locale: None,
    }
}

fn valid(draft: CandidateDraft) -> ValidCandidate {
    validate(
        draft,
        &ValidationContext {
            organization: OrganizationId::new(),
            unit_country: CountryCode::parse("US").unwrap(),
            keys: &testing::digest_keys(),
        },
    )
    .unwrap()
}

fn candidate(name: &str, email: &str, country: Option<&str>) -> ValidCandidate {
    valid(CandidateDraft {
        email: Some(email.to_owned()),
        country_code: country.map(str::to_owned),
        ..draft(name)
    })
}

/// Every `candidates` row, read in system scope.
async fn rows(pool: &PgPool) -> Vec<String> {
    testing::snapshot(pool, "candidates").await
}

async fn row(pool: &PgPool, id: CandidateId) -> String {
    rows(pool)
        .await
        .into_iter()
        .find(|row| row.contains(&id.to_string()))
        .expect("the candidate exists")
}

struct World {
    a: OrganizationId,
    a1: BusinessUnitId,
    a2: BusinessUnitId,
    b: OrganizationId,
    b1: BusinessUnitId,
    a_user: UserId,
    /// A candidate in A's first unit, its sibling unit, and B's unit, with the same email.
    in_a1: CandidateId,
    in_a2: CandidateId,
    in_b1: CandidateId,
}

async fn world(pool: &PgPool) -> World {
    let (a, a1) = testing::create_organization(pool, "org-a").await;
    let a2 = testing::create_business_unit(pool, a, "second").await;
    let (b, b1) = testing::create_organization(pool, "org-b").await;
    let a_user = testing::insert_user(pool, a, "ana@example.com", OrgRole::Owner, None).await;
    let b_user = testing::insert_user(pool, b, "bo@example.com", OrgRole::Owner, None).await;
    let same = "same.person@example.com";
    let in_a1 = testing::insert_candidate(pool, a, a1, a_user, "In A1", same, now()).await;
    let in_a2 = testing::insert_candidate(pool, a, a2, a_user, "In A2", same, now()).await;
    let in_b1 = testing::insert_candidate(pool, b, b1, b_user, "In B1", same, now()).await;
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
async fn every_candidate_query_filters_on_the_organization_and_the_unit() {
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
        assert_eq!(testing::count_rows(&mut tx, "candidates").await, 3);
        tx.commit().await.unwrap();
    }

    // get and get_for_update: only the named candidate of the named unit of the organization.
    let mut tx = open(w.a).await;
    for (unit, id, found) in [
        (w.a1, w.in_a1, true),
        (w.a1, w.in_a2, false),
        (w.a1, w.in_b1, false),
        (w.b1, w.in_b1, false),
        (w.a2, w.in_a1, false),
    ] {
        let got = repo::candidates::get(&mut tx, unit, id).await.unwrap();
        assert_eq!(got.map(|c| c.id), found.then_some(id), "get {unit} {id}");
        let locked = repo::candidates::get_for_update(&mut tx, unit, id)
            .await
            .unwrap();
        assert_eq!(
            locked.map(|c| c.id),
            found.then_some(id),
            "get_for_update {unit} {id}"
        );
    }
    tx.commit().await.unwrap();

    // list: the unit of the organization only.
    let mut tx = open(w.a).await;
    let listed: Vec<_> = repo::candidates::list(&mut tx, w.a1, true, None, 100)
        .await
        .unwrap()
        .into_iter()
        .map(|c| c.id)
        .collect();
    assert_eq!(listed, [w.in_a1]);
    assert!(
        repo::candidates::list(&mut tx, w.b1, true, None, 100)
            .await
            .unwrap()
            .is_empty()
    );
    tx.commit().await.unwrap();

    // update: another unit's or organization's candidate is untouched and reported missing.
    let before = rows(&pool).await;
    let mut tx = open(w.a).await;
    for (unit, id) in [(w.a1, w.in_a2), (w.a1, w.in_b1), (w.b1, w.in_b1)] {
        let changed = repo::candidates::update(
            &mut tx,
            unit,
            id,
            &candidate("Taken Over", "taken@example.com", None),
            later(),
            later(),
        )
        .await
        .unwrap();
        assert!(changed.is_none(), "update {unit} {id}");
    }
    tx.commit().await.unwrap();
    assert_eq!(
        rows(&pool).await,
        before,
        "update of another unit's candidate"
    );

    let sibling = row(&pool, w.in_a2).await;
    let mut tx = open(w.a).await;
    let updated = repo::candidates::update(
        &mut tx,
        w.a1,
        w.in_a1,
        &candidate("Renamed", "renamed@example.com", Some("DE")),
        later(),
        later(),
    )
    .await
    .unwrap()
    .unwrap()
    .0;
    tx.commit().await.unwrap();
    assert_eq!(updated.full_name.as_deref(), Some("Renamed"));
    assert_eq!(updated.country, CountryCode::parse("DE"));
    assert_eq!(updated.last_activity_at, later());
    assert_eq!(updated.created_at, now());
    assert_eq!(
        row(&pool, w.in_a2).await,
        sibling,
        "update touched a sibling"
    );

    // recompute_retention: only the unit's candidates of the organization.
    let others: Vec<_> = {
        let mut all = rows(&pool).await;
        all.retain(|row| !row.contains(&w.in_a1.to_string()));
        all
    };
    let mut tx = open(w.a).await;
    let changed = repo::candidates::recompute_retention(&mut tx, w.a1, |country| {
        assert_eq!(country, CountryCode::parse("DE"));
        10
    })
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(changed, 1);
    let mut after = rows(&pool).await;
    after.retain(|row| !row.contains(&w.in_a1.to_string()));
    assert_eq!(after, others, "recompute touched another unit");
    let mut tx = open(w.a).await;
    let recomputed = repo::candidates::get(&mut tx, w.a1, w.in_a1)
        .await
        .unwrap()
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        recomputed.retention_until,
        ats_core::candidates::retention_until(later(), 10),
        "the database adds the same days as the domain"
    );

    // create: always in the transaction's organization and the named unit.
    let mut tx = open(w.a).await;
    let created = repo::candidates::create(
        &mut tx,
        w.a2,
        CandidateId::new(),
        &candidate("New", "new@example.com", None),
        CreatedBy::User(w.a_user),
        now(),
        later(),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(created.business_unit_id, w.a2);
    assert_eq!(created.created_by, CreatedBy::User(w.a_user));
    let created_row = row(&pool, created.id).await;
    assert!(created_row.contains(&w.a.to_string()), "{created_row}");
    assert!(created_row.contains(&w.a2.to_string()), "{created_row}");

    // Every query of the module ran above.
    let ran = testing::recorded_queries();
    for query in repo::candidates::UNIT_QUERIES {
        assert!(ran.contains(query), "not exercised by this test:\n{query}");
    }
}

#[tokio::test]
async fn an_email_is_unique_per_unit_among_candidates_that_are_not_anonymized() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let w = world(&pool).await;
    let duplicate = candidate("Again", "same.person@example.com", None);

    let mut tx = testing::tenant_tx(&pool, w.a).await;
    let err = repo::candidates::create(
        &mut tx,
        w.a1,
        CandidateId::new(),
        &duplicate,
        CreatedBy::User(w.a_user),
        now(),
        later(),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(err, WriteError::KeyHeld(KeyKind::Email)),
        "{err:?}"
    );
    drop(tx);

    // Changing another candidate of the unit to that email is refused too.
    let mut tx = testing::tenant_tx(&pool, w.a).await;
    let other = repo::candidates::create(
        &mut tx,
        w.a1,
        CandidateId::new(),
        &candidate("Other", "other@example.com", None),
        CreatedBy::User(w.a_user),
        now(),
        later(),
    )
    .await
    .unwrap();
    let err = repo::candidates::update(&mut tx, w.a1, other.id, &duplicate, later(), later())
        .await
        .unwrap_err();
    assert!(
        matches!(err, WriteError::KeyHeld(KeyKind::Email)),
        "{err:?}"
    );
    drop(tx);

    // Once the first candidate is anonymized, the email is free in that unit.
    testing::anonymize_candidate(&pool, w.in_a1, later()).await;
    let mut tx = testing::tenant_tx(&pool, w.a).await;
    let reused = repo::candidates::create(
        &mut tx,
        w.a1,
        CandidateId::new(),
        &duplicate,
        CreatedBy::User(w.a_user),
        later(),
        later(),
    )
    .await
    .unwrap();
    // An anonymized candidate is never updated.
    assert!(
        repo::candidates::update(&mut tx, w.a1, w.in_a1, &duplicate, later(), later())
            .await
            .unwrap()
            .is_none()
    );
    let anonymized = repo::candidates::get(&mut tx, w.a1, w.in_a1)
        .await
        .unwrap()
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(reused.email.as_deref(), Some("same.person@example.com"));
    assert!(anonymized.is_anonymized());
    assert_eq!(
        (
            anonymized.full_name.as_deref(),
            anonymized.email.as_deref(),
            anonymized.phone.as_deref()
        ),
        (None, None, None)
    );
    assert_eq!(anonymized.fields(), None);
    assert!(reused.fields().is_some());
}

#[tokio::test]
async fn the_unit_is_fixed_and_anonymization_is_final() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let w = world(&pool).await;
    let attempt = |sql: &'static str, id: CandidateId, other: uuid::Uuid| {
        let pool = pool.clone();
        async move {
            let mut tx = testing::tenant_tx_without_row_level_security(&pool, w.a).await;
            let result = testing::try_execute(&mut tx, sql, id.as_uuid(), other).await;
            drop(tx);
            result
        }
    };
    // Another unit of the same organization, or a unit of another organization.
    for (sql, other) in [
        (
            "UPDATE candidates SET business_unit_id = $2 WHERE id = $1",
            w.a2.as_uuid(),
        ),
        (
            "UPDATE candidates SET organization_id = $2, business_unit_id = $2 WHERE id = $1",
            w.b1.as_uuid(),
        ),
        (
            "UPDATE candidates SET organization_id = $2 WHERE id = $1",
            w.b.as_uuid(),
        ),
    ] {
        let err = attempt(sql, w.in_a1, other).await.unwrap_err();
        assert!(err.starts_with("23000: "), "{sql}: {err}");
    }

    // A candidate whose unit belongs to another organization is rejected.
    let err = attempt(
        "INSERT INTO candidates (id, organization_id, business_unit_id, full_name, email,
             created_by, last_activity_at, retention_until, created_at)
         VALUES ($1, '00000000-0000-0000-0000-000000000000'::uuid, $2, 'X', 'x@example.com',
             '{\"kind\":\"user\",\"id\":\"x\"}', now(), now(), now())",
        CandidateId::new(),
        w.b1.as_uuid(),
    )
    .await
    .unwrap_err();
    assert!(err.starts_with("23503: "), "{err}");

    testing::anonymize_candidate(&pool, w.in_a2, later()).await;
    let err = attempt(
        "UPDATE candidates SET anonymized_at = NULL WHERE id = $1 AND $2::uuid IS NOT NULL",
        w.in_a2,
        uuid::Uuid::nil(),
    )
    .await
    .unwrap_err();
    assert!(err.starts_with("23000: "), "{err}");

    // Without anonymization, the name and email cannot be null.
    let err = attempt(
        "UPDATE candidates SET email = NULL WHERE id = $1 AND $2::uuid IS NOT NULL",
        w.in_a1,
        uuid::Uuid::nil(),
    )
    .await
    .unwrap_err();
    assert!(err.starts_with("23514: "), "{err}");
}

#[tokio::test]
async fn pages_follow_each_other_without_gaps_or_repeats() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let w = world(&pool).await;
    // Many candidates created at the same instant, so the ID breaks the ties, and some later.
    let mut expected = vec![w.in_a1];
    for n in 0..23 {
        let at = if n % 3 == 0 { later() } else { now() };
        expected.push(
            testing::insert_candidate(
                &pool,
                w.a,
                w.a1,
                w.a_user,
                "Same Time",
                &format!("p{n}@example.com"),
                at,
            )
            .await,
        );
    }
    let anonymized = expected[5];
    testing::anonymize_candidate(&pool, anonymized, later()).await;

    for include_anonymized in [false, true] {
        let mut seen = Vec::new();
        let mut after: Option<ListCursor> = None;
        loop {
            let mut tx = testing::tenant_tx(&pool, w.a).await;
            let page = repo::candidates::list(&mut tx, w.a1, include_anonymized, after, 4)
                .await
                .unwrap();
            tx.commit().await.unwrap();
            assert!(page.len() <= 4);
            let Some(last) = page.last() else { break };
            after = Some(ListCursor::decode(&last.cursor().encode()).unwrap());
            seen.extend(page.iter().map(|c| (c.created_at, c.id)));
        }
        let mut want: Vec<_> = {
            let mut tx = testing::tenant_tx(&pool, w.a).await;
            let mut all = Vec::new();
            for id in &expected {
                let c = repo::candidates::get(&mut tx, w.a1, *id)
                    .await
                    .unwrap()
                    .unwrap();
                if include_anonymized || !c.is_anonymized() {
                    all.push((c.created_at, c.id));
                }
            }
            tx.commit().await.unwrap();
            all
        };
        want.sort();
        want.reverse();
        assert_eq!(seen, want, "include_anonymized={include_anonymized}");
    }
}
