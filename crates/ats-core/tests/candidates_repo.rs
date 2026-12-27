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
use ats_core::repo::candidates::{CreatedBy, HolderKeys, KeyHolder, KeySet, WriteError};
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
        postal_code: None,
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

    // get and its locking forms: only the named candidate of the named unit of the organization.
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
        let shared = repo::candidates::get_for_share(&mut tx, unit, id)
            .await
            .unwrap();
        assert_eq!(
            shared.map(|c| c.id),
            found.then_some(id),
            "get_for_share {unit} {id}"
        );
        let many = repo::candidates::get_many_for_update(&mut tx, unit, &[id.as_uuid()])
            .await
            .unwrap();
        assert_eq!(
            many.first().map(|c| c.id),
            found.then_some(id),
            "get_many_for_update {unit} {id}"
        );
        let unlocked = repo::candidates::get_many(&mut tx, unit, &[id.as_uuid()])
            .await
            .unwrap();
        assert_eq!(
            unlocked.first().map(|c| c.id),
            found.then_some(id),
            "get_many {unit} {id}"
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
            &ats_core::testing::digest_keys(),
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
        &ats_core::testing::digest_keys(),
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
        &ats_core::testing::digest_keys(),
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

    // conflicts: the other candidates of the unit that hold a key, never another unit's or
    // organization's, whose rows hold the same email.
    let mut tx = open(w.a).await;
    let found = repo::candidates::conflicts(
        &mut tx,
        w.a1,
        None,
        KeySet {
            email: Some("renamed@example.com"),
            phone: None,
            tax_id_digests: &[],
            linkedin_url: None,
        },
    )
    .await
    .unwrap();
    let except_self = repo::candidates::conflicts(
        &mut tx,
        w.a1,
        Some(w.in_a1),
        KeySet {
            email: Some("renamed@example.com"),
            phone: None,
            tax_id_digests: &[],
            linkedin_url: None,
        },
    )
    .await
    .unwrap();
    // conflicts_of answers each key set as conflicts does, and a set with no key with nobody.
    let keys = ats_core::testing::digest_keys();
    let phone = "+5511987654321";
    let digest = || keys.tax_id_digest(w.a, "cpf", "39053344705");
    let with_keys = |name: &str, email: &str, linkedin_url: Option<&str>| ValidCandidate {
        phone: Some(phone.to_owned()),
        tax_id: Some(ats_core::candidates::StoredTaxId {
            kind: "cpf".to_owned(),
            digest: digest(),
        }),
        linkedin_url: linkedin_url.map(str::to_owned),
        ..candidate(name, email, Some("DE"))
    };
    let asked = |except, linkedin_url| HolderKeys {
        except,
        phone: None,
        tax_id_digest: None,
        linkedin_url,
    };
    repo::candidates::update(
        &mut tx,
        &ats_core::testing::digest_keys(),
        w.a1,
        w.in_a1,
        &with_keys(
            "Renamed",
            "renamed@example.com",
            Some("https://www.linkedin.com/in/held"),
        ),
        later(),
        later(),
    )
    .await
    .unwrap();
    // Another unit holds the same phone and tax ID, so a lost unit filter shows.
    repo::candidates::update(
        &mut tx,
        &keys,
        w.a2,
        w.in_a2,
        &with_keys("Sibling", "sibling@example.com", None),
        later(),
        later(),
    )
    .await
    .unwrap()
    .expect("the sibling holds the keys");
    let held = Some("https://www.linkedin.com/in/held");
    let sets = repo::candidates::conflicts_of(
        &mut tx,
        w.a1,
        &[
            asked(w.in_a2, held),
            asked(w.in_a2, None),
            asked(w.in_a1, held),
            asked(w.in_b1, held),
            HolderKeys {
                phone: Some(phone),
                ..asked(w.in_b1, None)
            },
            HolderKeys {
                tax_id_digest: Some(digest()),
                ..asked(w.in_b1, None)
            },
        ],
    )
    .await
    .unwrap();
    let elsewhere = repo::candidates::conflicts_of(&mut tx, w.b1, &[asked(w.in_a2, held)])
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let holder = vec![KeyHolder {
        key: KeyKind::LinkedinUrl,
        candidate_id: w.in_a1,
    }];
    let held_by = |key| {
        vec![KeyHolder {
            key,
            candidate_id: w.in_a1,
        }]
    };
    assert_eq!(
        sets,
        [
            holder.clone(),
            Vec::new(),
            Vec::new(),
            holder,
            held_by(KeyKind::Phone),
            held_by(KeyKind::TaxId),
        ]
    );
    assert_eq!(elsewhere, [Vec::new()]);
    assert_eq!(
        found,
        vec![KeyHolder {
            key: KeyKind::Email,
            candidate_id: w.in_a1
        }]
    );
    assert!(except_self.is_empty());

    let mut tx = testing::tenant_tx(&pool, w.a).await;
    repo::candidates::set_job_preferences(&mut tx, w.a1, w.in_a1, &Default::default())
        .await
        .unwrap();
    tx.commit().await.unwrap();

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
        &ats_core::testing::digest_keys(),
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
        &ats_core::testing::digest_keys(),
        w.a1,
        CandidateId::new(),
        &candidate("Other", "other@example.com", None),
        CreatedBy::User(w.a_user),
        now(),
        later(),
    )
    .await
    .unwrap();
    let err = repo::candidates::update(
        &mut tx,
        &ats_core::testing::digest_keys(),
        w.a1,
        other.id,
        &duplicate,
        later(),
        later(),
    )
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
        &ats_core::testing::digest_keys(),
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
        repo::candidates::update(
            &mut tx,
            &ats_core::testing::digest_keys(),
            w.a1,
            w.in_a1,
            &duplicate,
            later(),
            later()
        )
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

