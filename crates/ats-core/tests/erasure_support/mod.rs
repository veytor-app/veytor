//! Shared fixtures of the erasure and retention sweeper tests (consent and privacy spec §7.6,
//! §7.8): an organization with an EU unit (no legal hold) and a US unit (a one-year hold), a
//! local object store, and candidates whose every piece of personal data carries a canary.

#![allow(dead_code)]

use std::sync::Arc;

use ats_core::ai::{FakeProvider, ManualClock};
use ats_core::auth::OrgRole;
use ats_core::country_packs::Purpose;
use ats_core::ids::{BusinessUnitId, CandidateId, OrganizationId, PortalSessionId, UserId};
use ats_core::privacy::audit::Actor;
use ats_core::privacy::consents::ConsentAction;
use ats_core::privacy::erasure::Erasure;
use ats_core::privacy::jobs::{self, DeleteObjects};
use ats_core::privacy::requests::{
    PrivacyRequest, RequestKind, RequestStatus, RequestedBy, Resolution,
};
use ats_core::repo;
use ats_core::secret::Secret;
use ats_core::storage::{ContentKind, LocalFsObjectStore, ObjectStore};
use ats_core::testing::ai_feature::{self, ScoreOutcome, ScoringFeature, append_consent};
use ats_core::testing::erasure::{
    CandidateFiles, FailingProvider, FlakyStore, candidate_file_key, pdf_with, providers_with,
};
use ats_core::testing::{self};
use jiff::Timestamp;
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

/// One organization of a test, with everything erasure needs.
pub struct World {
    pub pool: PgPool,
    pub org: OrganizationId,
    /// An EU unit: no legal hold.
    pub eu: BusinessUnitId,
    /// A US unit: a 365-day legal hold after last activity.
    pub us: BusinessUnitId,
    pub owner: UserId,
    pub store: Arc<FlakyStore>,
    pub root: Arc<tempfile::TempDir>,
    pub failing: &'static FailingProvider,
    pub erasure: Erasure,
}

/// A seeded candidate and its canaries.
#[derive(Debug, Clone)]
pub struct Seeded {
    pub unit: BusinessUnitId,
    pub id: CandidateId,
    /// In the name, the email, the request message and response, the AI outcome, and the file.
    pub canary: String,
    /// In the phone number, which holds digits only.
    pub phone_canary: String,
    /// The hexadecimal text of the tax ID digest the candidate holds (ADR 0010 section 2): after
    /// erasure no digest of it is in any table. The candidate's LinkedIn profile URL holds
    /// `canary` as its slug.
    pub tax_id_digest_hex: String,
    pub session: PortalSessionId,
}

impl World {
    pub async fn new(pool: &PgPool, slug: &str, root: Arc<tempfile::TempDir>) -> Self {
        // The organization's first unit is in the US, and `create_business_unit` adds one in DE.
        let (org, us) = testing::create_organization(pool, slug).await;
        let eu = testing::create_business_unit(pool, org, "EU unit").await;
        let owner = testing::insert_user(
            pool,
            org,
            &format!("owner@{slug}.example"),
            OrgRole::Owner,
            None,
        )
        .await;
        let clock = Arc::new(ManualClock::new(Timestamp::UNIX_EPOCH));
        let local = LocalFsObjectStore::new(
            root.path().to_path_buf(),
            Secret::new(vec![7; 32]),
            1024 * 1024,
            clock,
        );
        let failing: &'static FailingProvider = Box::leak(Box::new(FailingProvider::default()));
        Self {
            pool: pool.clone(),
            org,
            eu,
            us,
            owner,
            store: Arc::new(FlakyStore::new(Arc::new(local))),
            root,
            failing,
            erasure: Erasure::with_test_providers(
                pool.clone(),
                providers_with(vec![&CandidateFiles, failing]),
            ),
        }
    }

