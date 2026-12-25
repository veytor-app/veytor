//! ADR 0012 section 5 (ATS-007 C5): `consent_notice_minimums`, the `talvoro_consent_active`
//! SQL predicate, and the guard's one definition of the effective minimum.
//!
//! - A parity property test compares the SQL predicate and `require_active_consent` on
//!   generated ledger histories, for each case and purpose.
//! - The six conditions of the predicate are each tested on their own.
//! - A mixed-version startup test installs a pack minimum of 2 and one of 3, in both orders.
//! - A cross-tenant call is false, and the reference table is shared, not tenant data.
//! - A schema test checks the table, its grants, and the function's shape.
//!
//! A raised minimum is one global row: this binary runs in the `consent-minimums` nextest group.

use std::sync::atomic::{AtomicU32, Ordering};

use ats_core::auth::OrgRole;
use ats_core::country_packs::{CountryCode, Purpose};
use ats_core::db;
use ats_core::ids::{BusinessUnitId, CandidateId, ConsentId, OrganizationId};
use ats_core::privacy::consents::ConsentAction;
use ats_core::privacy::guard::{ConsentError, require_active_consent};
use ats_core::privacy::notice_minimums::{install_notice_minimums, pack_min_notice_version};
use ats_core::repo;
use ats_core::testing::ai_feature::append_consent;
use ats_core::testing::notice_minimums::{RaisedMinimum, raised_min_notice_version};
use ats_core::testing::{self, TestDatabase};
use jiff::{SignedDuration, Timestamp};
use proptest::prelude::*;
use proptest::test_runner::{Config, TestRunner};
use sqlx::PgPool;

fn now() -> Timestamp {
    "2026-12-07T09:00:00Z".parse().unwrap()
}

fn us() -> CountryCode {
    CountryCode::parse("US").expect("US is a country")
}

/// A migrated throwaway database. Every test gets its own, so a raised minimum never leaks
/// into another one.
async fn database() -> (TestDatabase, PgPool) {
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    (test_db, pool)
}

/// The SQL predicate of ADR 0012 section 5 for one grant (none: `NULL`), in a transaction
/// scoped to `org` as a `TenantTx` scopes one, and with `p_org` set to it.
async fn sql_active(
    pool: &PgPool,
    org: OrganizationId,
    unit: BusinessUnitId,
    candidate: CandidateId,
    purpose: Purpose,
    grant: Option<ConsentId>,
    at: Timestamp,
) -> bool {
    sql_active_as(pool, org, org, unit, candidate, purpose, grant, at).await
}

/// [`sql_active`] with the session organization (`session`) and the organization the predicate
/// is asked about (`p_org`) chosen separately.
#[allow(clippy::too_many_arguments)]
async fn sql_active_as(
    pool: &PgPool,
    session: OrganizationId,
    p_org: OrganizationId,
    unit: BusinessUnitId,
    candidate: CandidateId,
    purpose: Purpose,
    grant: Option<ConsentId>,
    at: Timestamp,
) -> bool {
    let mut tx = pool.begin().await.expect("begin");
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(session.to_string())
        .execute(&mut *tx)
        .await
        .expect("scope the transaction");
    let active = sqlx::query_scalar(
        "SELECT talvoro_consent_active($1, $2, $3, $4, $5, to_timestamp($6::float8 / 1000000))",
    )
    .bind(p_org.as_uuid())
    .bind(unit.as_uuid())
    .bind(candidate.as_uuid())
    .bind(purpose.as_str())
    .bind(grant.map(|id| id.as_uuid()))
    .bind(at.as_microsecond())
    .fetch_one(&mut *tx)
    .await
    .expect("call the predicate");
    tx.commit().await.expect("commit");
    active
}

/// The guard's answer for the same pair and instant.
async fn guard_active(
    pool: &PgPool,
    org: OrganizationId,
    unit: BusinessUnitId,
    candidate: CandidateId,
    purpose: Purpose,
    at: Timestamp,
) -> Result<ConsentId, ConsentError> {
    let mut tx = testing::tenant_tx(pool, org).await;
    let result = require_active_consent(&mut tx, unit, candidate, purpose, at)
        .await
        .map(|proof| proof.consent_id());
    tx.commit().await.expect("commit");
    result
}

