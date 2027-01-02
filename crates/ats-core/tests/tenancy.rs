//! Row-level security foundation and the tenancy migration (ATS-001 S1 AC 1, AC 2a-2c), on a
//! real PostgreSQL 17 database, as a role that cannot bypass row-level security.

use std::borrow::Cow;
use std::sync::Arc;

use ats_core::auth::SessionSettings;
use ats_core::auth::bootstrap::{BootstrapInput, bootstrap};
use ats_core::auth::password::Argon2Passwords;
use ats_core::auth::sessions;
use ats_core::auth::sign_in::{SignInAttempt, SignInService};
use ats_core::db::{self, MIGRATOR};
use ats_core::repo;
use ats_core::secret::Secret;
use ats_core::tenancy::TenantTx;
use ats_core::testing::{self, TestDatabase};
use jiff::Timestamp;
use sqlx::migrate::Migrator;
use sqlx::postgres::PgPoolOptions;
use sqlx::{PgPool, Row};

/// Tables with an `organization_id` column that are exempt from row-level security
/// (ADR 0003 §1): only the LLM metering tables. Every other one must have it, enabled and
/// forced, with the `tenant_isolation` policy.
const EXEMPT: [&str; 4] = [
    "llm_rate_windows",
    "llm_token_budget_overrides",
    "llm_token_budgets",
    "llm_usage_records",
];

const PASSWORD: &str = "correct horse battery staple";
const LOCK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

fn now() -> Timestamp {
    "2026-11-30T10:00:00Z".parse().unwrap()
}

async fn migrated(test_db: &TestDatabase) -> PgPool {
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    assert_rls_applies(&pool).await;
    pool
}

async fn assert_rls_applies(pool: &PgPool) {
    let (superuser, bypass): (bool, bool) =
        sqlx::query_as("SELECT rolsuper, rolbypassrls FROM pg_roles WHERE rolname = current_user")
            .fetch_one(pool)
            .await
            .unwrap();
    assert!(
        !superuser && !bypass,
        "row-level security tests must run as a role without SUPERUSER and BYPASSRLS"
    );
}

/// Every `public` table that has an `organization_id` column (or is `organizations`) and lacks
/// enabled and forced row-level security with a `tenant_isolation` policy for every command,
/// except the exemptions.
async fn tables_without_isolation(pool: &PgPool) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT c.relname::text
         FROM pg_class c
         JOIN pg_namespace n ON n.oid = c.relnamespace
         WHERE n.nspname = 'public' AND c.relkind IN ('r', 'p')
           AND (c.relname = 'organizations' OR EXISTS (
               SELECT 1 FROM pg_attribute a
               WHERE a.attrelid = c.oid AND a.attname = 'organization_id' AND NOT a.attisdropped))
           AND c.relname <> ALL($1)
           AND NOT (c.relrowsecurity AND c.relforcerowsecurity AND EXISTS (
               SELECT 1 FROM pg_policy p
               WHERE p.polrelid = c.oid AND p.polname = 'tenant_isolation'
                 AND p.polcmd = '*' AND p.polpermissive
                 AND p.polqual IS NOT NULL AND p.polwithcheck IS NOT NULL))
         ORDER BY 1",
    )
    .bind(EXEMPT.as_slice())
    .fetch_all(pool)
    .await
    .expect("read the catalog")
}

