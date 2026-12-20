//! ATS-002 I3 criterion 11 (ADR 0010 section 5) on a real PostgreSQL 17 database: the
//! cross-tenant property of every table this slice adds.
//!
//! Each case seeds two to four organizations, one row per table for each of them, and then, for
//! one of them:
//!
//! - a tenant transaction that runs a bare `SELECT` of each table sees exactly its own row:
//!   row-level security hides every other organization's row and none of its own;
//! - an insert that names another organization, in every other respect a valid row, is rejected
//!   by each table's policy and writes nothing.
//!
//! The tables are the identity tables of ADR 0010 section 5 and the phone privacy notice.

use std::sync::atomic::{AtomicUsize, Ordering};

use ats_core::auth::OrgRole;
use ats_core::db;
use ats_core::ids::{BusinessUnitId, CandidateId, OrganizationId};
use ats_core::testing::{self, TestDatabase};
use proptest::prelude::*;
use proptest::test_runner::{Config, TestRunner};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

const TABLES: [&str; 11] = [
    "identity_challenges",
    "identity_deliveries",
    "identity_number_marks",
    "identity_delivery_holders",
    "identity_number_shares",
    "identity_phone_budget",
    "identity_phone_sends",
    "identity_send_quota",
    "identity_selections",
    "identity_evidence_links",
    "privacy_notices",
];

const NOW: &str = "2026-12-01T10:00:00Z";
const EXPIRES: &str = "2026-12-01T10:10:00Z";
const DAY: &str = "2026-12-01";

#[derive(Debug, Clone, Copy)]
struct Plan {
    orgs: usize,
    victim: usize,
    probe: usize,
}

fn plan() -> impl Strategy<Value = Plan> {
    (2usize..=4, 0usize..4, 0usize..TABLES.len()).prop_map(|(orgs, victim, probe)| Plan {
        orgs,
        victim: victim % orgs,
        probe,
    })
}

#[derive(Debug, Clone)]
struct Seed {
    org: OrganizationId,
    unit: BusinessUnitId,
    candidate: CandidateId,
    challenge: Uuid,
    digest: Vec<u8>,
    day: &'static str,
    evidence: String,
    notice_outcome: &'static str,
    notice_closed: Option<&'static str>,
}

fn token() -> Vec<u8> {
    let first = Uuid::new_v4().into_bytes();
    let second = Uuid::new_v4().into_bytes();
    [first.as_slice(), second.as_slice()].concat()
}