fn tax_id(country: &str, kind: &str, value: &str) -> ValidCandidate {
    validate(
        CandidateDraft {
            tax_id: Some(ats_core::candidates::TaxIdInput::Value {
                kind: kind.to_owned(),
                value: value.to_owned(),
            }),
            country_code: Some(country.to_owned()),
            ..draft("Tax Holder")
        },
        &ValidationContext {
            organization: OrganizationId::from_uuid(uuid::Uuid::nil()),
            unit_country: CountryCode::parse("BR").unwrap(),
            keys: &testing::digest_keys(),
        },
    )
    .unwrap()
}

#[tokio::test]
async fn a_candidate_holds_each_key_alone_and_each_is_unique_per_unit() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let w = world(&pool).await;
    let keys = [
        (
            KeyKind::Phone,
            valid(CandidateDraft {
                phone: Some("+55 11 98765-4321".to_owned()),
                ..draft("Only Phone")
            }),
        ),
        (
            KeyKind::LinkedinUrl,
            valid(CandidateDraft {
                linkedin_url: Some("https://br.linkedin.com/in/Only-Profile/".to_owned()),
                postal_code: None,
                ..draft("Only Profile")
            }),
        ),
        (
            KeyKind::TaxId,
            // Each organization has its own digest key, so a test digest is compared in one.
            tax_id("BR", "cpf", "390.533.447-05"),
        ),
    ];
    for (kind, candidate) in &keys {
        assert!(candidate.email.is_none(), "{kind:?} has no email");
        let mut tx = testing::tenant_tx(&pool, w.a).await;
        let created = repo::candidates::create(
            &mut tx,
            &ats_core::testing::digest_keys(),
            w.a1,
            CandidateId::new(),
            candidate,
            CreatedBy::User(w.a_user),
            now(),
            later(),
        )
        .await
        .unwrap();
        // A live candidate without an email reads as live, and nothing else is "erased".
        let fields = created.fields().expect("a live candidate has fields");
        assert_eq!(&fields, candidate, "{kind:?}");
        assert!(!created.is_anonymized());
        tx.commit().await.unwrap();

        // The same key again in the unit: the unique index of that key fires, and the
        // read-then-write check lists the holder first.
        let mut tx = testing::tenant_tx(&pool, w.a).await;
        let holders = repo::candidates::conflicts(&mut tx, w.a1, None, candidate.into())
            .await
            .unwrap();
        assert_eq!(
            holders,
            vec![KeyHolder {
                key: *kind,
                candidate_id: created.id
            }]
        );
        let err = repo::candidates::create(
            &mut tx,
            &ats_core::testing::digest_keys(),
            w.a1,
            CandidateId::new(),
            candidate,
            CreatedBy::User(w.a_user),
            now(),
            later(),
        )
        .await
        .unwrap_err();
        assert!(
            matches!(err, WriteError::KeyHeld(k) if k == *kind),
            "{err:?}"
        );
        drop(tx);

        // The same key in the sibling unit is another candidate.
        let mut tx = testing::tenant_tx(&pool, w.a).await;
        repo::candidates::create(
            &mut tx,
            &ats_core::testing::digest_keys(),
            w.a2,
            CandidateId::new(),
            candidate,
            CreatedBy::User(w.a_user),
            now(),
            later(),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }
}