/// AC 2c: the schema test. It fails for any table with `organization_id` that lacks the
/// isolation, except the listed exemptions.
#[tokio::test]
async fn every_tenant_table_has_forced_row_level_security_and_the_policy() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;

    assert_eq!(tables_without_isolation(&pool).await, Vec::<String>::new());

    // The protected tables include `organizations`, scoped by `id`.
    let protected: Vec<String> = sqlx::query_scalar(
        "SELECT c.relname::text FROM pg_class c JOIN pg_policy p ON p.polrelid = c.oid
         WHERE p.polname = 'tenant_isolation' ORDER BY 1",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        protected,
        [
            "ai_audit_chain_heads",
            "ai_audit_payloads",
            "ai_call_finalizations",
            "ai_fit_call_claims",
            "ai_scoring_audit_logs",
            "api_keys",
            "application_confirmation_sessions",
            "application_fit_evaluations",
            "application_ranking_states",
            "application_submissions",
            "applications",
            "assessment_submissions",
            "assessment_templates",
            "audit_logs",
            "business_unit_memberships",
            "business_units",
            "calendar_connections",
            "calendar_oauth_requests",
            "candidate_documents",
            "candidate_skill_embeddings",
            "candidate_sourcing_profiles",
            "candidates",
            "career_site_revisions",
            "confirmation_email_days",
            "confirmation_email_outbox",
            "confirmation_email_windows",
            "fit_explanations",
            "identity_challenges",
            "identity_deliveries",
            "identity_delivery_holders",
            "identity_evidence_links",
            "identity_number_marks",
            "identity_number_shares",
            "identity_phone_budget",
            "identity_phone_sends",
            "identity_selections",
            "identity_send_quota",
            "import_batch_candidates",
            "import_batches",
            "import_rows",
            "inbound_email_receipts",
            "intake_network_marks",
            "interview_attempts",
            "interview_pending_uploads",
            "interview_transcript_segments",
            "interview_turns",
            "interviewer_pool_members",
            "interviewer_pools",
            "interviews",
            "invitation_memberships",
            "invitations",
            "job_approvals",
            "job_criterion_embeddings",
            "job_intake_drops",
            "job_offers",
            "job_openings",
            "job_prospects",
            "job_rescore_recovery_attempts",
            "job_rescore_runs",
            "jobs",
            "key_notice_outcomes",
            "link_share_grants",
            "llm_credentials",
            "mcp_gate_proposals",
            "messaging_channel_accounts",
            "messaging_messages",
            "messaging_sessions",
            "messaging_suppressions",
            "object_deletions",
            "offer_approvals",
            "offer_emails",
            "organizations",
            "outreach_link_key_revocations",
            "outreach_sequences",
            "outreach_template_checks",
            "password_reset_tokens",
            "pipeline_events",
            "pipeline_stage_count_entries",
            "pipeline_stages",
            "portal_email_intents",
            "portal_links",
            "portal_sessions",
            "privacy_consents",
            "privacy_notices",
            "privacy_requests",
            "rediscovery_suggestions",
            "referral_links",
            "resume_fingerprints",
            "resume_parses",
            "scheduled_event_reminders",
            "scheduled_events",
            "scheduling_links",
            "scheduling_preferences",
            "scorecard_submissions",
            "scorecard_templates",
            "screening_answer_scores",
            "screening_question_sets",
            "sessions",
            "spam_cluster_members",
            "spam_cluster_reviews",
            "spam_clusters",
            "sso_oidc_configurations",
            "sso_sign_in_flows",
            "stage_automation_runs",
            "stage_transitions",
            "talent_hnsw_indexes",
            "talent_index_state",
            "talent_profile_embeddings",
            "talent_profiles",
            "talent_query_embeddings",
            "talent_rediscovery_leases",
            "talent_rediscovery_runs",
            "talent_refresh_claims",
            "upload_orphans",
            "users",
            "webhook_deliveries",
            "webhook_endpoints",
            "webhook_events",
        ]
    );
    let organizations_policy: String = sqlx::query_scalar(
        "SELECT pg_get_expr(polqual, polrelid) FROM pg_policy
         WHERE polrelid = 'organizations'::regclass AND polname = 'tenant_isolation'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(
        organizations_policy.starts_with("((id = ("),
        "{organizations_policy}"
    );

    // The exemptions are exactly the LLM metering tables, and they still exist.
    for table in EXEMPT {
        let exists: bool = sqlx::query_scalar("SELECT to_regclass($1) IS NOT NULL")
            .bind(table)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(exists, "{table}");
    }

    // A new table with `organization_id` fails the test until it is protected.
    sqlx::raw_sql("CREATE TABLE planted (id uuid PRIMARY KEY, organization_id uuid NOT NULL)")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(tables_without_isolation(&pool).await, ["planted"]);
    sqlx::raw_sql("ALTER TABLE planted ENABLE ROW LEVEL SECURITY")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        tables_without_isolation(&pool).await,
        ["planted"],
        "not forced"
    );
    sqlx::raw_sql(
        "ALTER TABLE planted FORCE ROW LEVEL SECURITY;
         CREATE POLICY other_name ON planted USING (true) WITH CHECK (true);",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(
        tables_without_isolation(&pool).await,
        ["planted"],
        "no tenant_isolation"
    );
    sqlx::raw_sql(
        "CREATE POLICY tenant_isolation ON planted
             USING (organization_id = (SELECT talvoro_current_organization()))
             WITH CHECK (organization_id = (SELECT talvoro_current_organization()));",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(tables_without_isolation(&pool).await, Vec::<String>::new());
    pool.close().await;
}

