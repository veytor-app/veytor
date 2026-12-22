//! Fast Apply storage guarantees under the application database role.

use ats_core::db;
use ats_core::fast_apply::{
    DocumentContentKind, KnockoutAnswer, PendingConsent, ShownPrivacyNotice, SubmissionUpload,
    SubmittedContact,
};
use ats_core::ids::{BusinessUnitId, OrganizationId, UserId};
use ats_core::privacy::registry::{self, CandidateRef, PROVIDERS};
use ats_core::testing::{self, TestDatabase, pipeline::insert_application, tenant_tx};
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

const AT: &str = "2026-01-01T09:00:00Z";

/// One organization with a candidate, a job, and the candidate's application to it.
struct Tenant {
    org: OrganizationId,
    unit: BusinessUnitId,
    candidate: Uuid,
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
    let actor = UserId::new();
    let at = AT.parse().unwrap();
    let candidate = testing::insert_candidate(
        pool,
        org,
        unit,
        actor,
        "Example Candidate",
        &format!("{name}@example.test"),
        at,
    )
    .await;
    let fixture = insert_application(pool, org, unit, candidate, actor, at).await;
    Tenant {
        org,
        unit,
        candidate: candidate.as_uuid(),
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

/// Runs `sql` with `$1` organization, `$2` unit, `$3` candidate, `$4` job, `$5` application and
/// `$6` a given ID.
async fn run(conn: &mut PgConnection, sql: &str, t: &Tenant, id: Uuid) -> Result<u64, sqlx::Error> {
    sqlx::query(sql)
        .bind(t.org.as_uuid())
        .bind(t.unit.as_uuid())
        .bind(t.candidate)
        .bind(t.job)
        .bind(t.application)
        .bind(id)
        .execute(conn)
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

const CHECK_VIOLATION: &str = "23514";
const FOREIGN_KEY_VIOLATION: &str = "23503";
const RLS_VIOLATION: &str = "42501";

const DOCUMENT: &str = "
INSERT INTO candidate_documents (id, organization_id, business_unit_id, candidate_id,
    application_id, kind, object_key, content_kind, size_bytes, sha256, file_name, created_at)
VALUES ($6, $1, $2, $3, $5, 'resume', 'key/' || $4::uuid, 'pdf', 10, repeat('a', 64), 'cv.pdf', now())";

const SUBMISSION: &str = "
INSERT INTO application_submissions (id, organization_id, business_unit_id, job_id, reference,
    contact_key_kind, contact_key_digest, submitted_contact, upload, knockout_answers,
    knockout_flagged, privacy_notice, form_revision, source, pending_consents, created_at)
SELECT $6, $1, $2, $4, '0123ABCD', 'email', sha256('key'), '{}', '{}', '[]', false, '{}', 'r1',
    'career_site', '[]', now()
WHERE $3::uuid IS NOT NULL AND $5::uuid IS NOT NULL";

const SESSION: &str = "
INSERT INTO application_confirmation_sessions (id, organization_id, business_unit_id,
    application_submission_id, proof_kind, proof_key_digest, evidence_message_id, token_sha256,
    created_at, expires_at)
SELECT gen_random_uuid(), $1, $2, $6, 'email', sha256('key'), 'id@example.test',
    sha256(gen_random_uuid()::text::bytea), now(), now() + interval '30 minutes'
WHERE $3::uuid IS NOT NULL AND $4::uuid IS NOT NULL AND $5::uuid IS NOT NULL";

const LINK: &str = "
INSERT INTO portal_links (id, organization_id, business_unit_id, kind,
    application_submission_id, token_sha256, message_id, proof_kind, proof_key_digest,
    created_at, expires_at)
SELECT gen_random_uuid(), $1, $2, 'application_confirmation', $6, sha256(gen_random_uuid()::text::bytea),
    'id@example.test', 'email', sha256('key'), now(), now() + interval '1 day'
WHERE $3::uuid IS NOT NULL AND $4::uuid IS NOT NULL AND $5::uuid IS NOT NULL";

const DROP: &str = "
INSERT INTO job_intake_drops (organization_id, business_unit_id, job_id, reason, dropped_count,
    last_dropped_at)
SELECT $1, $2, $4, 'limit', 1, now()
WHERE $3::uuid IS NOT NULL AND $5::uuid IS NOT NULL AND $6::uuid IS NOT NULL";

const ORPHAN: &str = "
INSERT INTO upload_orphans (id, organization_id, business_unit_id, object_key, created_at)
SELECT $6, $1, $2, 'orphan/' || $6::text, now()
WHERE $3::uuid IS NOT NULL AND $4::uuid IS NOT NULL AND $5::uuid IS NOT NULL";

const EMAIL_WINDOW: &str = "
INSERT INTO confirmation_email_windows (organization_id, business_unit_id, contact_key_digest,
    day, sent)
SELECT $1, $2, sha256($6::text::bytea), current_date, 1
WHERE $3::uuid IS NOT NULL AND $4::uuid IS NOT NULL AND $5::uuid IS NOT NULL";

const EMAIL_DAY: &str = "
INSERT INTO confirmation_email_days (organization_id, day, sent)
SELECT $1, current_date, 1
WHERE $2::uuid IS NOT NULL AND $3::uuid IS NOT NULL AND $4::uuid IS NOT NULL
    AND $5::uuid IS NOT NULL AND $6::uuid IS NOT NULL";

const CONFIRM: &str = "
UPDATE application_submissions
SET confirmed_at = now(), confirmed_via = 'email_link', kind = 'initial', candidate_id = $3,
    application_id = $5, document_id = $6
WHERE organization_id = $1 AND business_unit_id = $2 AND job_id = $4";

#[tokio::test]
async fn every_new_table_isolates_organizations() {
    let (_database, pool) = database().await;
    let first = tenant(&pool, "first").await;
    let second = tenant(&pool, "second").await;
    let (document, submission, orphan) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let rows = [
        (DOCUMENT, document),
        (SUBMISSION, submission),
        (SESSION, submission),
        (LINK, submission),
        (DROP, submission),
        (ORPHAN, orphan),
        (EMAIL_WINDOW, orphan),
        (EMAIL_DAY, orphan),
    ];

    let mut tx = scoped(&pool, first.org).await;
    for (sql, id) in rows {
        assert_eq!(run(&mut tx, sql, &first, id).await.unwrap(), 1, "{sql}");
    }
    tx.commit().await.unwrap();

    for table in [
        "candidate_documents",
        "application_submissions",
        "application_confirmation_sessions",
        "job_intake_drops",
        "upload_orphans",
        "confirmation_email_windows",
        "confirmation_email_days",
    ] {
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
    for (sql, _) in rows {
        let mut tx = scoped(&pool, second.org).await;
        assert_eq!(
            code(run(&mut tx, sql, &first, Uuid::new_v4()).await),
            RLS_VIOLATION,
            "{sql}"
        );
    }
    // An own row cannot point at another organization's job, candidate, unit, or submission.
    let mixed = Tenant {
        org: second.org,
        ..first
    };
    for (sql, id) in [
        (DOCUMENT, Uuid::new_v4()),
        (SUBMISSION, Uuid::new_v4()),
        (SESSION, submission),
        (DROP, submission),
        (ORPHAN, Uuid::new_v4()),
    ] {
        let mut tx = scoped(&pool, second.org).await;
        assert_eq!(
            // Another reason: the row of the first organization holds (job, `limit`).
            code(run(&mut tx, &sql.replace("'limit'", "'cap'"), &mixed, id).await),
            FOREIGN_KEY_VIOLATION,
            "{sql}"
        );
    }
}

#[tokio::test]
async fn a_confirmation_sets_all_of_its_columns_or_none() {
    let (_database, pool) = database().await;
    let t = tenant(&pool, "confirm").await;
    let (document, submission) = (Uuid::new_v4(), Uuid::new_v4());
    let mut tx = scoped(&pool, t.org).await;
    run(&mut tx, DOCUMENT, &t, document).await.unwrap();
    run(&mut tx, SUBMISSION, &t, submission).await.unwrap();
    tx.commit().await.unwrap();

    let mut tx = scoped(&pool, t.org).await;
    let partial = "UPDATE application_submissions SET confirmed_at = now() \
                   WHERE organization_id = $1 AND business_unit_id = $2 AND job_id = $4 \
                   AND $3::uuid IS NOT NULL AND $5::uuid IS NOT NULL AND $6::uuid IS NOT NULL";
    assert_eq!(
        code(run(&mut tx, partial, &t, document).await),
        CHECK_VIOLATION
    );
    let mut tx = scoped(&pool, t.org).await;
    assert_eq!(run(&mut tx, CONFIRM, &t, document).await.unwrap(), 1);
}

#[tokio::test]
async fn the_widened_constraints_accept_only_the_specified_values() {
    let (_database, pool) = database().await;
    let t = tenant(&pool, "widened").await;
    let accepted = [
        "UPDATE candidates SET created_by = jsonb_build_object('kind', 'candidate', 'id', id) WHERE id = $3",
        "UPDATE applications SET source = 'job_board', source_detail = 'indeed', knockout_flagged = true,
             created_by = jsonb_build_object('kind', 'candidate', 'id', candidate_id) WHERE id = $5",
        "INSERT INTO stage_transitions (id, organization_id, business_unit_id, job_id, application_id,
             to_stage_id, moved_by, moved_at)
         SELECT $6, $1, $2, $4, $5, current_stage_id,
             jsonb_build_object('kind', 'candidate', 'id', $3::uuid), now()
         FROM applications WHERE id = $5",
    ];
    let refused = [
        "UPDATE candidates SET created_by = jsonb_build_object('kind', 'candidate', 'id', $6) WHERE id = $3",
        "UPDATE applications SET created_by = jsonb_build_object('kind', 'candidate', 'id', $6) WHERE id = $5",
        "UPDATE applications SET source = 'careers' WHERE id = $5",
        "UPDATE applications SET source_detail = 'indeed' WHERE id = $5",
        "UPDATE organizations SET confirmation_email_daily_ceiling = 99 WHERE id = $1",
        "UPDATE organizations SET confirmation_email_daily_ceiling = 100001 WHERE id = $1",
    ];
    // Every statement gets all six parameters, whether it names them or not.
    let with_all = |sql: &str| {
        format!(
            "WITH p AS (SELECT $1::uuid, $2::uuid, $3::uuid, $4::uuid, $5::uuid, $6::uuid) {sql}"
        )
    };
    for sql in accepted {
        let mut tx = scoped(&pool, t.org).await;
        let done = run(&mut tx, &with_all(sql), &t, Uuid::new_v4()).await;
        assert_eq!(done.unwrap(), 1, "{sql}");
    }
    for sql in refused {
        let mut tx = scoped(&pool, t.org).await;
        let done = run(&mut tx, &with_all(sql), &t, Uuid::new_v4()).await;
        assert_eq!(code(done), CHECK_VIOLATION, "{sql}");
    }
    let ceiling: i32 = {
        let mut tx = scoped(&pool, t.org).await;
        sqlx::query_scalar("SELECT confirmation_email_daily_ceiling FROM organizations")
            .fetch_one(&mut *tx)
            .await
            .unwrap()
    };
    assert_eq!(ceiling, 1000);
}

#[tokio::test]
async fn the_ledger_accepts_the_application_form_source() {
    let (_database, pool) = database().await;
    let t = tenant(&pool, "ledger").await;
    let grant = "
        INSERT INTO privacy_consents (id, organization_id, business_unit_id, candidate_id, purpose,
            action, notice_pack_id, notice_version, notice_sha256, locale, source, occurred_at)
        SELECT $6, $1, $2, $3, 'ai_scoring', 'granted', 'generic', 1, repeat('a', 64), 'en-US',
            'application_form', now()
        WHERE $4::uuid IS NOT NULL AND $5::uuid IS NOT NULL";
    let mut tx = scoped(&pool, t.org).await;
    assert_eq!(run(&mut tx, grant, &t, Uuid::new_v4()).await.unwrap(), 1);
}

#[tokio::test]
async fn an_export_or_erasure_fails_closed_while_nothing_handles_a_fast_apply_record() {
    let (_database, pool) = database().await;
    let t = tenant(&pool, "closed").await;
    let provider = PROVIDERS
        .iter()
        .find(|provider| provider.tables().contains(&"candidate_documents"))
        .unwrap();
    let reference = CandidateRef {
        business_unit_id: t.unit,
        candidate_id: ats_core::ids::CandidateId::from_uuid(t.candidate),
        at: AT.parse().unwrap(),
    };

    let mut tx = tenant_tx(&pool, t.org).await;
    assert!(
        provider
            .erase(&mut tx, &reference)
            .await
            .unwrap()
            .is_empty()
    );
    tx.commit().await.unwrap();
    let mut insert = scoped(&pool, t.org).await;
    run(&mut insert, DOCUMENT, &t, Uuid::new_v4())
        .await
        .unwrap();
    insert.commit().await.unwrap();
    let mut tx = tenant_tx(&pool, t.org).await;
    assert!(matches!(
        provider.erase(&mut tx, &reference).await,
        Err(registry::PrivacyError::Database(_))
    ));
}

/// Whether a value reads as one of the JSON column types.
type Parses = fn(Value) -> bool;

#[test]
fn the_json_columns_reject_unknown_members_and_default_optional_ones() {
    let contact: SubmittedContact =
        serde_json::from_value(json!({ "full_name": "Example" })).unwrap();
    assert!(contact.email.is_none() && contact.phone.is_none());
    let upload: SubmissionUpload = serde_json::from_value(json!({
        "object_key": "k", "content_kind": "docx", "size_bytes": 1, "sha256": "s"
    }))
    .unwrap();
    assert_eq!(upload.content_kind, DocumentContentKind::Docx);

    let shapes: [(Value, Parses); 5] = [
        (json!({ "full_name": "Example" }), |v| {
            serde_json::from_value::<SubmittedContact>(v).is_ok()
        }),
        (
            json!({ "object_key": "k", "content_kind": "pdf", "size_bytes": 1, "sha256": "s" }),
            |v| serde_json::from_value::<SubmissionUpload>(v).is_ok(),
        ),
        (
            json!({ "question_id": Uuid::nil(), "question": "Q", "answer": "yes", "disqualifying": false }),
            |v| serde_json::from_value::<KnockoutAnswer>(v).is_ok(),
        ),
        (
            json!({ "pack": "generic", "version": 1, "locale": "pt-BR", "sha256": "s" }),
            |v| serde_json::from_value::<ShownPrivacyNotice>(v).is_ok(),
        ),
        (
            json!({ "purpose": "talent_pool", "notice_pack_id": "br", "notice_version": 1,
                    "notice_sha256": "s", "locale": "en-US" }),
            |v| serde_json::from_value::<PendingConsent>(v).is_ok(),
        ),
    ];
    for (mut value, parses) in shapes {
        assert!(parses(value.clone()), "{value}");
        value["surprise"] = json!(true);
        assert!(!parses(value.clone()), "{value}");
    }
}

#[tokio::test]
async fn a_code_challenge_names_a_submission_of_its_own_organization() {
    let (_database, pool) = database().await;
    let first = tenant(&pool, "first").await;
    let second = tenant(&pool, "second").await;
    let submission = Uuid::new_v4();
    let mut tx = scoped(&pool, first.org).await;
    run(&mut tx, SUBMISSION, &first, submission).await.unwrap();
    tx.commit().await.unwrap();

    let challenge = "
        INSERT INTO identity_challenges (id, organization_id, purpose, submission_id, phone_digest,
            token_sha256, code_nonce, locale, created_at, expires_at)
        SELECT gen_random_uuid(), $1, 'submission_confirm', $6, sha256('key'),
            sha256(gen_random_uuid()::text::bytea),
            substring(sha256(gen_random_uuid()::text::bytea) for 16), 'en-US', now(),
            now() + interval '10 minutes'
        WHERE $2::uuid IS NOT NULL AND $3::uuid IS NOT NULL AND $4::uuid IS NOT NULL
            AND $5::uuid IS NOT NULL";
    let mut tx = scoped(&pool, first.org).await;
    assert_eq!(
        run(&mut tx, challenge, &first, submission).await.unwrap(),
        1
    );
    for (tenant, id) in [(&first, Uuid::new_v4()), (&second, submission)] {
        let mut tx = scoped(&pool, tenant.org).await;
        assert_eq!(
            code(run(&mut tx, challenge, tenant, id).await),
            FOREIGN_KEY_VIOLATION
        );
    }
}

/// A confirmation email in the outbox: `$6` is its submission, and the link is that of `linked`.
fn outbox(linked: Uuid) -> String {
    format!(
        "INSERT INTO confirmation_email_outbox (id, organization_id, business_unit_id,
             application_submission_id, portal_link_id, recipient, locale, token_nonce, created_at)
         SELECT gen_random_uuid(), $1, $2, $6, id, 'person@example.test', 'en-US',
             substring(sha256('nonce') for 16), now()
         FROM portal_links
         WHERE application_submission_id = '{linked}' AND $3::uuid IS NOT NULL
             AND $4::uuid IS NOT NULL AND $5::uuid IS NOT NULL"
    )
}

#[tokio::test]
async fn a_queued_confirmation_email_is_bound_to_the_link_of_its_submission() {
    let (_database, pool) = database().await;
    let first = tenant(&pool, "first").await;
    let second = tenant(&pool, "second").await;
    let (submission, other) = (Uuid::new_v4(), Uuid::new_v4());
    let mut tx = scoped(&pool, first.org).await;
    for id in [submission, other] {
        run(&mut tx, SUBMISSION, &first, id).await.unwrap();
        run(&mut tx, LINK, &first, id).await.unwrap();
    }
    assert_eq!(
        run(&mut tx, &outbox(submission), &first, submission)
            .await
            .unwrap(),
        1
    );
    tx.commit().await.unwrap();

    // The link of another submission is refused.
    let mut tx = scoped(&pool, first.org).await;
    assert_eq!(
        code(run(&mut tx, &outbox(other), &first, submission).await),
        FOREIGN_KEY_VIOLATION
    );
    let mut tx = scoped(&pool, second.org).await;
    let visible: i64 = sqlx::query_scalar("SELECT count(*) FROM confirmation_email_outbox")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(visible, 0);
}

#[tokio::test]
async fn an_orphan_cleanup_time_is_after_its_creation() {
    let (_database, pool) = database().await;
    let t = tenant(&pool, "orphan").await;
    let mut tx = scoped(&pool, t.org).await;
    run(&mut tx, ORPHAN, &t, Uuid::new_v4()).await.unwrap();
    let bound = "UPDATE upload_orphans SET writes_end_by = created_at + interval '1 minute'
        WHERE organization_id = $1 AND $2::uuid IS NOT NULL AND $3::uuid IS NOT NULL
            AND $4::uuid IS NOT NULL AND $5::uuid IS NOT NULL AND $6::uuid IS NOT NULL";
    assert_eq!(run(&mut tx, bound, &t, Uuid::new_v4()).await.unwrap(), 1);
    let early = bound.replace("+ interval", "- interval");
    assert_eq!(
        code(run(&mut tx, &early, &t, Uuid::new_v4()).await),
        CHECK_VIOLATION
    );
}
