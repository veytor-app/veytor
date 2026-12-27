//! A unit with candidates in the talent pool, for the tests of the talent search.
// Each test binary uses its own part of this module.
#![allow(dead_code)]

pub mod seeded;

use std::time::Duration;

use ats_core::auth::OrgRole;
use ats_core::country_packs::Purpose;
use ats_core::db;
use ats_core::ids::{BusinessUnitId, CandidateId, OrganizationId, UserId};
use ats_core::privacy::consents::ConsentAction;
use ats_core::testing::ai_feature::append_consent;
use ats_core::testing::{self, TestDatabase};
use jiff::{SignedDuration, Timestamp};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

pub const DIGEST: &str = "abababababababababababababababababababababababababababababababab";

pub fn now() -> Timestamp {
    "2026-07-28T10:00:00Z".parse().expect("a timestamp")
}

pub struct World {
    _db: Option<TestDatabase>,
    /// The instant the consents are dated from.
    pub at: Timestamp,
    pub pool: PgPool,
    pub org: OrganizationId,
    pub unit: BusinessUnitId,
    pub owner: UserId,
}

/// One profile to store.
pub struct Profile {
    pub words: &'static str,
    pub months: i32,
    pub skill_keys: &'static [&'static str],
    pub vector: Option<[f32; 2]>,
    pub country: Option<&'static str>,
    pub point: Option<(f64, f64)>,
    /// `resume_parses.parsed_profile_json`.
    pub parsed: &'static str,
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            words: "engineer",
            months: 24,
            skill_keys: &[],
            vector: None,
            country: None,
            point: None,
            parsed: "{}",
        }
    }
}

pub async fn world() -> World {
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    let (org, unit) = testing::create_organization(&pool, "acme").await;
    let owner = testing::insert_user(&pool, org, "owner@acme.test", OrgRole::Owner, None).await;
    World {
        _db: Some(test_db),
        at: now(),
        pool,
        org,
        unit,
        owner,
    }
}

impl World {
    /// Seeds a unit of a database another test set up.
    pub fn attach(
        pool: PgPool,
        org: OrganizationId,
        unit: BusinessUnitId,
        owner: UserId,
        at: Timestamp,
    ) -> Self {
        Self {
            _db: None,
            at,
            pool,
            org,
            unit,
            owner,
        }
    }

    pub async fn raw(&self) -> Transaction<'static, Postgres> {
        let mut tx = self.pool.begin().await.expect("begin");
        sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
            .execute(&mut *tx)
            .await
            .expect("system access");
        tx
    }

    pub async fn consent(
        &self,
        candidate: CandidateId,
        purpose: Purpose,
        action: ConsentAction,
    ) -> Uuid {
        append_consent(
            &self.pool,
            self.org,
            self.unit,
            candidate,
            purpose,
            action,
            1,
            (purpose == Purpose::TalentPool).then(|| self.at + SignedDuration::from_hours(24)),
            self.at
                - SignedDuration::try_from(Duration::from_secs(
                    if action == ConsentAction::Granted {
                        60
                    } else {
                        30
                    },
                ))
                .expect("a duration"),
        )
        .await
        .id
        .as_uuid()
    }

    /// A candidate in the talent pool with a profile.
    pub async fn profile(&self, profile: Profile) -> CandidateId {
        let email = format!("{}@acme.test", Uuid::new_v4().simple());
        let candidate = testing::insert_candidate(
            &self.pool,
            self.org,
            self.unit,
            self.owner,
            "Ana Souza",
            &email,
            self.at,
        )
        .await;
        let scoring = self
            .consent(candidate, Purpose::AiScoring, ConsentAction::Granted)
            .await;
        let pool_grant = self
            .consent(candidate, Purpose::TalentPool, ConsentAction::Granted)
            .await;
        let (document, parse, id) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let mut tx = self.raw().await;
        sqlx::query(
            "INSERT INTO candidate_documents (id, organization_id, business_unit_id,
                 candidate_id, kind, object_key, content_kind, size_bytes, sha256, created_at,
                 channel)
             VALUES ($1, $2, $3, $4, 'resume', 'key/' || $1::uuid, 'pdf', 10, repeat('a', 64),
                 now(), 'staff_upload')",
        )
        .bind(document)
        .bind(self.org.as_uuid())
        .bind(self.unit.as_uuid())
        .bind(candidate.as_uuid())
        .execute(&mut *tx)
        .await
        .expect("a document");
        sqlx::query(
            "INSERT INTO resume_parses (id, organization_id, business_unit_id, candidate_id,
                 document_id, status, extractor, parser_version, source_text, source_text_sha256,
                 parsed_profile_json, consent_grant_id, received_on, created_at)
             VALUES ($1, $2, $3, $4, $5, 'succeeded', 'pdf_text', 'rp1', 'text',
                 sha256('text'), $7::jsonb, $6, '2026-07-01', now())",
        )
        .bind(parse)
        .bind(self.org.as_uuid())
        .bind(self.unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(document)
        .bind(scoring)
        .bind(profile.parsed)
        .execute(&mut *tx)
        .await
        .expect("a parse");
        sqlx::query(
            "INSERT INTO talent_profiles (id, organization_id, business_unit_id, candidate_id,
                 resume_parse_id, ai_scoring_grant_id, talent_pool_grant_id, text_config,
                 search_document, skill_keys, experience_months, country_code, latitude,
                 longitude, location_source, index_version, built_from_digest, refreshed_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, 'english', to_tsvector('english', $8), $9, $10,
                 $11, $12, $13, CASE WHEN $12::float8 IS NOT NULL THEN 'candidate' END, 1,
                 sha256('x'), now())",
        )
        .bind(id)
        .bind(self.org.as_uuid())
        .bind(self.unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(parse)
        .bind(scoring)
        .bind(pool_grant)
        .bind(profile.words)
        .bind(profile.skill_keys)
        .bind(profile.months)
        .bind(profile.country)
        .bind(profile.point.map(|p| p.0))
        .bind(profile.point.map(|p| p.1))
        .execute(&mut *tx)
        .await
        .expect("a profile");
        if let Some(vector) = profile.vector {
            sqlx::query(
                "INSERT INTO talent_profile_embeddings (organization_id, business_unit_id,
                     candidate_id, talent_profile_id, text_digest, model, dimensions,
                     config_digest, embedding, ai_scoring_grant_id, talent_pool_grant_id)
                 VALUES ($1, $2, $3, $4, sha256('x'), 'fake-embed', 2, $5, $6::vector, $7, $8)",
            )
            .bind(self.org.as_uuid())
            .bind(self.unit.as_uuid())
            .bind(candidate.as_uuid())
            .bind(id)
            .bind(DIGEST)
            .bind(format!("[{},{}]", vector[0], vector[1]))
            .bind(scoring)
            .bind(pool_grant)
            .execute(&mut *tx)
            .await
            .expect("an embedding");
        }
        tx.commit().await.expect("commit");
        candidate
    }
}
