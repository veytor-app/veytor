//! ATS-002 I3, the purge of the phone-proof tables (ADR 0010 section 5, **Expiry and erasure**)
//! on a real PostgreSQL 17 database: what ages out, what a purge must never take, and the notice
//! rows.

use ats_core::db;
use ats_core::identity::cleanup::purge_expired;
use ats_core::ids::{BusinessUnitId, CandidateId, OrganizationId, UserId};
use ats_core::testing::{self, TestDatabase};
use jiff::{SignedDuration, Timestamp};
use sqlx::PgPool;
use uuid::Uuid;

fn base() -> Timestamp {
    "2026-12-01T10:00:00Z".parse().unwrap()
}

fn at(minutes: i64) -> Timestamp {
    base() + SignedDuration::from_secs(minutes * 60)
}

struct World {
    _db: TestDatabase,
    pool: PgPool,
    org: OrganizationId,
    unit: BusinessUnitId,
    candidate: CandidateId,
}

async fn world() -> World {
    let db = TestDatabase::create().await;
    let pool = db::connect(&db.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let (org, unit) = testing::create_organization(&pool, "acme").await;
    let user: UserId = testing::insert_user(
        &pool,
        org,
        "owner@acme.test",
        ats_core::auth::OrgRole::Owner,
        None,
    )
    .await;
    let candidate = testing::insert_candidate(
        &pool,
        org,
        unit,
        user,
        "Ana Silva",
        "ana@example.test",
        base(),
    )
    .await;
    World {
        _db: db,
        pool,
        org,
        unit,
        candidate,
    }
}

fn digest(n: u8) -> Vec<u8> {
    vec![n; 32]
}

fn token() -> Vec<u8> {
    let id = Uuid::new_v4();
    [id.as_bytes().as_slice(), id.as_bytes().as_slice()].concat()
}

impl World {
    /// A plain transaction of the tenant, as the isolation tests open one.
    async fn tx(&self) -> sqlx::Transaction<'_, sqlx::Postgres> {
        let mut tx = self.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
            .bind(self.org.to_string())
            .execute(&mut *tx)
            .await
            .unwrap();
        tx
    }

    async fn challenge(&self, expires: Timestamp) {
        let mut tx = self.tx().await;
        sqlx::query(
            "INSERT INTO identity_challenges
                 (id, organization_id, purpose, phone_digest, token_sha256, code_nonce, locale,
                  created_at, expires_at)
             VALUES ($1, $2, 'portal_sign_in', $3, $4, $5, 'en-US', $6::timestamptz,
                     $7::timestamptz)",
        )
        .bind(Uuid::new_v4())
        .bind(self.org.as_uuid())
        .bind(digest(1))
        .bind(token())
        .bind(vec![0u8; 16])
        .bind(at(-60).to_string())
        .bind(expires.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }

    async fn challenge_id(&self) -> Uuid {
        let mut tx = self.tx().await;
        let id: Uuid = sqlx::query_scalar("SELECT id FROM identity_challenges LIMIT 1")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        id
    }

    async fn selection(&self, challenge: Uuid, expires: Timestamp) {
        let mut tx = self.tx().await;
        sqlx::query(
            "INSERT INTO identity_selections
                 (id, organization_id, challenge_id, business_unit_id, candidate_id,
                  phone_digest, token_sha256, expires_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8::timestamptz)",
        )
        .bind(Uuid::new_v4())
        .bind(self.org.as_uuid())
        .bind(challenge)
        .bind(self.unit.as_uuid())
        .bind(self.candidate.as_uuid())
        .bind(digest(1))
        .bind(token())
        .bind(expires.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }

    async fn budget(&self, number: u8, guess: f64, issue: f64, updated: Timestamp) {
        let mut tx = self.tx().await;
        sqlx::query(
            "INSERT INTO identity_phone_budget
                 (organization_id, phone_digest, lane, guess_tokens, issue_tokens, updated_at)
             VALUES ($1, $2, 'public', $3, $4, $5::timestamptz)",
        )
        .bind(self.org.as_uuid())
        .bind(digest(number))
        .bind(guess)
        .bind(issue)
        .bind(updated.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }

    async fn send(&self, day: &str) {
        let mut tx = self.tx().await;
        sqlx::query(
            "INSERT INTO identity_phone_sends (organization_id, phone_digest, lane, day, sends)
             VALUES ($1, $2, 'public', $3::date, 1)",
        )
        .bind(self.org.as_uuid())
        .bind(digest(1))
        .bind(day)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }

    async fn quota(&self, day: &str) {
        let mut tx = self.tx().await;
        sqlx::query("INSERT INTO identity_send_quota (organization_id, day) VALUES ($1, $2::date)")
            .bind(self.org.as_uuid())
            .bind(day)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }

    async fn notice(&self, outcome: &str, closed: Option<Timestamp>) {
        let mut tx = self.tx().await;
        sqlx::query(
            "INSERT INTO privacy_notices
                 (id, organization_id, business_unit_id, candidate_id, phone_digest,
                  created_at, due_at, outcome, delivery, closed_at)
             VALUES ($1, $2, $3, $4, $5, $6::timestamptz, $7::timestamptz, $8, $8,
                     $9::timestamptz)",
        )
        .bind(Uuid::new_v4())
        .bind(self.org.as_uuid())
        .bind(self.unit.as_uuid())
        .bind(self.candidate.as_uuid())
        .bind(digest(1))
        .bind(at(-120).to_string())
        .bind(at(-60).to_string())
        .bind(outcome)
        .bind(closed.map(|t| t.to_string()))
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }

    async fn count(&self, table: &str) -> usize {
        testing::snapshot(&self.pool, table).await.len()
    }
}

/// A purge between the two expiries takes no selection a redemption could still use: a challenge
/// goes only when it expired and none of its selections is left.
#[tokio::test]
async fn a_challenge_stays_while_one_of_its_selections_does() {
    let world = world().await;
    world.challenge(at(10)).await;
    let challenge = world.challenge_id().await;
    world.selection(challenge, at(120)).await;
    // A second challenge without selections.
    world.challenge(at(10)).await;

    // Past both challenges' expiry plus the grace, before the selection's expiry.
    let report = purge_expired(&world.pool, at(71)).await.unwrap();
    assert_eq!((report.selections, report.challenges), (0, 1));
    assert_eq!(world.count("identity_challenges").await, 1);
    assert_eq!(world.count("identity_selections").await, 1);

    // Past the selection's expiry plus the grace, the selection goes and then its challenge.
    let report = purge_expired(&world.pool, at(3 * 60 + 1)).await.unwrap();
    assert_eq!((report.selections, report.challenges), (1, 1));
    assert_eq!(world.count("identity_challenges").await, 0);
    assert_eq!(world.count("identity_selections").await, 0);
}

/// The limits' memory ages out on its own: a budget row once both buckets are full again, a sends
/// or quota row once its UTC day is not today, and a notice once it has been closed for the
/// retention window.
#[tokio::test]
async fn the_limits_and_the_closed_notices_age_out() {
    let world = world().await;
    world.budget(1, 10.0, 2.0, base()).await; // full
    world.budget(2, 0.0, 0.0, base()).await; // not full
    world.budget(3, 0.0, 0.0, at(-120)).await; // refilled to full by now
    world.send("2026-12-01").await;
    world.send("2026-11-30").await;
    world.quota("2026-12-01").await;
    world.quota("2026-11-30").await;
    world.notice("pending", None).await;
    world.notice("sent", Some(at(-91 * 24 * 60))).await;
    world.notice("sent", Some(at(-89 * 24 * 60))).await;

    let report = purge_expired(&world.pool, base()).await.unwrap();
    assert_eq!(
        (report.budgets, report.sends, report.quotas, report.notices),
        (2, 1, 1, 1)
    );
    assert_eq!(world.count("identity_phone_budget").await, 1);
    assert_eq!(world.count("identity_phone_sends").await, 1);
    assert_eq!(world.count("identity_send_quota").await, 1);
    assert_eq!(world.count("privacy_notices").await, 2);
}

/// An erasure holds the child rows before it reaches the challenge, so a challenge with a busy row
/// waits for the next run, and the run does not.
#[tokio::test]
async fn a_challenge_with_a_busy_row_waits_for_the_next_run() {
    const CHILDREN: [(&str, &str); 3] = [
        (
            "identity_delivery_holders",
            "INSERT INTO identity_delivery_holders
                 (challenge_id, organization_id, business_unit_id, candidate_id, phone_revision)
             VALUES ($1, $2, $3, $4, 1)",
        ),
        (
            "identity_evidence_links",
            "INSERT INTO identity_evidence_links
                 (challenge_id, organization_id, business_unit_id, candidate_id, evidence_id)
             VALUES ($1, $2, $3, $4, 'proof@example.test')",
        ),
        (
            "identity_deliveries",
            "INSERT INTO identity_deliveries (challenge_id, organization_id, delivery)
             SELECT $1, $2, 'sent' WHERE $3::uuid IS NOT NULL AND $4::uuid IS NOT NULL",
        ),
    ];
    for (table, insert) in CHILDREN {
        let world = world().await;
        world.challenge(at(10)).await;
        let challenge = world.challenge_id().await;
        let mut tx = world.tx().await;
        sqlx::query(insert)
            .bind(challenge)
            .bind(world.org.as_uuid())
            .bind(world.unit.as_uuid())
            .bind(world.candidate.as_uuid())
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let mut busy = world.tx().await;
        sqlx::query(&format!("SELECT 1 FROM {table} FOR UPDATE"))
            .execute(&mut *busy)
            .await
            .unwrap();

        let report = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            purge_expired(&world.pool, at(71)),
        )
        .await
        .unwrap_or_else(|_| panic!("the purge waited for {table}"))
        .unwrap();
        assert_eq!(report.challenges, 0, "{table}");
        busy.commit().await.unwrap();

        let report = purge_expired(&world.pool, at(71)).await.unwrap();
        assert_eq!(report.challenges, 1, "{table}");
        assert_eq!(world.count(table).await, 0, "{table}");
    }
}