#[tokio::test]
async fn a_write_that_collides_on_two_keys_lists_both_holders() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let w = world(&pool).await;
    let by_email = valid(CandidateDraft {
        email: Some("held@example.com".to_owned()),
        ..draft("Email Holder")
    });
    let by_phone = valid(CandidateDraft {
        phone: Some("+14155550123".to_owned()),
        ..draft("Phone Holder")
    });
    let mut ids = Vec::new();
    for candidate in [&by_email, &by_phone] {
        let mut tx = testing::tenant_tx(&pool, w.a).await;
        let created = repo::candidates::create(
            &mut tx,
            &ats_core::testing::digest_keys(),
            w.a1,
            CandidateId::new(),
            candidate,
            CreatedBy::User(w.a_user),
            now(),
            later(),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        ids.push(created.id);
    }
    let both = valid(CandidateDraft {
        email: Some("HELD@example.com".to_owned()),
        phone: Some("(415) 555-0123".to_owned()),
        ..draft("Newcomer")
    });
    let mut tx = testing::tenant_tx(&pool, w.a).await;
    let mut holders = repo::candidates::conflicts(&mut tx, w.a1, None, (&both).into())
        .await
        .unwrap();
    holders.sort();
    let mut expected = vec![
        KeyHolder {
            key: KeyKind::Email,
            candidate_id: ids[0],
        },
        KeyHolder {
            key: KeyKind::Phone,
            candidate_id: ids[1],
        },
    ];
    expected.sort();
    assert_eq!(holders, expected);
    // A candidate does not collide with itself: an update that keeps its own keys is clear.
    let own = repo::candidates::conflicts(&mut tx, w.a1, Some(ids[0]), (&by_email).into())
        .await
        .unwrap();
    assert!(own.is_empty());
}

#[tokio::test]
async fn clearing_one_key_keeps_the_candidate_and_an_email_or_phone_change_ends_its_credentials() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let w = world(&pool).await;
    let both = valid(CandidateDraft {
        email: Some("both@example.com".to_owned()),
        phone: Some("+14155550123".to_owned()),
        ..draft("Both Keys")
    });
    let mut tx = testing::tenant_tx(&pool, w.a).await;
    let created = repo::candidates::create(
        &mut tx,
        &ats_core::testing::digest_keys(),
        w.a1,
        CandidateId::new(),
        &both,
        CreatedBy::User(w.a_user),
        now(),
        later(),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let (_, token) =
        testing::insert_portal_session(&pool, w.a, w.a1, created.id, "s@ats.example.com", now())
            .await;
    drop(token);
    assert_eq!(testing::snapshot(&pool, "portal_sessions").await.len(), 1);

    // Clearing the phone leaves the email, and the session that proved the email.
    let without_phone = ValidCandidate {
        phone: None,
        ..both.clone()
    };
    let mut tx = testing::tenant_tx(&pool, w.a).await;
    let (updated, change) = repo::candidates::update(
        &mut tx,
        &ats_core::testing::digest_keys(),
        w.a1,
        created.id,
        &without_phone,
        later(),
        later(),
    )
    .await
    .unwrap()
    .unwrap();
    tx.commit().await.unwrap();
    assert!(change.phone && !change.email);
    assert_eq!(updated.phone, None);
    assert_eq!(updated.email.as_deref(), Some("both@example.com"));
    assert_eq!(testing::snapshot(&pool, "portal_sessions").await.len(), 1);

    // Changing the email ends the sessions that proved the old one.
    let corrected = ValidCandidate {
        email: Some("corrected@example.com".to_owned()),
        ..without_phone
    };
    let mut tx = testing::tenant_tx(&pool, w.a).await;
    let (_, change) = repo::candidates::update(
        &mut tx,
        &ats_core::testing::digest_keys(),
        w.a1,
        created.id,
        &corrected,
        later(),
        later(),
    )
    .await
    .unwrap()
    .unwrap();
    tx.commit().await.unwrap();
    assert!(change.email && !change.phone);
    assert!(testing::snapshot(&pool, "portal_sessions").await.is_empty());
}

