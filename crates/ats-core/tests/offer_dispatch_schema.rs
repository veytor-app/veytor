//! Offer dispatch storage guarantees under the application database role, and the erasure of
//! what it holds about a candidate (offers spec §5.3, §5.7, §7.13; ADR 0015 A7).

use ats_core::auth::OrgRole;
use ats_core::db;
use ats_core::ids::{BusinessUnitId, CandidateId, OrganizationId};
use ats_core::offers::dispatch::{CodeRequestOutcome, EmailKind, EmailStatus, SkipReason};
use ats_core::privacy::registry::{CandidateRef, PROVIDERS};
use ats_core::testing::{
    self, TestDatabase,
    pipeline::{insert_application, insert_draft_offer},
    system_execute, system_scalar, tenant_tx, try_execute,
};
use sqlx::PgPool;
use uuid::Uuid;

const AT: &str = "2026-01-01T09:00:00Z";
const CHECK_VIOLATION: &str = "23514";
const FOREIGN_KEY_VIOLATION: &str = "23503";
const RLS_VIOLATION: &str = "42501";

struct Tenant {
    org: OrganizationId,
    unit: BusinessUnitId,
    candidate: CandidateId,
    /// The seeded offer's ID, which is its application's.
    offer: Uuid,
    user: Uuid,
}

impl Tenant {
    /// Fills the placeholders of a test statement with this tenant's IDs.
    fn sql(&self, template: &str) -> String {
        template
            .replace("{org}", &format!("'{}'", self.org.as_uuid()))
            .replace("{unit}", &format!("'{}'", self.unit.as_uuid()))
            .replace("{candidate}", &format!("'{}'", self.candidate.as_uuid()))
            .replace("{offer}", &format!("'{}'", self.offer))
            .replace("{user}", &format!("'{}'", self.user))
    }

    /// Runs one statement in the tenant's scope and rolls it back.
    async fn attempt(&self, pool: &PgPool, template: &str) -> Result<u64, String> {
        let mut tx = tenant_tx(pool, self.org).await;
        // A statement text of its own: the pool caches a prepared statement by its text, and
        // the setup runs the same templates without parameters.
        let statement = format!("{} -- attempt", self.sql(template));
        try_execute(&mut tx, &statement, Uuid::nil(), Uuid::nil()).await
    }

    async fn refused(&self, pool: &PgPool, template: &str, code: &str) {
        let error = self.attempt(pool, template).await.expect_err(template);
        assert!(error.starts_with(code), "{template}: {error}");
    }
}

async fn database() -> (TestDatabase, PgPool) {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    (database, pool)
}

async fn tenant(pool: &PgPool, name: &str) -> Tenant {
    let (org, unit) = testing::create_organization(pool, name).await;
    let email = format!("{name}@example.test");
    let user = testing::insert_user(pool, org, &email, OrgRole::Owner, None).await;
    let at = AT.parse().unwrap();
    let candidate =
        testing::insert_candidate(pool, org, unit, user, "Example Candidate", &email, at).await;
    let fixture = insert_application(pool, org, unit, candidate, user, at).await;
    insert_draft_offer(pool, org, unit, &fixture).await;
    Tenant {
        org,
        unit,
        candidate,
        offer: fixture.application_id,
        user: user.as_uuid(),
    }
}

/// `columns` and `values` override the defaults of a pending `offer_sent` row.
fn email(kind: &str, recipient: &str, columns: &str, values: &str) -> String {
    format!(
        "INSERT INTO offer_emails (id, organization_id, business_unit_id, offer_id, kind,
             recipient, created_at {columns})
         VALUES (gen_random_uuid(), {{org}}, {{unit}}, {{offer}}, '{kind}', '{recipient}',
             now() {values})"
    )
}

const CANDIDATE: &str = r#"{"kind": "candidate"}"#;
const USER: &str = r#"{"kind": "user", "id": "00000000-0000-4000-8000-000000000001"}"#;

const GRANT: &str = "
INSERT INTO link_share_grants (id, organization_id, business_unit_id, candidate_id, offer_id,
    link_version, binding_sha256, shared_by, created_at)
VALUES (gen_random_uuid(), {org}, {unit}, {candidate}, {offer}, 1, 'binding-canary', {user},
    now())";

const CHALLENGE: &str = "
INSERT INTO identity_challenges (id, organization_id, purpose, business_unit_id, candidate_id,
    offer_id, link_version, phone_digest, token_sha256, code_nonce, locale, created_at,
    expires_at)
VALUES (gen_random_uuid(), {org}, 'offer_proof', {unit}, {candidate}, {offer}, 1,
    sha256('phone'), sha256(gen_random_uuid()::text::bytea), substr(sha256('nonce'), 1, 16),
    'en-US', now(), now() + interval '10 minutes')";

