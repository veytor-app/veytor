//! ATS-002 I3, stage 1 (ADR 0010 sections 5 and 6): every write that adds, changes or clears a
//! candidate's phone keeps its keyed digest, its revision, its marks and the end of a share.

use ats_core::candidates::identity::{DigestKeys, ProofKind};
use ats_core::candidates::{CandidateDraft, ValidCandidate, ValidationContext, validate};
use ats_core::country_packs::CountryCode;
use ats_core::db;
use ats_core::ids::{BusinessUnitId, CandidateId, OrganizationId};
use ats_core::repo;
use ats_core::repo::candidates::CreatedBy;
use ats_core::testing::{self, TestDatabase};
use jiff::Timestamp;
use sqlx::PgPool;

fn now() -> Timestamp {
    "2026-12-01T10:00:00Z".parse().unwrap()
}

fn later() -> Timestamp {
    "2026-12-02T10:00:00Z".parse().unwrap()
}

fn with_phone(org: OrganizationId, name: &str, phone: Option<&str>) -> ValidCandidate {
    validate(
        CandidateDraft {
            full_name: name.to_owned(),
            email: Some(format!("{}@example.com", name.to_lowercase())),
            phone: phone.map(str::to_owned),
            phone_country_code: None,
            tax_id: None,
            linkedin_url: None,
            postal_code: None,
            country_code: None,
            locale: None,
        },
        &ValidationContext {
            organization: org,
            unit_country: CountryCode::parse("US").unwrap(),
            keys: &testing::digest_keys(),
        },
    )
    .unwrap()
}

struct World {
    pool: PgPool,
    org: OrganizationId,
    unit_a: BusinessUnitId,
    unit_b: BusinessUnitId,
    keys: DigestKeys,
    user: ats_core::ids::UserId,
}