/// Creates two organizations, each with an owner and a session, through the public
/// system-scope functions.
async fn two_tenants(
    pool: &PgPool,
) -> [(
    ats_core::auth::bootstrap::Bootstrapped,
    sessions::SessionPrincipal,
); 2] {
    let passwords = Arc::new(Argon2Passwords::new());
    let mut out = Vec::new();
    for slug in ["acme", "globex"] {
        let created = bootstrap(
            pool,
            passwords.clone(),
            BootstrapInput {
                org_slug: slug.to_owned(),
                org_name: slug.to_owned(),
                country: "US".to_owned(),
                owner_email: "owner@example.com".to_owned(),
                owner_name: "Owner".to_owned(),
                password: Secret::new(PASSWORD.to_owned()),
            },
            now(),
        )
        .await
        .unwrap();
        let signed_in =
            SignInService::new(pool.clone(), passwords.clone(), SessionSettings::default())
                .sign_in(
                    SignInAttempt {
                        organization_slug: slug.to_owned(),
                        email: "owner@example.com".to_owned(),
                        password: Secret::new(PASSWORD.to_owned()),
                        client_ip: "192.0.2.1".parse().unwrap(),
                    },
                    now(),
                )
                .await
                .unwrap();
        out.push((created, signed_in.principal));
    }
    out.try_into().unwrap()
}

/// AC 2b: a query outside a `TenantTx` returns no row from a tenant table and cannot insert
/// one, although the rows exist.
#[tokio::test]
async fn outside_a_tenant_transaction_tenant_tables_are_empty_and_closed() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let [(acme, _), _] = two_tenants(&pool).await;
    assert_eq!(
        testing::snapshot(&pool, "users").await.len(),
        2,
        "the rows exist"
    );

    for table in ["organizations", "business_units", "users", "sessions"] {
        let count: i64 = sqlx::query_scalar(&format!("SELECT count(*) FROM {table}"))
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 0, "{table} is visible outside a tenant transaction");
    }
    let insert = sqlx::query(
        "INSERT INTO users (id, organization_id, email, display_name, org_role, status, created_at)
         VALUES (gen_random_uuid(), $1, 'x@example.com', 'X', 'owner', 'active', now())",
    )
    .bind(acme.organization_id.as_uuid())
    .execute(&pool)
    .await
    .expect_err("an insert outside a tenant transaction is refused");
    let code = insert
        .as_database_error()
        .and_then(|e| e.code())
        .map(Cow::into_owned);
    assert_eq!(code.as_deref(), Some("42501"), "{insert}");
    let updated = sqlx::query("UPDATE users SET display_name = 'Mallory'")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(updated.rows_affected(), 0);
    pool.close().await;
}

/// ADR 0003 §1: a `TenantTx` sees its own organization only, cannot write another's rows, and
/// its setting ends with the transaction, so a pooled connection never carries it on.
#[tokio::test]
async fn a_tenant_transaction_sees_only_its_organization_and_ends_cleanly() {
    let test_db = TestDatabase::create().await;
    let db_pool = migrated(&test_db).await;
    let [(acme, acme_session), (globex, _)] = two_tenants(&db_pool).await;
    // One connection, so the next query surely reuses the tenant transaction's connection.
    let pool = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(test_db.connect_options())
        .await
        .unwrap();

    let mut tx = TenantTx::begin(&pool, acme_session.scope()).await.unwrap();
    assert_eq!(tx.organization_id(), acme.organization_id);
    let units = repo::business_units::list(
        &mut tx,
        &ats_core::auth::permissions::BusinessUnitFilter::All,
        true,
    )
    .await
    .unwrap();
    assert_eq!(
        units.iter().map(|u| u.id).collect::<Vec<_>>(),
        [acme.business_unit_id]
    );
    assert!(
        repo::users::get(&mut tx, globex.owner_id)
            .await
            .unwrap()
            .is_none(),
        "another organization's user is not found"
    );
    assert!(
        !repo::users::record_sign_in(&mut tx, globex.owner_id, now(), Some("x"))
            .await
            .unwrap(),
        "another organization's user cannot be changed"
    );
    let organization = repo::organizations::current(&mut tx)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(organization.slug, "acme");
    tx.commit().await.unwrap();

    let leftover: Option<String> =
        sqlx::query_scalar("SELECT NULLIF(current_setting('talvoro.organization_id', true), '')")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(leftover, None, "the tenant setting is transaction-local");
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM users")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
    pool.close().await;
    db_pool.close().await;
}