#[tokio::test]
async fn an_email_row_keeps_its_recipient_and_its_delivery_state_consistent() {
    let (_database, pool) = database().await;
    let t = tenant(&pool, "emails").await;

    for (kind, recipient) in [("offer_sent", CANDIDATE), ("approval_request", USER)] {
        assert_eq!(
            t.attempt(&pool, &email(kind, recipient, "", "")).await,
            Ok(1)
        );
    }
    for template in [
        // Each kind has one sort of recipient, and nothing else is stored about them.
        email("approval_request", CANDIDATE, "", ""),
        email("offer_sent", USER, "", ""),
        email("offer_answered", r#"{"kind": "user"}"#, "", ""),
        email(
            "offer_sent",
            r#"{"kind": "candidate", "address": "a@b.test"}"#,
            "",
            "",
        ),
        email(
            "offer_answered",
            USER,
            ", recipient_email_sha256",
            ", 'digest'",
        ),
        email("reminder", CANDIDATE, "", ""),
        // A claim, a completion and a skip reason belong to their status.
        email("offer_sent", CANDIDATE, ", status", ", 'sending'"),
        email(
            "offer_sent",
            CANDIDATE,
            ", claim_token",
            ", gen_random_uuid()",
        ),
        email("offer_sent", CANDIDATE, ", status", ", 'sent'"),
        email(
            "offer_sent",
            CANDIDATE,
            ", status, completed_at",
            ", 'skipped', now()",
        ),
        email("offer_sent", CANDIDATE, ", skip_reason", ", 'no_email'"),
        email("offer_sent", CANDIDATE, ", link_version", ", 0"),
        email("offer_sent", CANDIDATE, ", attempts", ", 6"),
    ] {
        t.refused(&pool, &template, CHECK_VIOLATION).await;
    }
}

#[tokio::test]
async fn every_stored_name_of_an_email_is_accepted() {
    let (_database, pool) = database().await;
    let t = tenant(&pool, "names").await;

    for kind in EmailKind::ALL {
        let recipient = if kind.is_for_candidate() {
            CANDIDATE
        } else {
            USER
        };
        let row = email(kind.as_str(), recipient, "", "");
        assert_eq!(t.attempt(&pool, &row).await, Ok(1), "{}", kind.as_str());
    }
    for status in EmailStatus::ALL {
        let (columns, values) = match status {
            EmailStatus::Pending => ("", ""),
            EmailStatus::Sending => (", claimed_until, claim_token", ", now(), gen_random_uuid()"),
            EmailStatus::Skipped => (", completed_at, skip_reason", ", now(), 'no_email'"),
            EmailStatus::Sent | EmailStatus::Failed => (", completed_at", ", now()"),
        };
        let columns = format!(", status {columns}");
        let values = format!(", '{}' {values}", status.as_str());
        let row = email("offer_sent", CANDIDATE, &columns, &values);
        assert_eq!(t.attempt(&pool, &row).await, Ok(1), "{}", status.as_str());
    }
    for reason in SkipReason::ALL {
        let values = format!(", 'skipped', now(), '{}'", reason.as_str());
        let columns = ", status, completed_at, skip_reason";
        let row = email("offer_sent", CANDIDATE, columns, &values);
        assert_eq!(t.attempt(&pool, &row).await, Ok(1), "{}", reason.as_str());
    }
}

#[tokio::test]
async fn a_share_grant_names_one_target_of_its_candidate() {
    let (_database, pool) = database().await;
    let t = tenant(&pool, "grants").await;

    assert_eq!(t.attempt(&pool, GRANT).await, Ok(1));
    for template in [
        GRANT.replace("{offer}", "NULL"),
        GRANT
            .replace("offer_id,", "offer_id, checklist_id,")
            .replace("{offer}, 1", "{offer}, gen_random_uuid(), 1"),
    ] {
        t.refused(&pool, &template, CHECK_VIOLATION).await;
    }
    let unknown = GRANT.replace("{candidate}", "gen_random_uuid()");
    t.refused(&pool, &unknown, FOREIGN_KEY_VIOLATION).await;
    // The offer's current share is one of its own grants.
    t.refused(
        &pool,
        "UPDATE job_offers SET share_grant_id = gen_random_uuid() WHERE id = {offer}",
        FOREIGN_KEY_VIOLATION,
    )
    .await;
}

#[tokio::test]
async fn only_an_offer_proof_challenge_names_an_offer() {
    let (_database, pool) = database().await;
    let t = tenant(&pool, "proofs").await;

    assert_eq!(t.attempt(&pool, CHALLENGE).await, Ok(1));
    for template in [
        CHALLENGE.replace("'offer_proof'", "'recovery'"),
        CHALLENGE.replace("'offer_proof'", "'portal_sign_in'"),
        CHALLENGE.replace("{offer}, 1", "NULL, NULL"),
        CHALLENGE.replace("{offer}, 1", "{offer}, NULL"),
        CHALLENGE
            .replace("{unit}, {candidate}", "NULL, NULL")
            .replace("{offer}, 1", "NULL, NULL"),
    ] {
        t.refused(&pool, &template, CHECK_VIOLATION).await;
    }
    let unknown = CHALLENGE.replace("{offer}", "gen_random_uuid()");
    t.refused(&pool, &unknown, FOREIGN_KEY_VIOLATION).await;
}

#[tokio::test]
async fn the_code_request_outcome_and_the_shared_record_code_are_closed() {
    let (_database, pool) = database().await;
    let t = tenant(&pool, "codes").await;

    for outcome in CodeRequestOutcome::ALL
        .iter()
        .map(|outcome| outcome.as_str())
    {
        let set = format!(
            "UPDATE job_offers SET code_request_outcome = '{outcome}', code_requested_at = now()
             WHERE id = {{offer}}"
        );
        assert_eq!(t.attempt(&pool, &set).await, Ok(1), "{outcome}");
    }
    for set in [
        "code_request_outcome = 'delivered', code_requested_at = now()",
        "code_request_outcome = 'sent'",
        "code_requested_at = now()",
    ] {
        let update = format!("UPDATE job_offers SET {set} WHERE id = {{offer}}");
        t.refused(&pool, &update, CHECK_VIOLATION).await;
    }
    let definition = system_scalar(
        &pool,
        "SELECT pg_get_constraintdef(oid) FROM pg_constraint
         WHERE conname = 'stage_automation_runs_outcome'",
    )
    .await
    .unwrap();
    assert!(definition.contains("shared_record"), "{definition}");
}

#[tokio::test]
async fn one_organization_cannot_read_or_write_the_rows_of_another() {
    let (_database, pool) = database().await;
    let first = tenant(&pool, "first").await;
    let second = tenant(&pool, "second").await;
    system_execute(&pool, &first.sql(&email("offer_sent", CANDIDATE, "", ""))).await;
    system_execute(&pool, &first.sql(GRANT)).await;

    for table in ["offer_emails", "link_share_grants"] {
        let update = format!("UPDATE {table} SET offer_id = offer_id");
        assert_eq!(first.attempt(&pool, &update).await, Ok(1), "{table}");
        assert_eq!(second.attempt(&pool, &update).await, Ok(0), "{table}");
    }
    for template in [email("offer_sent", CANDIDATE, "", ""), GRANT.to_owned()] {
        let error = second
            .attempt(&pool, &first.sql(&template))
            .await
            .expect_err(&template);
        assert!(error.starts_with(RLS_VIOLATION), "{error}");
    }
}

#[tokio::test]
async fn erasure_clears_what_dispatch_holds_about_the_candidate_and_nothing_else() {
    let (_database, pool) = database().await;
    let erased = tenant(&pool, "erased").await;
    let kept = tenant(&pool, "kept").await;
    for t in [&erased, &kept] {
        let digest = ", recipient_email_sha256";
        for template in [
            email("offer_sent", CANDIDATE, digest, ", 'email-canary'"),
            email(
                "offer_accepted_receipt",
                CANDIDATE,
                ", recipient_email_sha256, status, completed_at",
                ", 'email-canary', 'sent', now()",
            ),
            email(
                "onboarding_document_alert",
                CANDIDATE,
                digest,
                ", 'email-canary'",
            ),
            email("approval_request", USER, "", ""),
            GRANT.to_owned(),
            CHALLENGE.to_owned(),
        ] {
            system_execute(&pool, &t.sql(&template)).await;
        }
    }

    let reference = CandidateRef {
        business_unit_id: erased.unit,
        candidate_id: erased.candidate,
        at: AT.parse().unwrap(),
    };
    let mut tx = tenant_tx(&pool, erased.org).await;
    for provider in PROVIDERS.iter().filter(|provider| {
        ["offer_emails", "identity_challenges"]
            .iter()
            .any(|table| provider.tables().contains(table))
    }) {
        provider
            .erase(&mut tx, &reference, &Default::default())
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();

    let state = |t: &Tenant| {
        t.sql(
            "SELECT concat_ws(' ',
                (SELECT string_agg(concat_ws(':', kind, status, skip_reason,
                            recipient_email_sha256), ',' ORDER BY kind)
                   FROM offer_emails WHERE organization_id = {org}),
                (SELECT count(binding_sha256) || '/' || count(*)
                   FROM link_share_grants WHERE organization_id = {org}),
                (SELECT count(*) FROM identity_challenges WHERE organization_id = {org}))",
        )
    };
    assert_eq!(
        system_scalar(&pool, &state(&erased)).await.unwrap(),
        "approval_request:skipped:candidate_erased,\
         offer_accepted_receipt:sent,\
         offer_sent:skipped:candidate_erased 0/1 0"
    );
    assert_eq!(
        system_scalar(&pool, &state(&kept)).await.unwrap(),
        "approval_request:pending,\
         offer_accepted_receipt:sent:email-canary,\
         offer_sent:pending:email-canary,\
         onboarding_document_alert:pending:email-canary 1/1 1"
    );
}
