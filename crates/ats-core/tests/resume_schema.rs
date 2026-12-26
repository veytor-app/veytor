//! Resume parsing and matching storage guarantees under the application database role.

use ats_core::ai::ManualClock;
use ats_core::db;
use ats_core::fit::MatchSettings;
use ats_core::ids::{BusinessUnitId, CandidateId, OrganizationId, UserId};
use ats_core::portal;
use ats_core::privacy::ExportAudience;
use ats_core::privacy::registry::{self, CandidateRef, CurrentKeys, PROVIDERS};
use ats_core::testing::{self, TestDatabase, pipeline::insert_application, tenant_tx};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

const AT: &str = "2026-01-01T09:00:00Z";
const CHECK_VIOLATION: &str = "23514";
const UNIQUE_VIOLATION: &str = "23505";
const FOREIGN_KEY_VIOLATION: &str = "23503";
const RLS_VIOLATION: &str = "42501";

/// Every statement gets the same parameters: `$1` organization, `$2` unit, `$3` candidate,
/// `$4` job, `$5` application, `$6` document, `$7` parse.
const PARAMETERS: &str =
    "WITH p AS (SELECT $1::uuid AS org, $2::uuid AS unit, $3::uuid AS candidate,
    $4::uuid AS job, $5::uuid AS application, $6::uuid AS document, $7::uuid AS parse) ";

const DOCUMENT: &str = "
INSERT INTO candidate_documents (id, organization_id, business_unit_id, candidate_id,
    application_id, kind, object_key, content_kind, size_bytes, sha256, created_at)
SELECT document, org, unit, candidate, application, 'resume', 'key/' || document, 'pdf', 10,
    repeat('a', 64), now() FROM p";

const PARSE: &str = "
INSERT INTO resume_parses (id, organization_id, business_unit_id, candidate_id, document_id,
    status, extractor, parser_version, received_on, created_at)
SELECT parse, org, unit, candidate, document, 'pending', 'pdf_text', 'rp1', '2026-01-01', now()
FROM p";

const SKILL_EMBEDDING: &str = "
INSERT INTO candidate_skill_embeddings (organization_id, business_unit_id, candidate_id,
    resume_parse_id, skill_index, text_digest, provider, model, dimensions, config_digest,
    embedding, consent_grant_id)
SELECT org, unit, candidate, parse, 0, sha256('rust'), 'fake', 'model', 3, repeat('b', 64),
    '[1,2,3]', gen_random_uuid() FROM p";

const CRITERION_EMBEDDING: &str = "
INSERT INTO job_criterion_embeddings (organization_id, business_unit_id, job_id, criterion_id,
    text_digest, provider, model, dimensions, config_digest, embedding)
SELECT org, unit, job, '00000000-0000-4000-8000-000000000001', sha256('rust'), 'fake', 'model', 3,
    repeat('b', 64), '[1,2,3]' FROM p";

const EVALUATION: &str = "
INSERT INTO application_fit_evaluations (id, organization_id, business_unit_id, application_id,
    application_created_at, candidate_id, job_id, resume_parse_id, settings, settings_version,
    criteria_digest, consent_grant_id, config_digest, overall_skill_sim, recent_skill_sim,
    fit_raw, score_halves, score_100, tier, criteria_details, ai_audit_entry_id, revision,
    evaluated_at)
SELECT gen_random_uuid(), org, unit, application, now(), candidate, job, parse, '{}', 1,
    sha256('criteria'), gen_random_uuid(), repeat('b', 64), 800, 800, 800, 8, 80, 'high', '[]',
    gen_random_uuid(), 1, now() FROM p";

const EXPLANATION: &str = "
INSERT INTO fit_explanations (id, organization_id, business_unit_id, candidate_id, job_id,
    application_id, input_hash, resume_parse_id, status, created_at)
SELECT gen_random_uuid(), org, unit, candidate, job, application, sha256('input'), parse,
    'pending', now() FROM p";

const CALL_CLAIM: &str = "
INSERT INTO ai_fit_call_claims (id, organization_id, business_unit_id, candidate_id,
    application_id, purpose, input_hash, calls)
SELECT gen_random_uuid(), org, unit, candidate, application, 'fit.embed', sha256('input'), 1
FROM p";

const RECEIPT: &str = "
INSERT INTO inbound_email_receipts (id, organization_id, business_unit_id, message_digest, job_id,
    candidate_created, candidate_id, document_ids, created_by, created_at)