/// One row of `table`, owned by `seed`'s organization. Every other value is valid for that
/// organization, so a rejection is the table's tenant policy.
async fn insert_row(
    tx: &mut Transaction<'static, Postgres>,
    table: &str,
    seed: &Seed,
) -> Result<(), sqlx::Error> {
    match table {
        "identity_challenges" => {
            sqlx::query(
                "INSERT INTO identity_challenges
                     (id, organization_id, purpose, phone_digest, token_sha256, code_nonce,
                      locale, created_at, expires_at)
                 VALUES ($1, $2, 'portal_sign_in', $3, $4, $5, 'en-US', $6::timestamptz,
                         $7::timestamptz)",
            )
            .bind(seed.challenge)
            .bind(seed.org.as_uuid())
            .bind(seed.digest.clone())
            .bind(token())
            .bind(vec![0u8; 16])
            .bind(NOW)
            .bind(EXPIRES)
            .execute(&mut **tx)
            .await?;
        }
        "identity_deliveries" => {
            sqlx::query(
                "INSERT INTO identity_deliveries (challenge_id, organization_id, delivery)
                 VALUES ($1, $2, 'pending')",
            )
            .bind(seed.challenge)
            .bind(seed.org.as_uuid())
            .execute(&mut **tx)
            .await?;
        }
        "identity_number_marks" => {
            sqlx::query(
                "INSERT INTO identity_number_marks
                     (organization_id, business_unit_id, phone_digest, touched_seq, touched_at)
                 VALUES ($1, $2, $3, 1, $4::timestamptz)",
            )
            .bind(seed.org.as_uuid())
            .bind(seed.unit.as_uuid())
            .bind(seed.digest.clone())
            .bind(NOW)
            .execute(&mut **tx)
            .await?;
        }
        "identity_delivery_holders" => {
            sqlx::query(
                "INSERT INTO identity_delivery_holders
                     (challenge_id, organization_id, business_unit_id, candidate_id, phone_revision)
                 VALUES ($1, $2, $3, $4, 0)",
            )
            .bind(seed.challenge)
            .bind(seed.org.as_uuid())
            .bind(seed.unit.as_uuid())
            .bind(seed.candidate.as_uuid())
            .execute(&mut **tx)
            .await?;
        }
        "identity_number_shares" => {
            sqlx::query(
                "INSERT INTO identity_number_shares (organization_id, phone_digest, unshared_seq)
                 VALUES ($1, $2, 1)",
            )
            .bind(seed.org.as_uuid())
            .bind(seed.digest.clone())
            .execute(&mut **tx)
            .await?;
        }
        "identity_phone_budget" => {
            sqlx::query(
                "INSERT INTO identity_phone_budget
                     (organization_id, phone_digest, lane, guess_tokens, issue_tokens, updated_at)
                 VALUES ($1, $2, 'public', 10, 2, $3::timestamptz)",
            )
            .bind(seed.org.as_uuid())
            .bind(seed.digest.clone())
            .bind(NOW)
            .execute(&mut **tx)
            .await?;
        }
        "identity_phone_sends" => {
            sqlx::query(
                "INSERT INTO identity_phone_sends (organization_id, phone_digest, lane, day, sends)
                 VALUES ($1, $2, 'public', $3::date, 1)",
            )
            .bind(seed.org.as_uuid())
            .bind(seed.digest.clone())
            .bind(seed.day)
            .execute(&mut **tx)
            .await?;
        }
        "identity_send_quota" => {
            sqlx::query(
                "INSERT INTO identity_send_quota (organization_id, day) VALUES ($1, $2::date)",
            )
            .bind(seed.org.as_uuid())
            .bind(seed.day)
            .execute(&mut **tx)
            .await?;
        }
        "identity_selections" => {
            sqlx::query(
                "INSERT INTO identity_selections
                     (id, organization_id, challenge_id, business_unit_id, candidate_id,
                      phone_digest, token_sha256, expires_at)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8::timestamptz)",
            )
            .bind(Uuid::new_v4())
            .bind(seed.org.as_uuid())
            .bind(seed.challenge)
            .bind(seed.unit.as_uuid())
            .bind(seed.candidate.as_uuid())
            .bind(seed.digest.clone())
            .bind(token())
            .bind(NOW)
            .execute(&mut **tx)
            .await?;
        }
        "identity_evidence_links" => {
            sqlx::query(
                "INSERT INTO identity_evidence_links
                     (evidence_id, organization_id, business_unit_id, candidate_id, challenge_id)
                 VALUES ($1, $2, $3, $4, $5)",
            )
            .bind(&seed.evidence)
            .bind(seed.org.as_uuid())
            .bind(seed.unit.as_uuid())
            .bind(seed.candidate.as_uuid())
            .bind(seed.challenge)
            .execute(&mut **tx)
            .await?;
        }
        "privacy_notices" => {
            sqlx::query(
                "INSERT INTO privacy_notices
                     (id, organization_id, business_unit_id, candidate_id, phone_digest,
                      created_at, due_at, outcome, delivery, closed_at)
                 VALUES ($1, $2, $3, $4, $5, $6::timestamptz, $7::timestamptz, $8, $8,
                         $9::timestamptz)",
            )
            .bind(Uuid::new_v4())
            .bind(seed.org.as_uuid())
            .bind(seed.unit.as_uuid())
            .bind(seed.candidate.as_uuid())
            .bind(seed.digest.clone())
            .bind(NOW)
            .bind("2026-12-02T10:00:00Z")
            .bind(seed.notice_outcome)
            .bind(seed.notice_closed)
            .execute(&mut **tx)
            .await?;
        }
        other => panic!("unknown table {other}"),
    }
    Ok(())
}

/// A transaction in system scope, as a named system function opens one.
async fn system(pool: &PgPool) -> Transaction<'static, Postgres> {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx
}