/// The stored minimum of `country` and `purpose`.
async fn stored_minimum(pool: &PgPool, country: CountryCode, purpose: Purpose) -> Option<i32> {
    sqlx::query_scalar(
        "SELECT min_version FROM consent_notice_minimums
         WHERE country_code = $1 AND purpose = $2",
    )
    .bind(country.as_str())
    .bind(purpose.as_str())
    .fetch_optional(pool)
    .await
    .expect("read the minimum")
}

/// Schedules an erasure request of the candidate, as a legal hold does.
async fn schedule_erasure(
    pool: &PgPool,
    org: OrganizationId,
    unit: BusinessUnitId,
    candidate: CandidateId,
    at: Timestamp,
) {
    let mut tx = pool.begin().await.expect("begin");
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(org.to_string())
        .execute(&mut *tx)
        .await
        .expect("scope the transaction");
    sqlx::query(
        "INSERT INTO privacy_requests (id, organization_id, business_unit_id, candidate_id,
             kind, status, requested_by, due_at, execute_after, created_at)
         VALUES (gen_random_uuid(), $1, $2, $3, 'erasure', 'scheduled', 'candidate',
             to_timestamp($4::float8 / 1000000), to_timestamp($4::float8 / 1000000),
             to_timestamp($4::float8 / 1000000))",
    )
    .bind(org.as_uuid())
    .bind(unit.as_uuid())
    .bind(candidate.as_uuid())
    .bind(at.as_microsecond())
    .execute(&mut *tx)
    .await
    .expect("insert the scheduled erasure");
    tx.commit().await.expect("commit");
}

// ---------------------------------------------------------------------------------------------
// The parity property test.
// ---------------------------------------------------------------------------------------------

/// A change to the ledger, the policy, the candidate, or the clock, for one purpose.
#[derive(Debug, Clone, Copy)]
enum Change {
    Grant {
        version: u32,
        expires_in: Option<i64>,
    },
    Withdraw,
    Expire,
    RaiseMin(u32),
    Advance(i64),
    Anonymize,
    ScheduleErasure,
}

fn change() -> impl Strategy<Value = Change> {
    prop_oneof![
        4 => (1u32..=3, prop::option::of(1i64..120))
            .prop_map(|(version, expires_in)| Change::Grant { version, expires_in }),
        2 => Just(Change::Withdraw),
        1 => Just(Change::Expire),
        1 => (1u32..=3).prop_map(Change::RaiseMin),
        2 => (1i64..90).prop_map(Change::Advance),
        1 => Just(Change::Anonymize),
        1 => Just(Change::ScheduleErasure),
    ]
}

/// A case: the purpose it decides, and its history.
fn case() -> impl Strategy<Value = (Purpose, Vec<Change>)> {
    (
        prop::sample::select(Purpose::ALL.to_vec()),
        prop::collection::vec(change(), 1..20),
    )
}