#[tokio::test]
async fn lookup_by_key_is_exact_through_each_normalizer_and_follows_per_key_visibility() {
    use ats_core::candidates::identity::LookupQuery;

    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let w = world(&pool).await;
    let keys = testing::digest_keys();
    let holder = valid(CandidateDraft {
        email: Some("Lookup.Me@example.com".to_owned()),
        phone: Some("+55 11 98765-4321".to_owned()),
        linkedin_url: Some("https://www.linkedin.com/in/lookup-me".to_owned()),
        postal_code: None,
        country_code: Some("BR".to_owned()),
        tax_id: Some(ats_core::candidates::TaxIdInput::Value {
            kind: "cpf".to_owned(),
            value: "390.533.447-05".to_owned(),
        }),
        ..draft("Lookup Me")
    });
    // The tax ID digest is organization-keyed: build the candidate for organization A.
    let holder = ValidCandidate {
        tax_id: Some(ats_core::candidates::StoredTaxId {
            kind: "cpf".to_owned(),
            digest: keys.tax_id_digest(w.a, "cpf", "39053344705"),
        }),
        ..holder
    };
    let mut tx = testing::tenant_tx(&pool, w.a).await;
    let created = repo::candidates::create(
        &mut tx,
        &ats_core::testing::digest_keys(),
        w.a1,
        CandidateId::new(),
        &holder,
        CreatedBy::User(w.a_user),
        now(),
        later(),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let find = |text: &'static str, unit: BusinessUnitId, org: OrganizationId, shown: bool| {
        let pool = pool.clone();
        let keys = keys.clone();
        async move {
            let query = LookupQuery::parse(text, CountryCode::parse("BR").unwrap(), org, &keys);
            let mut tx = testing::tenant_tx(&pool, org).await;
            let found = repo::candidates::lookup_by_key(&mut tx, unit, &query, |_| shown)
                .await
                .unwrap();
            tx.commit().await.unwrap();
            found
        }
    };
    // Each key typed in full, in any usual spelling, finds the candidate through its own key.
    for (text, kind) in [
        (" LOOKUP.me@example.com ", KeyKind::Email),
        ("(11) 98765-4321", KeyKind::Phone),
        ("0055 11 98765 4321", KeyKind::Phone),
        ("http://br.linkedin.com/in/Lookup-Me/", KeyKind::LinkedinUrl),
        ("390.533.447-05", KeyKind::TaxId),
        ("39053344705", KeyKind::TaxId),
    ] {
        let found = find(text, w.a1, w.a, true).await;
        assert!(
            found.contains(&KeyHolder {
                key: kind,
                candidate_id: created.id
            }),
            "{text}: {found:?}"
        );
    }
    // No prefix, partial or near match.
    for text in [
        "lookup.me",
        "lookup.me@example",
        "98765-432",
        "https://www.linkedin.com/in/lookup",
        "390.533.447",
        "",
    ] {
        assert!(find(text, w.a1, w.a, true).await.is_empty(), "{text:?}");
    }
    // Another unit and another organization hold nothing of it.
    assert!(
        find("lookup.me@example.com", w.a2, w.a, true)
            .await
            .is_empty()
    );
    assert!(
        find("lookup.me@example.com", w.b1, w.b, true)
            .await
            .is_empty()
    );
    // A viewer who does not see a key unmasked gets no match for it.
    for text in [
        "lookup.me@example.com",
        "(11) 98765-4321",
        "https://www.linkedin.com/in/lookup-me",
        "390.533.447-05",
    ] {
        assert!(find(text, w.a1, w.a, false).await.is_empty(), "{text}");
    }
}