SELECT gen_random_uuid(), org, unit, sha256('message'), NULL, false, candidate, ARRAY[document],
    jsonb_build_object('kind', 'user', 'id', gen_random_uuid()), now() FROM p";

const RESCORE_RUN: &str = "
INSERT INTO job_rescore_runs (organization_id, business_unit_id, job_id, calibration_version,
    match_settings_version, reason, created_at)
SELECT org, unit, job, 0, 2, 'match_settings', now() FROM p";

const RECOVERY_ATTEMPT: &str = "
INSERT INTO job_rescore_recovery_attempts (organization_id, business_unit_id, job_id,
    calibration_version, match_settings_version, application_id, evidence_key, attempts)
SELECT org, unit, job, 0, 2, application, sha256('evidence'), 1 FROM p";

/// In an order that satisfies the foreign keys.
const ROWS: [(&str, &str); 12] = [
    ("candidate_documents", DOCUMENT),
    ("resume_parses", PARSE),
    ("candidate_skill_embeddings", SKILL_EMBEDDING),
    ("job_criterion_embeddings", CRITERION_EMBEDDING),
    ("application_fit_evaluations", EVALUATION),
    ("fit_explanations", EXPLANATION),
    ("inbound_email_receipts", RECEIPT),
    ("job_rescore_runs", RESCORE_RUN),
    ("job_rescore_recovery_attempts", RECOVERY_ATTEMPT),
    ("ai_fit_call_claims", CALL_CLAIM),
    (
        "applications",
        "UPDATE applications SET resume_document_id = p.document FROM p WHERE id = p.application",
    ),
    // A trigger wrote the row of the tenant's application; an erasure deletes it. Last, so the
    // policy loops below leave it to the tenancy and ranking state tests.
    (
        "application_ranking_states",
        "INSERT INTO application_ranking_states (organization_id, business_unit_id, job_id,
             application_id, candidate_id, application_created_at)
         SELECT org, unit, job, application, candidate, now() FROM p
         ON CONFLICT (organization_id, application_id) DO UPDATE SET fit_raw = 1",
    ),
];

#[derive(Clone, Copy)]
struct Tenant {
    org: OrganizationId,
    ids: [Uuid; 7],
}

async fn database() -> (TestDatabase, PgPool) {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    (database, pool)
}

async fn tenant(pool: &PgPool, name: &str) -> Tenant {
    let (org, unit) = testing::create_organization(pool, name).await;
    let actor = UserId::new();
    let at = AT.parse().unwrap();
    let email = format!("{name}@example.test");
    let candidate =
        testing::insert_candidate(pool, org, unit, actor, "Example Candidate", &email, at).await;
    let fixture = insert_application(pool, org, unit, candidate, actor, at).await;
    Tenant {
        org,
        ids: [
            org.as_uuid(),
            unit.as_uuid(),
            candidate.as_uuid(),
            fixture.job_id,
            fixture.application_id,
            Uuid::new_v4(),
            Uuid::new_v4(),
        ],
    }
}

/// A transaction scoped to one organization.
async fn scoped(pool: &PgPool, org: OrganizationId) -> Transaction<'_, Postgres> {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(org.as_uuid().to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    tx
}

async fn run(
    tx: &mut Transaction<'_, Postgres>,
    sql: &str,
    ids: [Uuid; 7],
) -> Result<u64, sqlx::Error> {
    let sql = format!("{PARAMETERS}{sql}");
    let mut query = sqlx::query(&sql);
    for id in ids {
        query = query.bind(id);
    }
    query
        .execute(&mut **tx)
        .await
        .map(|done| done.rows_affected())
}

fn code(result: Result<u64, sqlx::Error>) -> String {
    let error = result.expect_err("the database must refuse the statement");
    error
        .as_database_error()
        .and_then(|error| error.code())
        .expect("a database error code")
        .into_owned()
}