async fn run_case(pool: &PgPool, (purpose, changes): (Purpose, Vec<Change>), n: u32) {
    let (org, unit) = testing::create_organization(pool, &format!("pred-{n}")).await;
    let user = testing::insert_user(
        pool,
        org,
        &format!("owner-{n}@pred.test"),
        OrgRole::Owner,
        None,
    )
    .await;
    let candidate = testing::insert_candidate(
        pool,
        org,
        unit,
        user,
        "Ana Souza",
        &format!("ana-{n}@pred.test"),
        now(),
    )
    .await;
    // The set-based form sees more than one pair: a unit of another country with its own
    // candidate, and another organization.
    let second_unit = testing::create_business_unit(pool, org, "Berlin").await;
    let second = testing::insert_candidate(
        pool,
        org,
        second_unit,
        user,
        "Bo Braun",
        &format!("bo-{n}@pred.test"),
        now(),
    )
    .await;
    let (other_org, other_unit) =
        testing::create_organization(pool, &format!("pred-other-{n}")).await;
    let other_user = testing::insert_user(
        pool,
        other_org,
        &format!("owner-other-{n}@pred.test"),
        OrgRole::Owner,
        None,
    )
    .await;
    let other = testing::insert_candidate(
        pool,
        other_org,
        other_unit,
        other_user,
        "Cy Lee",
        &format!("cy-{n}@pred.test"),
        now(),
    )
    .await;
    let mut pairs = [
        Pair::new(org, unit, candidate),
        Pair::new(org, second_unit, second),
        Pair::new(other_org, other_unit, other),
    ];
    let mut clock = now();
    let mut raised: Option<RaisedMinimum> = None;
    let mut anonymized = false;
    let mut erased = false;
    // Every grant of the pair, oldest first, to try a replaced one on the predicate.
    let mut grants: Vec<ConsentId> = Vec::new();

    for change in changes {
        match change {
            Change::Grant {
                version,
                expires_in,
            } => {
                // A talent pool grant always has an expiry (the ledger's check).
                let expires_in = match (purpose, expires_in) {
                    (Purpose::TalentPool, None) => Some(3600),
                    _ => expires_in,
                };
                let expires_at = expires_in
                    .map(|secs| clock.checked_add(SignedDuration::from_secs(secs)).unwrap());
                for pair in &mut pairs {
                    let row = append_consent(
                        pool,
                        pair.org,
                        pair.unit,
                        pair.candidate,
                        purpose,
                        ConsentAction::Granted,
                        version,
                        expires_at,
                        clock,
                    )
                    .await;
                    pair.grants.push(row.id);
                }
                grants = pairs[0].grants.clone();
            }
            Change::Withdraw | Change::Expire => {
                let action = if matches!(change, Change::Withdraw) {
                    ConsentAction::Withdrawn
                } else {
                    ConsentAction::Expired
                };
                // The other organization keeps its grants, so its rows stay there to be hidden.
                for pair in &pairs[..2] {
                    append_consent(
                        pool,
                        pair.org,
                        pair.unit,
                        pair.candidate,
                        purpose,
                        action,
                        1,
                        None,
                        clock,
                    )
                    .await;
                }
            }
            Change::RaiseMin(version) => match &raised {
                Some(guard) => guard.raise(pool, version).await,
                None => {
                    raised = Some(raised_min_notice_version(pool, us(), purpose, version).await);
                }
            },
            Change::Advance(secs) => {
                clock = clock.checked_add(SignedDuration::from_secs(secs)).unwrap();
            }
            Change::Anonymize if !anonymized => {
                testing::anonymize_candidate(pool, candidate, clock).await;
                anonymized = true;
            }
            Change::Anonymize => {}
            Change::ScheduleErasure if !erased => {
                schedule_erasure(pool, org, unit, candidate, clock).await;
                erased = true;
            }
            Change::ScheduleErasure => {}
        }
        compare(pool, org, unit, candidate, purpose, &grants, clock).await;
        compare_sets(pool, &pairs, purpose, clock).await;
    }
}

/// One candidate with the grants recorded for them.
struct Pair {
    org: OrganizationId,
    unit: BusinessUnitId,
    candidate: CandidateId,
    grants: Vec<ConsentId>,
}

impl Pair {
    fn new(org: OrganizationId, unit: BusinessUnitId, candidate: CandidateId) -> Self {
        Self {
            org,
            unit,
            candidate,
            grants: Vec::new(),
        }
    }
}

/// `veytor_active_consents` for `p_org` and `units`, in a transaction scoped to `session`.
async fn sql_active_set(
    pool: &PgPool,
    session: OrganizationId,
    p_org: OrganizationId,
    units: &[BusinessUnitId],
    at: Timestamp,
) -> Vec<(uuid::Uuid, uuid::Uuid, String)> {
    let mut tx = pool.begin().await.expect("begin");
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(session.to_string())
        .execute(&mut *tx)
        .await
        .expect("scope the transaction");
    let rows = sqlx::query_as(
        "SELECT business_unit_id, candidate_id, purpose
         FROM veytor_active_consents($1, $2, to_timestamp($3::float8 / 1000000))
         ORDER BY 1, 2, 3",
    )
    .bind(p_org.as_uuid())
    .bind(units.iter().map(|unit| unit.as_uuid()).collect::<Vec<_>>())
    .bind(at.as_microsecond())
    .fetch_all(&mut *tx)
    .await
    .expect("call the set-based form");
    tx.commit().await.expect("commit");
    rows
}