/// AC 1: inserting an LLM usage record for an unknown organization fails; one for an existing
/// organization succeeds.
#[tokio::test]
async fn llm_usage_records_reference_existing_organizations() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let insert = |organization_id: uuid::Uuid| {
        sqlx::query(
            "INSERT INTO llm_usage_records (id, organization_id, purpose, operation,
                 input_tokens, output_tokens, attempts, truncated_inputs, duration_ms, outcome,
                 request_id, occurred_at)
             VALUES (gen_random_uuid(), $1, 'test', 'complete', 1, 1, 1, 0, 1, 'ok', 'r', now())",
        )
        .bind(organization_id)
        .execute(&pool)
    };

    let err = insert(uuid::Uuid::new_v4())
        .await
        .expect_err("unknown organization");
    let db_err = err.as_database_error().expect("a database error");
    assert_eq!(db_err.code().as_deref(), Some("23503"), "{err}");
    assert_eq!(
        db_err.constraint(),
        Some("llm_usage_records_organization_id_fkey")
    );

    let organization = testing::any_organization(&pool).await;
    insert(organization.as_uuid())
        .await
        .expect("an existing organization");
    pool.close().await;
}

/// §5.7: the migration fails and names the table when a metering row references an
/// organization that does not exist, and deletes nothing.
#[tokio::test]
async fn the_migration_stops_on_orphaned_metering_rows() {
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.unwrap();
    let tenancy_version = 20261201000000;
    let before = Migrator {
        migrations: Cow::Owned(
            MIGRATOR
                .iter()
                .filter(|m| m.version < tenancy_version)
                .cloned()
                .collect(),
        ),
        ..Migrator::DEFAULT
    };
    before.run(&pool).await.expect("the ATS-000 migrations");
    sqlx::query(
        "INSERT INTO llm_rate_windows (organization_id, window_start, calls)
         VALUES (gen_random_uuid(), now(), 1)",
    )
    .execute(&pool)
    .await
    .unwrap();

    let err = db::migrate(&pool).await.expect_err("orphaned rows stop it");
    let db::DbError::Migration { version, source } = &err else {
        panic!("{err:?}");
    };
    assert_eq!(*version, tenancy_version);
    let cause = source.as_ref().map(ToString::to_string).unwrap_or_default();
    assert!(
        cause.contains("llm_rate_windows has rows for an organization that does not exist"),
        "{cause}"
    );
    let kept: i64 = sqlx::query_scalar("SELECT count(*) FROM llm_rate_windows")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(kept, 1, "nothing is deleted");
    let organizations: Option<String> =
        sqlx::query_scalar("SELECT to_regclass('organizations')::text")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(organizations, None, "the failed migration rolled back");
    pool.close().await;
}

/// ADR 0003 §3: system cleanup deletes expired sessions and ended throttling windows only.
#[tokio::test]
async fn cleanup_deletes_only_what_expired() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    two_tenants(&pool).await;
    // A failed attempt leaves two throttling rows in the 10:00 window.
    let _ = SignInService::new(
        pool.clone(),
        Arc::new(Argon2Passwords::new()),
        SessionSettings::default(),
    )
    .sign_in(
        SignInAttempt {
            organization_slug: "acme".to_owned(),
            email: "owner@example.com".to_owned(),
            password: Secret::new("wrong password!".to_owned()),
            client_ip: "192.0.2.1".parse().unwrap(),
        },
        now(),
    )
    .await
    .unwrap_err();

    let report = ats_core::auth::cleanup::purge_expired(&pool, now())
        .await
        .unwrap();
    assert_eq!((report.sessions, report.throttle_windows), (0, 0));
    let later: Timestamp = "2026-11-30T22:00:00Z".parse().unwrap();
    let report = ats_core::auth::cleanup::purge_expired(&pool, later)
        .await
        .unwrap();
    assert_eq!((report.sessions, report.throttle_windows), (2, 2));
    assert!(testing::snapshot(&pool, "sessions").await.is_empty());
    let rows: Vec<i32> = sqlx::query("SELECT failures FROM login_throttle_windows")
        .fetch_all(&pool)
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();
    assert!(rows.is_empty());
    pool.close().await;
}