async fn seed(pool: &PgPool, t: &Tenant) {
    let mut tx = scoped(pool, t.org).await;
    for (table, sql) in ROWS {
        assert_eq!(run(&mut tx, sql, t.ids).await.unwrap(), 1, "{table}");
    }
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn every_new_table_isolates_organizations() {
    let (_database, pool) = database().await;
    let first = tenant(&pool, "first").await;
    let second = tenant(&pool, "second").await;
    seed(&pool, &first).await;

    for (table, _) in &ROWS[1..9] {
        let mut tx = scoped(&pool, second.org).await;
        let visible: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM {table}"))
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        assert_eq!(visible, 0, "{table}");
        let deleted = sqlx::query(&format!("DELETE FROM {table}"))
            .execute(&mut *tx)
            .await
            .unwrap();
        assert_eq!(deleted.rows_affected(), 0, "{table}");
    }
    // Writing as the other organization is refused by the policy.
    for (table, sql) in &ROWS[1..9] {
        let mut tx = scoped(&pool, second.org).await;
        let done = run(&mut tx, sql, first.ids).await;
        assert_eq!(code(done), RLS_VIOLATION, "{table}");
    }
    // An own row cannot point at another organization's records. The keys that are not tenant
    // scoped are changed, so the foreign key is the only reason left to refuse the row.
    let mut mixed = first.ids;
    mixed[0] = second.org.as_uuid();
    for (table, sql) in &ROWS[1..9] {
        let mut ids = mixed;
        if *table == "resume_parses" {
            ids[6] = Uuid::new_v4();
        }
        let sql = sql
            .replace("parse, 0, sha256", "parse, 1, sha256")
            .replace("000000000001", "000000000002")
            .replace("'message'", "'another'")
            .replace("'input'", "'another input'")
            .replace("job, 0, 2", "job, 1, 2");
        let mut tx = scoped(&pool, second.org).await;
        let done = run(&mut tx, &sql, ids).await;
        assert_eq!(code(done), FOREIGN_KEY_VIOLATION, "{table}");
    }
}

#[tokio::test]
async fn a_record_cannot_name_the_document_of_another_candidate() {
    let (_database, pool) = database().await;
    let t = tenant(&pool, "owner").await;
    let unit = BusinessUnitId::from_uuid(t.ids[1]);
    let other = testing::insert_candidate(
        &pool,
        t.org,
        unit,
        UserId::new(),
        "Other Candidate",
        "other@example.test",
        AT.parse().unwrap(),
    )
    .await;
    // A document of the other candidate, who has no application.
    let mut theirs = t.ids;
    theirs[2] = other.as_uuid();
    let mut tx = scoped(&pool, t.org).await;
    let document = DOCUMENT.replace("application, 'resume'", "NULL, 'resume'");
    assert_eq!(run(&mut tx, &document, theirs).await.unwrap(), 1);
    tx.commit().await.unwrap();

    for (table, sql) in [ROWS[1], ROWS[8]] {
        let mut tx = scoped(&pool, t.org).await;
        let done = run(&mut tx, sql, t.ids).await;
        assert_eq!(code(done), FOREIGN_KEY_VIOLATION, "{table}");
    }
}

#[tokio::test]
async fn an_existing_document_is_an_accepted_fast_apply_document_with_its_file_digest() {
    let (_database, pool) = database().await;
    let t = tenant(&pool, "document").await;
    let mut tx = scoped(&pool, t.org).await;
    run(&mut tx, DOCUMENT, t.ids).await.unwrap();
    let (channel, review, digest): (String, String, bool) = sqlx::query_as(
        "SELECT channel, review_status, content_sha256 = decode(sha256, 'hex')
         FROM candidate_documents",
    )
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert_eq!(
        (channel.as_str(), review.as_str(), digest),
        ("fast_apply", "accepted", true)
    );
}

#[tokio::test]
async fn the_constraints_refuse_inconsistent_rows() {
    let (_database, pool) = database().await;
    let t = tenant(&pool, "checks").await;
    seed(&pool, &t).await;

    for (sql, expected) in [
        // A sender digest belongs to inbound email, and only to it.
        (
            "UPDATE candidate_documents SET channel = 'inbound_email'",
            CHECK_VIOLATION,
        ),
        (
            "UPDATE candidate_documents SET sender_key_digest = sha256('a')",
            CHECK_VIOLATION,
        ),
        // The text and its digest come together and agree.
        (
            "UPDATE resume_parses SET source_text = 'text'",
            CHECK_VIOLATION,
        ),
        (
            "UPDATE resume_parses SET source_text = 'text', source_text_sha256 = sha256('other')",
            CHECK_VIOLATION,
        ),
        (
            "UPDATE resume_parses SET status = 'succeeded'",
            CHECK_VIOLATION,
        ),
        (
            "UPDATE resume_parses SET status = 'failed'",
            CHECK_VIOLATION,
        ),
        (
            "UPDATE resume_parses SET failure_code = 'unreadable'",
            CHECK_VIOLATION,
        ),
        // OCR text is AI-derived, so it names its grant.
        (
            "UPDATE resume_parses SET extractor = 'vision_ocr', source_text = 'text',
                 source_text_sha256 = sha256('text')",
            CHECK_VIOLATION,
        ),
        (
            "UPDATE candidate_skill_embeddings SET dimensions = 4",
            CHECK_VIOLATION,
        ),
        (
            "UPDATE job_criterion_embeddings SET dimensions = 4",
            CHECK_VIOLATION,
        ),
        (
            "UPDATE application_fit_evaluations SET score_100 = 70",
            CHECK_VIOLATION,
        ),
        (
            "UPDATE application_fit_evaluations SET tier = 'low'",
            CHECK_VIOLATION,
        ),
        (
            "UPDATE jobs SET match_settings_version = 0",
            CHECK_VIOLATION,
        ),
        (
            "UPDATE job_rescore_recovery_attempts SET attempts = 4",
            CHECK_VIOLATION,
        ),
        (
            "UPDATE job_rescore_runs SET evidence_revision = -1",
            CHECK_VIOLATION,
        ),
        (
            "UPDATE job_rescore_runs SET incomplete_at = now(), incomplete_reason = 'other'",
            CHECK_VIOLATION,
        ),
        // One evaluation per application, and one receipt per message and destination, where no
        // job is one destination.
        (
            "INSERT INTO inbound_email_receipts SELECT gen_random_uuid(), organization_id,
                 business_unit_id, message_digest, job_id, sender_authentication,
                 candidate_created, candidate_id, document_ids, created_by, created_at
             FROM inbound_email_receipts",
            UNIQUE_VIOLATION,
        ),
    ] {
        let mut tx = scoped(&pool, t.org).await;
        let done = run(&mut tx, sql, t.ids).await;
        assert_eq!(code(done), expected, "{sql}");
    }

    let mut tx = scoped(&pool, t.org).await;
    let done = run(&mut tx, EVALUATION, t.ids).await;
    assert_eq!(code(done), UNIQUE_VIOLATION);
}

#[tokio::test]
async fn the_shared_rescore_tables_hold_the_recovery_state() {
    let (_database, pool) = database().await;
    let t = tenant(&pool, "rescore").await;
    seed(&pool, &t).await;

    let mut tx = scoped(&pool, t.org).await;
    let (revision, pending): (i32, Option<i32>) =
        sqlx::query_as("SELECT evidence_revision, pending_recovery_revision FROM job_rescore_runs")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    assert_eq!((revision, pending), (0, None));
    for reason in ["attempts_exhausted", "settlement_failed"] {
        let done = sqlx::query(
            "UPDATE job_rescore_runs SET incomplete_at = now(), incomplete_reason = $1",
        )
        .bind(reason)
        .execute(&mut *tx)
        .await
        .unwrap();
        assert_eq!(done.rows_affected(), 1, "{reason}");
    }
    // New evidence gives the same application its own budget.
    let other_evidence = RECOVERY_ATTEMPT.replace("'evidence'", "'other evidence'");
    assert_eq!(run(&mut tx, &other_evidence, t.ids).await.unwrap(), 1);
    let done = run(&mut tx, RECOVERY_ATTEMPT, t.ids).await;
    assert_eq!(code(done), UNIQUE_VIOLATION);

    let locking: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM pg_constraint
         WHERE contype = 'f' AND conrelid = 'job_rescore_recovery_attempts'::regclass
             AND confrelid IN ('applications'::regclass, 'candidates'::regclass)",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(locking, 0);
}

#[tokio::test]
async fn every_job_has_the_default_match_settings() {
    let (_database, pool) = database().await;
    let t = tenant(&pool, "settings").await;
    let mut tx = scoped(&pool, t.org).await;
    let (settings, version): (serde_json::Value, i32) =
        sqlx::query_as("SELECT match_settings, match_settings_version FROM jobs")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    assert_eq!(
        serde_json::from_value::<MatchSettings>(settings).unwrap(),
        MatchSettings::default()
    );
    assert_eq!(version, 1);
}

#[tokio::test]
async fn an_export_or_erasure_fails_closed_while_nothing_handles_a_parsing_record() {
    let (_database, pool) = database().await;
    let provider = PROVIDERS
        .iter()
        .find(|provider| provider.tables().contains(&"resume_parses"))
        .unwrap();
    // Without the foreign keys each table can hold a row by itself.
    sqlx::query(
        "DO $$
         DECLARE key record;
         BEGIN
             FOR key IN SELECT conrelid::regclass AS held, conname FROM pg_constraint
                 WHERE contype = 'f' AND conrelid IN ('resume_parses'::regclass,
                     'candidate_skill_embeddings'::regclass,
                     'application_fit_evaluations'::regclass,
                     'fit_explanations'::regclass,
                     'ai_fit_call_claims'::regclass,
                     'job_rescore_recovery_attempts'::regclass,
                     'application_ranking_states'::regclass,
                     'inbound_email_receipts'::regclass)
             LOOP
                 EXECUTE format('ALTER TABLE %s DROP CONSTRAINT %I', key.held, key.conname);
             END LOOP;
         END
         $$",
    )
    .execute(&pool)
    .await
    .unwrap();

    let at = AT.parse().unwrap();
    let clock = ManualClock::new(at);
    for table in provider.tables() {
        let t = tenant(&pool, &table.replace('_', "-")).await;
        let unit = BusinessUnitId::from_uuid(t.ids[1]);
        let candidate = CandidateId::from_uuid(t.ids[2]);
        let reference = CandidateRef {
            business_unit_id: unit,
            candidate_id: candidate,
            at,
        };
        let email = format!("{table}@portal.example.test");
        let (_, token) =
            testing::insert_portal_session(&pool, t.org, unit, candidate, &email, at).await;
        let principal =
            portal::sessions::authenticate(&pool, &testing::digest_keys(), &token, &clock)
                .await
                .unwrap()
                .unwrap();
        let audience = ExportAudience::Candidate(principal);
        let current = CurrentKeys::default();

        let mut tx = tenant_tx(&pool, t.org).await;
        let section = provider
            .export(&mut tx, &reference, &audience, &current)
            .await;
        let section = section.unwrap();
        assert_eq!(section["resume_parses"], serde_json::json!([]), "{table}");
        assert_eq!(section["omitted"], serde_json::json!([]), "{table}");
        let keys = provider.erase(&mut tx, &reference, &current).await;
        assert!(keys.unwrap().is_empty(), "{table}");
        tx.commit().await.unwrap();

        let sql = ROWS.iter().find(|(name, _)| name == table).unwrap().1;
        let mut tx = scoped(&pool, t.org).await;
        assert_eq!(run(&mut tx, sql, t.ids).await.unwrap(), 1, "{table}");
        tx.commit().await.unwrap();

        let mut tx = tenant_tx(&pool, t.org).await;
        let export = provider
            .export(&mut tx, &reference, &audience, &current)
            .await;
        // Every table of the provider has an export, so none fails closed.
        assert!(
            !matches!(export, Err(registry::PrivacyError::Database(_))),
            "{table}"
        );
        assert!(
            provider.erase(&mut tx, &reference, &current).await.is_ok(),
            "{table}"
        );
    }
}

#[tokio::test]
async fn erasure_releases_a_selected_resume_document_and_deletes_the_parsing_records() {
    let (_database, pool) = database().await;
    let t = tenant(&pool, "erased").await;
    let mut tx = scoped(&pool, t.org).await;
    for (table, sql) in ROWS {
        assert_eq!(run(&mut tx, sql, t.ids).await.unwrap(), 1, "{table}");
    }
    let selected = sqlx::query(
        "UPDATE applications SET resume_document_id = (SELECT id FROM candidate_documents)",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    assert_eq!(selected.rows_affected(), 1);
    tx.commit().await.unwrap();

    let provider = PROVIDERS
        .iter()
        .find(|provider| provider.tables().contains(&"resume_parses"))
        .unwrap();
    let reference = CandidateRef {
        business_unit_id: BusinessUnitId::from_uuid(t.ids[1]),
        candidate_id: CandidateId::from_uuid(t.ids[2]),
        at: AT.parse().unwrap(),
    };
    let mut tx = tenant_tx(&pool, t.org).await;
    provider
        .erase(&mut tx, &reference, &CurrentKeys::default())
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let mut tx = scoped(&pool, t.org).await;
    for table in [
        "resume_parses",
        "candidate_skill_embeddings",
        "application_fit_evaluations",
        "fit_explanations",
        "ai_fit_call_claims",
        "inbound_email_receipts",
    ] {
        let left: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM {table}"))
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        assert_eq!(left, 0, "{table}");
    }
    // The later providers delete the documents: nothing of this epic refers to them any more.
    let deleted = sqlx::query("DELETE FROM candidate_documents")
        .execute(&mut *tx)
        .await
        .unwrap();
    assert_eq!(deleted.rows_affected(), 1);
}