async fn world() -> (TestDatabase, World) {
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let (org, unit_a) = testing::create_organization(&pool, "phones").await;
    let unit_b = testing::create_business_unit(&pool, org, "second").await;
    let user = testing::insert_user(
        &pool,
        org,
        "owner@example.com",
        ats_core::auth::OrgRole::Owner,
        None,
    )
    .await;
    let keys = testing::digest_keys();
    (
        test_db,
        World {
            pool,
            org,
            unit_a,
            unit_b,
            keys,
            user,
        },
    )
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

impl World {
    fn digest(&self, phone: &str) -> String {
        hex(self
            .keys
            .proof_key_digest(self.org, ProofKind::Phone, phone)
            .as_bytes())
    }

    async fn create(&self, unit: BusinessUnitId, name: &str, phone: Option<&str>) -> CandidateId {
        let id = CandidateId::new();
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        repo::candidates::create(
            &mut tx,
            &self.keys,
            unit,
            id,
            &with_phone(self.org, name, phone),
            CreatedBy::User(self.user),
            now(),
            later(),
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        id
    }

    async fn set_phone(
        &self,
        unit: BusinessUnitId,
        id: CandidateId,
        name: &str,
        phone: Option<&str>,
    ) {
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        repo::candidates::update(
            &mut tx,
            &self.keys,
            unit,
            id,
            &with_phone(self.org, name, phone),
            later(),
            later(),
        )
        .await
        .unwrap()
        .unwrap();
        tx.commit().await.unwrap();
    }

    async fn scalar(&self, sql: String) -> Option<String> {
        testing::system_scalar(&self.pool, &sql).await
    }

    /// The stored digest (hex, or `None`) and the revision of a candidate.
    async fn stored(&self, id: CandidateId) -> (Option<String>, i32) {
        let digest = self
            .scalar(format!(
                "SELECT encode(phone_digest, 'hex') FROM candidates WHERE id = '{}'",
                id.as_uuid()
            ))
            .await;
        let revision = self
            .scalar(format!(
                "SELECT phone_revision::text FROM candidates WHERE id = '{}'",
                id.as_uuid()
            ))
            .await
            .unwrap();
        (digest, revision.parse().unwrap())
    }

    async fn mark(&self, unit: BusinessUnitId, phone: &str) -> Option<i64> {
        self.scalar(format!(
            "SELECT touched_seq::text FROM identity_number_marks
             WHERE business_unit_id = '{}' AND encode(phone_digest, 'hex') = '{}'",
            unit.as_uuid(),
            self.digest(phone)
        ))
        .await
        .map(|seq| seq.parse().unwrap())
    }

    async fn unshared(&self, phone: &str) -> Option<i64> {
        self.scalar(format!(
            "SELECT unshared_seq::text FROM identity_number_shares
             WHERE encode(phone_digest, 'hex') = '{}'",
            self.digest(phone)
        ))
        .await
        .map(|seq| seq.parse().unwrap())
    }
}

const PHONE: &str = "+14155550123";
const OTHER: &str = "+14155550199";

#[tokio::test]
async fn a_phone_is_stored_with_its_digest_and_cleared_with_it() {
    let (_db, w) = world().await;
    let id = w.create(w.unit_a, "Ana", Some(PHONE)).await;
    assert_eq!(w.stored(id).await, (Some(w.digest(PHONE)), 0));
    assert!(w.mark(w.unit_a, PHONE).await.is_some());

    w.set_phone(w.unit_a, id, "Ana", Some(OTHER)).await;
    assert_eq!(w.stored(id).await, (Some(w.digest(OTHER)), 1));
    assert!(w.mark(w.unit_a, OTHER).await.is_some());

    w.set_phone(w.unit_a, id, "Ana", None).await;
    assert_eq!(w.stored(id).await, (None, 2));

    // A write that keeps the phone keeps the revision.
    let kept = w.create(w.unit_a, "Bia", Some(PHONE)).await;
    w.set_phone(w.unit_a, kept, "Bia", Some(PHONE)).await;
    assert_eq!(w.stored(kept).await, (Some(w.digest(PHONE)), 0));
}

#[tokio::test]
async fn a_change_ends_the_enrollment_and_a_rewrite_of_the_same_phone_keeps_it() {
    let (_db, w) = world().await;
    let id = w.create(w.unit_a, "Ana", Some(PHONE)).await;
    testing::system_execute(
        &w.pool,
        &format!(
            "UPDATE candidates SET phone_enrolled_at = now(),
                 phone_enrollment_seq = nextval('identity_order_seq') WHERE id = '{}'",
            id.as_uuid()
        ),
    )
    .await;
    let enrolled = |id: CandidateId| {
        w.scalar(format!(
            "SELECT (phone_enrolled_at IS NOT NULL AND phone_enrollment_seq IS NOT NULL)::text
             FROM candidates WHERE id = '{}'",
            id.as_uuid()
        ))
    };
    w.set_phone(w.unit_a, id, "Ana", Some(PHONE)).await;
    assert_eq!(enrolled(id).await.as_deref(), Some("true"));
    w.set_phone(w.unit_a, id, "Ana", Some(OTHER)).await;
    assert_eq!(enrolled(id).await.as_deref(), Some("false"));
}

#[tokio::test]
async fn a_share_ends_at_a_point_and_goes_when_no_holder_is_left() {
    let (_db, w) = world().await;
    let first = w.create(w.unit_a, "Ana", Some(PHONE)).await;
    let second = w.create(w.unit_b, "Bia", Some(PHONE)).await;
    assert_eq!(w.unshared(PHONE).await, None);

    let before = w.mark(w.unit_b, PHONE).await.unwrap();
    w.set_phone(w.unit_b, second, "Bia", Some(OTHER)).await;
    let ended = w.unshared(PHONE).await.expect("two holders became one");
    assert!(ended > before, "the share ends after the earlier gain");
    assert!(
        w.mark(w.unit_b, PHONE).await.unwrap() > before,
        "the loss is marked"
    );

    w.set_phone(w.unit_a, first, "Ana", None).await;
    assert_eq!(w.unshared(PHONE).await, None, "no holder is left");
}

#[tokio::test]
async fn a_change_of_phone_uses_up_the_open_recovery_challenges_of_the_candidate() {
    let (_db, w) = world().await;
    let id = w.create(w.unit_a, "Ana", Some(PHONE)).await;
    let challenge = uuid::Uuid::new_v4();
    testing::system_execute(
        &w.pool,
        &format!(
            "INSERT INTO identity_challenges
                (id, organization_id, purpose, business_unit_id, candidate_id, phone_digest,
                 token_sha256, code_nonce, locale, created_at, expires_at)
             VALUES ('{challenge}', '{}', 'recovery', '{}', '{}', decode('{}', 'hex'),
                 decode('{}', 'hex'), decode('{}', 'hex'), 'en-US', now(),
                 now() + interval '10 minutes')",
            w.org.as_uuid(),
            w.unit_a.as_uuid(),
            id.as_uuid(),
            w.digest(PHONE),
            "01".repeat(32),
            "02".repeat(16),
        ),
    )
    .await;

    w.set_phone(w.unit_a, id, "Ana", Some(OTHER)).await;
    let used = w
        .scalar(format!(
            "SELECT (used_at IS NOT NULL)::text FROM identity_challenges WHERE id = '{challenge}'"
        ))
        .await;
    assert_eq!(used.as_deref(), Some("true"));
}