/// ATS-001 S6: cleanup also deletes password reset tokens that expired or were used, and reset
/// throttling windows that ended, and nothing else.
#[tokio::test]
async fn cleanup_deletes_expired_reset_tokens_and_windows() {
    use ats_core::auth::password_reset::{self, ResetThrottle};

    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let [(acme, _), (globex, _)] = two_tenants(&pool).await;
    // A reset link for each owner at 10:00; acme's is used at once.
    for slug in ["acme", "globex"] {
        let link = password_reset::prepare(&pool, slug, "owner@example.com", now(), LOCK_TIMEOUT)
            .await
            .unwrap()
            .expect("an active owner gets a link");
        if slug == "acme" {
            password_reset::confirm(
                &pool,
                Arc::new(Argon2Passwords::new()),
                &link.token,
                Secret::new("a brand new password".to_owned()),
                now(),
            )
            .await
            .unwrap();
        }
    }
    let _ = (acme, globex);
    ResetThrottle::new(pool.clone())
        .take_ip("192.0.2.1".parse().unwrap(), now())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        testing::snapshot(&pool, "password_reset_windows")
            .await
            .len(),
        3
    );

    let report = ats_core::auth::cleanup::purge_expired(&pool, now())
        .await
        .unwrap();
    assert_eq!(
        (report.reset_tokens, report.reset_windows),
        (1, 0),
        "only the used token"
    );
    assert_eq!(
        testing::snapshot(&pool, "password_reset_tokens")
            .await
            .len(),
        1
    );
    let later: Timestamp = "2026-11-30T11:00:00Z".parse().unwrap();
    let report = ats_core::auth::cleanup::purge_expired(&pool, later)
        .await
        .unwrap();
    assert_eq!((report.reset_tokens, report.reset_windows), (1, 3));
    assert!(
        testing::snapshot(&pool, "password_reset_tokens")
            .await
            .is_empty()
    );
    assert!(
        testing::snapshot(&pool, "password_reset_windows")
            .await
            .is_empty()
    );
    pool.close().await;
}

#[tokio::test]
async fn sign_in_cleanup_deletes_expired_and_used_sso_flows_but_keeps_live_flows() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let [(acme, _), (globex, _)] = two_tenants(&pool).await;
    let live = uuid::Uuid::new_v4();

    for (organization_id, expired, used) in [
        (acme.organization_id, true, false),
        (globex.organization_id, false, true),
        (acme.organization_id, false, false),
    ] {
        let id = if expired || used {
            uuid::Uuid::new_v4()
        } else {
            live
        };
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
            .bind(organization_id.to_string())
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO sso_sign_in_flows
                (id, organization_id, lookup_key, redirect, created_at, expires_at, used_at, provider_binding)
             VALUES ($1, $2, $3, '/', '2026-11-30T09:55:00Z', $4::text::timestamptz,
                     CASE WHEN $5 THEN '2026-11-30T09:56:00Z'::timestamptz END,
                     decode(repeat('00', 32), 'hex'))",
        )
        .bind(id)
        .bind(organization_id.as_uuid())
        .bind([id.as_bytes().as_slice(), id.as_bytes().as_slice()].concat())
        .bind(if expired {
            "2026-11-30T10:00:00Z"
        } else {
            "2026-11-30T10:05:00Z"
        })
        .bind(used)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }

    ats_core::auth::cleanup::purge_expired(&pool, now())
        .await
        .unwrap();
    let rows = testing::snapshot(&pool, "sso_sign_in_flows").await;
    assert_eq!(rows.len(), 1);
    let row: serde_json::Value = serde_json::from_str(&rows[0]).unwrap();
    assert_eq!(row["id"], live.to_string());
    pool.close().await;
}