/// A transaction of one organization, as `TenantTx` opens one.
async fn tenant(pool: &PgPool, org: OrganizationId) -> Transaction<'static, Postgres> {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(org.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    tx
}

struct Harness {
    pool: PgPool,
    cases: AtomicUsize,
}

impl Harness {
    async fn run_case(&self, plan: Plan) {
        let case = self.cases.fetch_add(1, Ordering::SeqCst);
        let mut seeds = Vec::new();
        for i in 0..plan.orgs {
            let (org, unit) =
                testing::create_organization(&self.pool, &format!("org-{case}-{i}")).await;
            let user = testing::insert_user(
                &self.pool,
                org,
                &format!("owner-{case}-{i}@example.test"),
                OrgRole::Owner,
                None,
            )
            .await;
            let candidate = testing::insert_candidate(
                &self.pool,
                org,
                unit,
                user,
                "Cross Tenant",
                &format!("candidate-{case}-{i}@example.test"),
                NOW.parse().unwrap(),
            )
            .await;
            seeds.push(Seed {
                org,
                unit,
                candidate,
                challenge: Uuid::new_v4(),
                digest: vec![i as u8; 32],
                day: DAY,
                evidence: format!("{case}-{i}@seed.veytor.invalid"),
                notice_outcome: "pending",
                notice_closed: None,
            });
        }
        let mut tx = system(&self.pool).await;
        for seed in &seeds {
            for table in TABLES {
                insert_row(&mut tx, table, seed).await.expect(table);
            }
        }
        tx.commit().await.unwrap();

        // The tenant sees its own row in every table, and no other organization's.
        let victim = &seeds[plan.victim];
        let mut tx = tenant(&self.pool, victim.org).await;
        for table in TABLES {
            let rows: Vec<Uuid> =
                sqlx::query_scalar(&format!("SELECT organization_id FROM {table}"))
                    .fetch_all(&mut *tx)
                    .await
                    .unwrap();
            assert_eq!(rows, vec![victim.org.as_uuid()], "{table}");
        }
        tx.commit().await.unwrap();

        // An insert of another organization's row is refused by the policy, and writes nothing.
        let mut probe = seeds[(plan.victim + 1) % seeds.len()].clone();
        let table = TABLES[plan.probe];
        probe.digest[0] ^= 0xff;
        probe.day = "2025-01-01";
        probe.evidence = format!("{}@probe.veytor.invalid", Uuid::new_v4().simple());
        probe.notice_outcome = "sent";
        probe.notice_closed = Some(NOW);
        if matches!(table, "identity_deliveries" | "identity_delivery_holders") {
            // The challenge of the tenant, so the row collides with no key of the other one.
            probe.challenge = victim.challenge;
        }
        if table == "identity_challenges" {
            probe.challenge = Uuid::new_v4();
        }
        let mut tx = tenant(&self.pool, victim.org).await;
        match insert_row(&mut tx, table, &probe).await {
            Err(sqlx::Error::Database(error)) => assert_eq!(
                error.code().as_deref(),
                Some("42501"),
                "{table}: refused by something other than the tenant policy: {error}"
            ),
            other => panic!("{table}: a row of another organization was written: {other:?}"),
        }
        tx.rollback().await.unwrap();
        let mut tx = system(&self.pool).await;
        let count: i64 = sqlx::query_scalar(&format!(
            "SELECT count(*) FROM {table} WHERE organization_id = $1"
        ))
        .bind(victim.org.as_uuid())
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(count, 1, "{table}: the refused insert wrote a row");
    }
}

#[test]
fn a_tenant_reads_and_writes_only_its_own_rows() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let test_db = runtime.block_on(TestDatabase::create());
    let pool = runtime.block_on(async {
        let pool = db::connect(&test_db.settings()).await.unwrap();
        db::migrate(&pool).await.unwrap();
        pool
    });
    let harness = Harness {
        pool,
        cases: AtomicUsize::new(0),
    };
    let mut runner = TestRunner::new(Config {
        cases: 16,
        failure_persistence: None,
        ..Config::default()
    });
    runner
        .run(&plan(), |plan| {
            runtime.block_on(harness.run_case(plan));
            Ok(())
        })
        .unwrap();
}