/// The set-based form returns exactly the pairs for which the predicate is true for some grant,
/// of the units asked for, and nothing of another organization.
async fn compare_sets(pool: &PgPool, pairs: &[Pair; 3], purpose: Purpose, at: Timestamp) {
    let [first, second, other] = pairs;
    let org = first.org;
    let mut expected = Vec::new();
    for pair in [first, second] {
        for grant in &pair.grants {
            let grant = Some(*grant);
            if sql_active(pool, org, pair.unit, pair.candidate, purpose, grant, at).await {
                expected.push((
                    pair.unit.as_uuid(),
                    pair.candidate.as_uuid(),
                    purpose.as_str().to_owned(),
                ));
            }
        }
    }
    expected.sort();
    let both = [first.unit, second.unit, other.unit];
    assert_eq!(
        sql_active_set(pool, org, org, &both, at).await,
        expected,
        "{purpose} at {at}: every unit"
    );
    for pair in [first, second] {
        let of_unit: Vec<_> = expected
            .iter()
            .filter(|row| row.0 == pair.unit.as_uuid())
            .cloned()
            .collect();
        assert_eq!(
            sql_active_set(pool, org, org, &[pair.unit], at).await,
            of_unit,
            "{purpose} at {at}: one unit"
        );
    }
    assert!(
        sql_active_set(pool, org, other.org, &[other.unit], at)
            .await
            .is_empty(),
        "{purpose} at {at}: another organization"
    );
}

/// The SQL predicate and the guard agree on the pair's latest row; a replaced grant is never
/// active for the predicate.
async fn compare(
    pool: &PgPool,
    org: OrganizationId,
    unit: BusinessUnitId,
    candidate: CandidateId,
    purpose: Purpose,
    grants: &[ConsentId],
    at: Timestamp,
) {
    let mut tx = testing::tenant_tx(pool, org).await;
    let latest = repo::privacy_consents::latest(&mut tx, unit, candidate, purpose)
        .await
        .expect("the pair's latest row");
    tx.commit().await.expect("commit");
    let latest_id = latest.as_ref().map(|row| row.id);
    let sql = sql_active(pool, org, unit, candidate, purpose, latest_id, at).await;
    let guard = require_active_consent(
        &mut testing::tenant_tx(pool, org).await,
        unit,
        candidate,
        purpose,
        at,
    )
    .await;
    assert_eq!(
        sql,
        guard.is_ok(),
        "{purpose} at {at}: the latest row {latest:?} decides differently"
    );
    if let Ok(proof) = guard {
        assert_eq!(Some(proof.consent_id()), latest_id);
    }
    // The same predicate on a grant that a later row replaced is false.
    if let Some(older) = grants.iter().rev().find(|id| Some(**id) != latest_id) {
        assert!(
            !sql_active(pool, org, unit, candidate, purpose, Some(*older), at).await,
            "{purpose} at {at}: a replaced grant is active"
        );
    }
}

#[test]
fn the_sql_predicate_and_the_guard_decide_alike() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (_test_db, pool) = runtime.block_on(database());
    let mut runner = TestRunner::new(Config {
        cases: 24,
        failure_persistence: None,
        ..Config::default()
    });
    let counter = AtomicU32::new(0);
    let result = runner.run(&case(), |case| {
        let n = counter.fetch_add(1, Ordering::SeqCst);
        runtime.block_on(run_case(&pool, case, n));
        Ok(())
    });
    if let Err(err) = result {
        panic!("{err}");
    }
}

// ---------------------------------------------------------------------------------------------
// The six conditions.
// ---------------------------------------------------------------------------------------------

/// A candidate of `unit` with one grant at `version`, and the grant's ID.
async fn candidate_with_grant(
    pool: &PgPool,
    org: OrganizationId,
    unit: BusinessUnitId,
    version: u32,
    email: &str,
    at: Timestamp,
) -> (CandidateId, ConsentId) {
    let user =
        testing::insert_user(pool, org, &format!("user-{email}"), OrgRole::Owner, None).await;
    let candidate = testing::insert_candidate(pool, org, unit, user, "Ana Souza", email, at).await;
    let grant = append_consent(
        pool,
        org,
        unit,
        candidate,
        Purpose::AiScoring,
        ConsentAction::Granted,
        version,
        None,
        at,
    )
    .await;
    (candidate, grant.id)
}