    /// Stores a candidate of `unit` at `at` with `canary` in every piece of personal data: the
    /// name, the email, the phone, a review request's message and staff response, an AI
    /// evaluation's outcome, and a stored file; plus an `ai_scoring` grant and a portal session.
    pub async fn seed(
        &self,
        unit: BusinessUnitId,
        canary: &str,
        phone: u64,
        at: Timestamp,
    ) -> Seeded {
        let id = testing::insert_candidate(
            &self.pool,
            self.org,
            unit,
            self.owner,
            &format!("Name {canary}"),
            &format!("{canary}@example.com"),
            at,
        )
        .await;
        let phone_canary = format!("{phone:010}");
        system_execute_text(
            &self.pool,
            // The phone digest stays in `identity_number_marks` after erasure, by design: a keyed
            // digest with a unit and a counter, purged within 25 hours (ADR 0010 section 5).
            "UPDATE candidates SET phone = $2,
                 phone_digest = sha256(convert_to($2, 'UTF8'))
             WHERE id = $1",
            id.as_uuid(),
            &format!("+1{phone_canary}"),
        )
        .await;
        // The other keys: a profile URL whose slug is the canary, and a tax ID digest.
        system_execute_text(
            &self.pool,
            "UPDATE candidates SET linkedin_url = $2, tax_id_kind = 'cpf',
                 tax_id_digest = sha256(convert_to($2, 'UTF8'))
             WHERE id = $1",
            id.as_uuid(),
            &format!("https://www.linkedin.com/in/{canary}"),
        )
        .await;
        let tax_id_digest_hex = {
            use sha2::{Digest as _, Sha256};
            hex::encode(Sha256::digest(
                format!("https://www.linkedin.com/in/{canary}").as_bytes(),
            ))
        };
        let (session, _) = testing::insert_portal_session(
            &self.pool,
            self.org,
            unit,
            id,
            "sign-in@ats.veytor.test",
            at,
        )
        .await;
        append_consent(
            &self.pool,
            self.org,
            unit,
            id,
            Purpose::AiScoring,
            ConsentAction::Granted,
            1,
            None,
            at,
        )
        .await;
        let clock = Arc::new(ManualClock::new(at));
        let fake = Arc::new(FakeProvider::new());
        fake.respond_for(
            ai_feature::LLM_PURPOSE,
            json!({ "score": 70, "citations": [format!("Quote {canary}")] }),
        );
        let scorer = ScoringFeature::new(
            self.pool.clone(),
            ai_feature::fake_gateway(fake, clock.clone()),
            clock,
        );
        let ScoreOutcome::Stored(entry) = scorer
            .score(self.org, unit, id, Actor::System)
            .await
            .expect("score")
        else {
            panic!("the evaluation was not stored");
        };
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        repo::privacy_requests::insert(
            &mut tx,
            &PrivacyRequest {
                id: Uuid::new_v4(),
                business_unit_id: unit,
                candidate_id: id,
                kind: RequestKind::HumanReview,
                status: RequestStatus::Completed,
                ai_audit_entry_id: Some(entry),
                message: Some(format!("Message {canary}")),
                resolution: Some(Resolution::Confirmed),
                response: Some(format!("Response {canary}")),
                resolved_by: Some(self.owner),
                requested_by: RequestedBy::Candidate,
                due_at: at,
                execute_after: None,
                created_at: at,
                completed_at: Some(at),
                intake: ats_core::privacy::requests::Intake::default(),
                completeness: None,
            },
        )
        .await
        .expect("insert request");
        tx.commit().await.expect("commit");
        self.store
            .put(
                &candidate_file_key(self.org.as_uuid(), id),
                &pdf_with(canary),
                ContentKind::Pdf,
            )
            .await
            .expect("store the file");
        Seeded {
            unit,
            id,
            canary: canary.to_owned(),
            phone_canary,
            tax_id_digest_hex,
            session,
        }
    }

    /// Runs the object deletion job's work for `request`, against the world's store.
    pub async fn delete_objects(&self, request: Uuid) -> Result<u64, jobs::PrivacyJobFailed> {
        jobs::delete_objects(
            &self.pool,
            Some(self.store.as_ref() as &dyn ObjectStore),
            DeleteObjects {
                organization_id: self.org.as_uuid(),
                erasure_request_id: request,
            },
        )
        .await
    }

    /// Whether any file under the store's root contains `needle`.
    pub fn stored_bytes_contain(&self, needle: &str) -> bool {
        files_contain(self.root.path(), needle.as_bytes())
    }
}

fn files_contain(dir: &std::path::Path, needle: &[u8]) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let path = entry.path();
        if path.is_dir() {
            files_contain(&path, needle)
        } else {
            std::fs::read(&path)
                .map(|bytes| bytes.windows(needle.len()).any(|window| window == needle))
                .unwrap_or(false)
        }
    })
}

/// Runs `sql` with `$1` bound, in system scope.
pub async fn system_execute(pool: &PgPool, sql: &str, first: Uuid) {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(sql)
        .bind(first)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

/// Runs `sql` with `$1` and the text `$2` bound, in system scope.
pub async fn system_execute_text(pool: &PgPool, sql: &str, first: Uuid, second: &str) {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(sql)
        .bind(first)
        .bind(second)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

/// Every row of every table in the `public` and `underway` schemas as JSON text, read in system
/// scope: the whole database a canary could hide in, job payloads included.
pub async fn dump_database(pool: &PgPool) -> String {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    let tables: Vec<(String, String)> = sqlx::query_as(
        "SELECT table_schema::text, table_name::text FROM information_schema.tables
         WHERE table_schema IN ('public', 'underway') AND table_type = 'BASE TABLE'
         ORDER BY 1, 2",
    )
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    let mut dump = String::new();
    for (schema, table) in tables {
        let rows: Vec<String> = sqlx::query_scalar(&format!(
            "SELECT row_to_json(t)::text FROM \"{schema}\".\"{table}\" t"
        ))
        .fetch_all(&mut *tx)
        .await
        .unwrap();
        for row in rows {
            dump.push_str(&table);
            dump.push(' ');
            dump.push_str(&row);
            dump.push('\n');
        }
    }
    tx.commit().await.unwrap();
    dump
}

/// The rows of `table` that mention `id`, read in system scope, sorted.
pub async fn rows_about(pool: &PgPool, table: &str, id: Uuid) -> Vec<String> {
    testing::snapshot(pool, table)
        .await
        .into_iter()
        .filter(|row| row.contains(&id.to_string()))
        .collect()
}

/// How many `audit_logs` rows of `action` are about `candidate`.
pub async fn audit_count(pool: &PgPool, action: &str, candidate: CandidateId) -> usize {
    testing::snapshot(pool, "audit_logs")
        .await
        .into_iter()
        .filter(|row| {
            row.contains(&format!("\"action\":\"{action}\""))
                && row.contains(&candidate.to_string())
        })
        .count()
}