#[tokio::test]
async fn the_predicate_requires_all_six_conditions() {
    let (_test_db, pool) = database().await;
    let at = now();
    let (org, unit) = testing::create_organization(&pool, "six").await;

    // The baseline: all six hold.
    let (candidate, grant) = candidate_with_grant(&pool, org, unit, 1, "a@six.test", at).await;
    assert!(
        sql_active(
            &pool,
            org,
            unit,
            candidate,
            Purpose::AiScoring,
            Some(grant),
            at
        )
        .await
    );

    // 1. p_grant is a `granted` row: a withdrawal row is never active.
    let (candidate, _) = candidate_with_grant(&pool, org, unit, 1, "b@six.test", at).await;
    let withdrawn = append_consent(
        &pool,
        org,
        unit,
        candidate,
        Purpose::AiScoring,
        ConsentAction::Withdrawn,
        1,
        None,
        at,
    )
    .await;
    assert!(
        !sql_active(
            &pool,
            org,
            unit,
            candidate,
            Purpose::AiScoring,
            Some(withdrawn.id),
            at
        )
        .await
    );

    // 2. It is the latest row: a grant followed by a withdrawal is not.
    let (candidate, grant) = candidate_with_grant(&pool, org, unit, 1, "c@six.test", at).await;
    append_consent(
        &pool,
        org,
        unit,
        candidate,
        Purpose::AiScoring,
        ConsentAction::Withdrawn,
        1,
        None,
        at,
    )
    .await;
    assert!(
        !sql_active(
            &pool,
            org,
            unit,
            candidate,
            Purpose::AiScoring,
            Some(grant),
            at
        )
        .await
    );

    // 3. It has not expired at p_at; the expiry instant itself is expired.
    let (candidate, _) = candidate_with_grant(&pool, org, unit, 1, "d@six.test", at).await;
    let expires_at = at.checked_add(SignedDuration::from_secs(60)).unwrap();
    let expiring = append_consent(
        &pool,
        org,
        unit,
        candidate,
        Purpose::AiScoring,
        ConsentAction::Granted,
        1,
        Some(expires_at),
        at,
    )
    .await;
    assert!(
        sql_active(
            &pool,
            org,
            unit,
            candidate,
            Purpose::AiScoring,
            Some(expiring.id),
            at
        )
        .await
    );
    assert!(
        !sql_active(
            &pool,
            org,
            unit,
            candidate,
            Purpose::AiScoring,
            Some(expiring.id),
            expires_at
        )
        .await
    );

    // 4. The notice version is at least the minimum of the unit's country and the purpose.
    let country = us();
    let pack = pack_min_notice_version(country, Purpose::AiScoring);
    let (candidate, grant) =
        candidate_with_grant(&pool, org, unit, pack + 1, "e@six.test", at).await;
    let (below, below_grant) = candidate_with_grant(&pool, org, unit, pack, "f@six.test", at).await;
    let raised = raised_min_notice_version(&pool, country, Purpose::AiScoring, pack + 1).await;
    assert!(
        sql_active(
            &pool,
            org,
            unit,
            candidate,
            Purpose::AiScoring,
            Some(grant),
            at
        )
        .await
    );
    assert!(
        !sql_active(
            &pool,
            org,
            unit,
            below,
            Purpose::AiScoring,
            Some(below_grant),
            at
        )
        .await
    );
    drop(raised);

    // 5. The candidate is not anonymized.
    let (candidate, grant) = candidate_with_grant(&pool, org, unit, 1, "g@six.test", at).await;
    testing::anonymize_candidate(&pool, candidate, at).await;
    assert!(
        !sql_active(
            &pool,
            org,
            unit,
            candidate,
            Purpose::AiScoring,
            Some(grant),
            at
        )
        .await
    );

    // 6. No scheduled erasure of the candidate.
    let (candidate, grant) = candidate_with_grant(&pool, org, unit, 1, "h@six.test", at).await;
    schedule_erasure(&pool, org, unit, candidate, at).await;
    assert!(
        !sql_active(
            &pool,
            org,
            unit,
            candidate,
            Purpose::AiScoring,
            Some(grant),
            at
        )
        .await
    );
}

// ---------------------------------------------------------------------------------------------
// Mixed-version startup.
// ---------------------------------------------------------------------------------------------

/// Starts two processes with pack minimums `first` then `second` for US and ai_scoring, and
/// checks the table and both decisions on a version-2 grant.
async fn run_startup_order(first: u32, second: u32) {
    let (_test_db, pool) = database().await;
    let at = now();
    let (org, unit) = testing::create_organization(&pool, "mixed").await;
    let (candidate, grant) =
        candidate_with_grant(&pool, org, unit, 2, "mixed@startup.test", at).await;

    install_notice_minimums(&pool, &[(us(), Purpose::AiScoring, first)])
        .await
        .expect("the first process starts");
    if first <= 2 {
        assert!(
            sql_active(
                &pool,
                org,
                unit,
                candidate,
                Purpose::AiScoring,
                Some(grant),
                at
            )
            .await,
            "a minimum of {first} accepts a version-2 grant"
        );
    }
    install_notice_minimums(&pool, &[(us(), Purpose::AiScoring, second)])
        .await
        .expect("the second process starts");
    assert_eq!(
        stored_minimum(&pool, us(), Purpose::AiScoring).await,
        Some(3),
        "{first} then {second}"
    );
    assert!(
        !sql_active(
            &pool,
            org,
            unit,
            candidate,
            Purpose::AiScoring,
            Some(grant),
            at
        )
        .await,
        "{first} then {second}: the predicate rejects version 2"
    );
    assert!(
        guard_active(&pool, org, unit, candidate, Purpose::AiScoring, at)
            .await
            .is_err(),
        "{first} then {second}: the guard rejects version 2"
    );
}

#[tokio::test]
async fn a_process_raises_a_minimum_and_never_lowers_it() {
    run_startup_order(2, 3).await;
    run_startup_order(3, 2).await;
}

// ---------------------------------------------------------------------------------------------
// Tenant isolation.
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn the_predicate_is_false_across_tenants() {
    let (_test_db, pool) = database().await;
    let at = now();
    let (a, a_unit) = testing::create_organization(&pool, "tenant-a").await;
    let (b, b_unit) = testing::create_organization(&pool, "tenant-b").await;
    let (a_candidate, a_grant) =
        candidate_with_grant(&pool, a, a_unit, 1, "a@tenant.test", at).await;
    let (b_candidate, b_grant) =
        candidate_with_grant(&pool, b, b_unit, 1, "b@tenant.test", at).await;

    assert!(
        sql_active(
            &pool,
            a,
            a_unit,
            a_candidate,
            Purpose::AiScoring,
            Some(a_grant),
            at
        )
        .await
    );
    // Another organization's candidate and grant, named in full, from A's session: false.
    assert!(
        !sql_active_as(
            &pool,
            a,
            b,
            b_unit,
            b_candidate,
            Purpose::AiScoring,
            Some(b_grant),
            at
        )
        .await
    );
    // And the session organization with the other's candidate and grant: false.
    assert!(
        !sql_active(
            &pool,
            a,
            b_unit,
            b_candidate,
            Purpose::AiScoring,
            Some(b_grant),
            at
        )
        .await
    );
    // The guard does not find the candidate at all.
    let mut tx = testing::tenant_tx(&pool, a).await;
    assert!(matches!(
        require_active_consent(&mut tx, b_unit, b_candidate, Purpose::AiScoring, at).await,
        Err(ConsentError::NotFound)
    ));
    tx.commit().await.expect("commit");
}

/// The reference table holds no tenant data: a row written in one organization's transaction
/// is read outside it, and there is no policy in between (the schema test asserts none).
#[tokio::test]
async fn the_reference_table_is_shared_and_has_no_row_level_security() {
    let (_test_db, pool) = database().await;
    let (a, _) = testing::create_organization(&pool, "ref-a").await;
    let mut tx = testing::tenant_tx(&pool, a).await;
    testing::try_execute(
        &mut tx,
        "INSERT INTO consent_notice_minimums (country_code, purpose, min_version)
         SELECT 'US', 'talent_pool', 4 WHERE $1::uuid IS NOT NULL",
        uuid::Uuid::nil(),
        uuid::Uuid::nil(),
    )
    .await
    .expect("insert in a tenant transaction");
    tx.commit().await.expect("commit");
    assert_eq!(
        stored_minimum(&pool, us(), Purpose::TalentPool).await,
        Some(4),
        "readable outside the tenant transaction"
    );
}

// ---------------------------------------------------------------------------------------------
// The schema and the serving role.
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn the_reference_table_and_the_predicate_are_what_the_adr_says() {
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    // A serving role gets its baseline grants from ALTER DEFAULT PRIVILEGES
    // (docs/deployment/database.md); pg_monitor stands in for it (the test role cannot create
    // roles).
    sqlx::query(
        "ALTER DEFAULT PRIVILEGES GRANT SELECT, INSERT, UPDATE, DELETE ON TABLES TO pg_monitor",
    )
    .execute(&pool)
    .await
    .expect("default privileges for the serving role");
    db::migrate(&pool).await.expect("migrate");

    let columns: Vec<String> = sqlx::query_scalar(
        "SELECT column_name::text FROM information_schema.columns
         WHERE table_schema = 'public' AND table_name = 'consent_notice_minimums'
         ORDER BY ordinal_position",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(columns, ["country_code", "purpose", "min_version"]);
    let key: Vec<String> = sqlx::query_scalar(
        "SELECT a.attname::text FROM pg_index i
         JOIN pg_attribute a ON a.attrelid = i.indrelid AND a.attnum = ANY(i.indkey)
         WHERE i.indrelid = 'consent_notice_minimums'::regclass AND i.indisprimary
         ORDER BY a.attnum",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(key, ["country_code", "purpose"]);

    // No row-level security: it holds no tenant data, so the tenancy schema test needs no
    // exemption for it.
    let (enabled, forced): (bool, bool) = sqlx::query_as(
        "SELECT relrowsecurity, relforcerowsecurity FROM pg_class
         WHERE oid = 'consent_notice_minimums'::regclass",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(!enabled && !forced);

    // The serving role reads, raises, and inserts a minimum, and never deletes or truncates one.
    for (privilege, allowed) in [
        ("SELECT", true),
        ("INSERT", true),
        ("UPDATE", true),
        ("DELETE", false),
        ("TRUNCATE", false),
    ] {
        let held: bool = sqlx::query_scalar("SELECT has_table_privilege('pg_monitor', $1, $2)")
            .bind("consent_notice_minimums")
            .bind(privilege)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(held, allowed, "{privilege}");
    }

    // The predicate: SECURITY INVOKER (the default), STABLE, PARALLEL SAFE, boolean.
    let (security_definer, volatility, parallel, returns_boolean): (bool, String, String, bool) =
        sqlx::query_as(
            "SELECT prosecdef, provolatile::text, proparallel::text,
                    prorettype = 'boolean'::regtype
             FROM pg_proc
             WHERE oid = 'talvoro_consent_active(uuid, uuid, uuid, text, uuid, timestamptz)'::regprocedure",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(!security_definer, "SECURITY INVOKER");
    assert_eq!(volatility, "s", "STABLE");
    assert_eq!(parallel, "s", "PARALLEL SAFE");
    assert!(returns_boolean);

    // The set-based form keeps the same shape and has no `SET`, so PostgreSQL inlines it.
    let (security_definer, volatility, parallel, strict, settings): (
        bool,
        String,
        String,
        bool,
        Option<Vec<String>>,
    ) = sqlx::query_as(
        "SELECT prosecdef, provolatile::text, proparallel::text, proisstrict, proconfig
         FROM pg_proc
         WHERE oid = 'veytor_active_consents(uuid, uuid[], timestamptz)'::regprocedure",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(!security_definer && !strict && settings.is_none());
    assert_eq!((volatility.as_str(), parallel.as_str()), ("s", "s"));
    let plan: Vec<String> = sqlx::query_scalar(
        "EXPLAIN SELECT * FROM veytor_active_consents('00000000-0000-0000-0000-000000000000', ARRAY[]::uuid[], now())",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert!(
        !plan.iter().any(|line| line.contains("Function Scan")),
        "{plan:#?}"
    );

    pool.close().await;
}
