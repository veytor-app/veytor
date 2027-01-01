//! ATS-002 S3 and S5 on a real PostgreSQL 17 database, as a role that cannot bypass row-level
//! security. Since S5 (AC 1, AC 12) every check below also covers `ai_scoring_audit_logs`, the
//! third append-only table.
//!
//! - AC 1: `UPDATE`, `DELETE`, and `TRUNCATE` fail on every append-only table with SQLSTATE
//!   `55000`, also for the tables' owner; a schema check finds every append-only table with both
//!   triggers, enabled, and reports one whose trigger is disabled.
//! - AC 8: no append-only table has a column outside the reviewed list of spec §5.3, §5.4, and
//!   §5.5.
//! - AC 11: with a second role that gets `SELECT, INSERT, UPDATE, DELETE` on new tables through
//!   `ALTER DEFAULT PRIVILEGES` before the migrations, no grantee but the owner holds `UPDATE`,
//!   `DELETE`, or `TRUNCATE` on any of them afterwards, and the startup check finds nothing that
//!   role could change. The test role cannot create roles (CI and development give it `CREATEDB`
//!   only), so the second role is the predefined `pg_monitor`, which every PostgreSQL 17 server
//!   has.
//! - REL-01: every query of `repo::privacy_consents`, `repo::audit_logs`, and `repo::portal`
//!   filters on the organization, and on the unit and the candidate where it addresses one,
//!   proven through the repository API in a transaction where row-level security lets every row
//!   through.

use ats_core::auth::OrgRole;
use ats_core::candidates::identity::ProofKind;
use ats_core::country_packs::{NoticeLocale, Purpose};
use ats_core::db;
use ats_core::ids::UserId;
use ats_core::ids::{BusinessUnitId, CandidateId, ConsentId, OrganizationId, PortalLinkId};
use ats_core::privacy::append_only::{APPEND_ONLY_SQLSTATE, APPEND_ONLY_TABLES, changeable_tables};
use ats_core::privacy::audit::{Actor, AuditEvent, AuditFilter, NewAuditEntry, Subject};
use ats_core::privacy::consents::{ConsentAction, ConsentRecord, ConsentSource, NoticeIdentity};
use ats_core::repo;
use ats_core::repo::portal::NewLink;
use ats_core::testing::{self, TestDatabase};
use jiff::Timestamp;
use sqlx::PgPool;

fn now() -> Timestamp {
    "2026-12-01T10:00:00Z".parse().unwrap()
}

async fn migrated(test_db: &TestDatabase) -> PgPool {
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    let (superuser, bypass): (bool, bool) =
        sqlx::query_as("SELECT rolsuper, rolbypassrls FROM pg_roles WHERE rolname = current_user")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(
        !superuser && !bypass,
        "run as a role that cannot bypass RLS"
    );
    pool
}

struct World {
    a: OrganizationId,
    a1: BusinessUnitId,
    a2: BusinessUnitId,
    b: OrganizationId,
    b1: BusinessUnitId,
    in_a1: CandidateId,
    in_a2: CandidateId,
    in_b1: CandidateId,
}

async fn world(pool: &PgPool) -> World {
    let (a, a1) = testing::create_organization(pool, "acme").await;
    let a2 = testing::create_business_unit(pool, a, "Acme Two").await;
    let (b, b1) = testing::create_organization(pool, "globex").await;
    let a_user = testing::insert_user(pool, a, "owner@acme.test", OrgRole::Owner, None).await;
    let b_user = testing::insert_user(pool, b, "owner@globex.test", OrgRole::Owner, None).await;
    let candidate = |org, unit, user, email: &'static str| {
        testing::insert_candidate(pool, org, unit, user, "Ana Souza", email, now())
    };
    World {
        a,
        a1,
        a2,
        b,
        b1,
        in_a1: candidate(a, a1, a_user, "a1@example.com").await,
        in_a2: candidate(a, a2, a_user, "a2@example.com").await,
        in_b1: candidate(b, b1, b_user, "b1@example.com").await,
    }
}

fn grant(unit: BusinessUnitId, candidate: CandidateId, at: Timestamp) -> ConsentRecord {
    ConsentRecord {
        id: ConsentId::new(),
        business_unit_id: unit,
        candidate_id: candidate,
        purpose: Purpose::AiScoring,
        action: ConsentAction::Granted,
        notice: NoticeIdentity {
            pack: "br".to_owned(),
            version: 1,
            locale: NoticeLocale::PtBr,
            sha256: "a".repeat(64),
        },
        source: ConsentSource::Portal,
        evidence_message_id: Some("abc@ats.example.com".to_owned()),
        expires_at: None,
        occurred_at: at,
    }
}

fn audit_entry(unit: BusinessUnitId, candidate: CandidateId) -> NewAuditEntry {
    NewAuditEntry {
        business_unit_id: Some(unit),
        actor: Actor::Candidate(candidate),
        subject: Subject::Candidate(candidate),
        event: AuditEvent::CandidateCreated,
        trace_id: None,
        occurred_at: now(),
    }
}

/// Inserts one ledger row and one trail row of `candidate`.
async fn seed(pool: &PgPool, org: OrganizationId, unit: BusinessUnitId, candidate: CandidateId) {
    let mut tx = testing::tenant_tx(pool, org).await;
    repo::privacy_consents::append(&mut tx, &grant(unit, candidate, now()))
        .await
        .unwrap();
    repo::audit_logs::append(&mut tx, &audit_entry(unit, candidate))
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

/// One dismissed cluster of `unit` and its review row.
async fn insert_spam_review(pool: &PgPool, org: OrganizationId, unit: BusinessUnitId) {
    let mut tx = testing::tenant_tx(pool, org).await;
    for statement in [
        "INSERT INTO spam_clusters (id, organization_id, business_unit_id, status, is_open,
             reasons, revision, member_count, candidate_count, job_count, first_member_at,
             last_member_at, reviewed_by, reviewed_at, created_at, updated_at)
         SELECT gen_random_uuid(), $1, $2, 'dismissed', false, ARRAY['network_burst'], 2, 0, 0, 0,
             now(), now(), users.id, now(), now(), now()
         FROM users WHERE users.organization_id = $1 LIMIT 1",
        "INSERT INTO spam_cluster_reviews (id, cluster_id, organization_id, business_unit_id,
             decision, revision, reviewed_by, rejected_count, kept_count, bulk_move_ids,
             reviewed_at)
         SELECT gen_random_uuid(), id, $1, $2, 'dismiss', 1, reviewed_by, 0, 0, '{}', now()
         FROM spam_clusters WHERE organization_id = $1",
    ] {
        testing::try_execute(&mut tx, statement, org.as_uuid(), unit.as_uuid())
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn append_only_tables_refuse_update_delete_and_truncate_with_55000() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let w = world(&pool).await;
    seed(&pool, w.a, w.a1, w.in_a1).await;
    // One AI audit row, under the grant `seed` wrote.
    let mut tx = testing::tenant_tx(&pool, w.a).await;
    let granted = repo::privacy_consents::latest(&mut tx, w.a1, w.in_a1, Purpose::AiScoring)
        .await
        .unwrap()
        .unwrap();
    tx.commit().await.unwrap();
    testing::ai_feature::try_insert_ai_audit_row(&pool, w.a, w.a1, w.in_a1, granted.id)
        .await
        .expect("an AI audit row");

    testing::pipeline::insert_application(&pool, w.a, w.a1, w.in_a1, UserId::new(), now()).await;
    insert_spam_review(&pool, w.a, w.a1).await;

    for table in APPEND_ONLY_TABLES {
        let before = testing::snapshot(&pool, table).await;
        assert_eq!(before.len(), 1, "{table}");
        for statement in [
            format!(
                "UPDATE {table} SET id = id WHERE organization_id = $1 AND $2::uuid IS NOT NULL"
            ),
            format!("DELETE FROM {table} WHERE organization_id = $1 AND $2::uuid IS NOT NULL"),
        ] {
            let mut tx = testing::tenant_tx(&pool, w.a).await;
            let err = testing::try_execute(&mut tx, &statement, w.a.as_uuid(), w.a1.as_uuid())
                .await
                .expect_err(&statement);
            assert!(err.starts_with(APPEND_ONLY_SQLSTATE), "{statement}: {err}");
            assert!(err.contains(table), "the error names the table: {err}");
        }
        // TRUNCATE ignores row-level security; the statement trigger refuses it for the owner.
        let err = sqlx::query(&format!("TRUNCATE {table} CASCADE"))
            .execute(&pool)
            .await
            .expect_err("truncate");
        let code = err.as_database_error().and_then(|db| db.code()).unwrap();
        assert_eq!(code, APPEND_ONLY_SQLSTATE, "{table}: {err}");
        assert_eq!(testing::snapshot(&pool, table).await, before, "{table}");
    }
}

/// The append-only tables that lack an enabled row trigger for `UPDATE` and `DELETE` or an
/// enabled statement trigger for `TRUNCATE` calling `talvoro_append_only()`.
async fn tables_missing_triggers(pool: &PgPool) -> Vec<String> {
    let tables: Vec<String> = APPEND_ONLY_TABLES.iter().map(|t| (*t).to_owned()).collect();
    sqlx::query_scalar(
        "SELECT t.name FROM unnest($1::text[]) AS t(name)
         WHERE NOT EXISTS (
                 SELECT 1 FROM pg_trigger g
                 WHERE g.tgrelid = to_regclass(t.name)
                   AND g.tgfoid = 'talvoro_append_only'::regproc
                   AND g.tgenabled = 'O'
                   -- FOR EACH ROW, BEFORE, DELETE, UPDATE
                   AND g.tgtype & 1 = 1 AND g.tgtype & 2 = 2
                   AND g.tgtype & 8 = 8 AND g.tgtype & 16 = 16)
            OR NOT EXISTS (
                 SELECT 1 FROM pg_trigger g
                 WHERE g.tgrelid = to_regclass(t.name)
                   AND g.tgfoid = 'talvoro_append_only'::regproc
                   AND g.tgenabled = 'O'
                   -- FOR EACH STATEMENT, BEFORE, TRUNCATE
                   AND g.tgtype & 1 = 0 AND g.tgtype & 2 = 2 AND g.tgtype & 32 = 32)
         ORDER BY 1",
    )
    .bind(&tables)
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn every_append_only_table_has_both_triggers_enabled() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    assert_eq!(tables_missing_triggers(&pool).await, Vec::<String>::new());

    // Every table that calls the function is listed as append-only.
    let calling: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT tgrelid::regclass::text FROM pg_trigger
         WHERE tgfoid = 'talvoro_append_only'::regproc ORDER BY 1",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(calling, APPEND_ONLY_TABLES);

    // The check is not vacuous: a disabled trigger is reported.
    sqlx::query("ALTER TABLE audit_logs DISABLE TRIGGER audit_logs_no_truncate")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(tables_missing_triggers(&pool).await, ["audit_logs"]);
}

#[tokio::test]
async fn append_only_tables_have_exactly_the_reviewed_columns() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let columns = |table: &'static str| {
        let pool = pool.clone();
        async move {
            let names: Vec<String> = sqlx::query_scalar(
                "SELECT column_name::text FROM information_schema.columns
                 WHERE table_schema = 'public' AND table_name = $1 ORDER BY ordinal_position",
            )
            .bind(table)
            .fetch_all(&pool)
            .await
            .unwrap();
            names
        }
    };
    // Spec §5.3. Changing this list is a change to the spec and to ADR 0004 (decision B2).
    assert_eq!(
        columns("privacy_consents").await,
        [
            "id",
            "organization_id",
            "business_unit_id",
            "candidate_id",
            "purpose",
            "action",
            "notice_pack_id",
            "notice_version",
            "notice_sha256",
            "locale",
            "source",
            "evidence_message_id",
            "expires_at",
            "occurred_at",
        ]
    );
    // Spec §5.4 (ADR 0004 §4, §5): no column for a name, an email, or free text.
    assert_eq!(
        columns("ai_scoring_audit_logs").await,
        [
            "id",
            "organization_id",
            "business_unit_id",
            "candidate_id",
            "purpose",
            "consent_id",
            "feature",
            "llm_purpose",
            "provider",
            "model",
            "prompt_version",
            "weights",
            "input_digest",
            "payload_digest",
            "usage_record_id",
            "request_id",
            "occurred_at",
            "chain_version",
            "chain_seq",
            "prev_hash",
            "row_hash",
        ]
    );
    // Spec §5.5.
    assert_eq!(
        columns("audit_logs").await,
        [
            "id",
            "organization_id",
            "business_unit_id",
            "actor",
            "action",
            "subject",
            "details",
            "trace_id",
            "occurred_at",
        ]
    );
}

#[tokio::test]
async fn the_migration_revokes_changes_from_every_grantee_but_the_owner() {
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    // Before any migration: a second role gets write privileges on every new table.
    sqlx::query(
        "ALTER DEFAULT PRIVILEGES GRANT SELECT, INSERT, UPDATE, DELETE ON TABLES TO pg_monitor",
    )
    .execute(&pool)
    .await
    .expect("default privileges for the second role");
    db::migrate(&pool).await.expect("migrate");

    let changing: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT g.table_name::text, g.grantee::text, g.privilege_type::text
         FROM information_schema.role_table_grants g
         JOIN pg_class c ON c.oid = to_regclass(g.table_name)
         WHERE g.table_schema = 'public' AND g.table_name = ANY($1)
           AND g.privilege_type IN ('UPDATE', 'DELETE', 'TRUNCATE')
           AND g.grantee <> pg_get_userbyid(c.relowner)
         ORDER BY 1, 2, 3",
    )
    .bind(APPEND_ONLY_TABLES.map(str::to_owned).to_vec())
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(changing, Vec::new());

    // The default privileges applied: the role keeps reading and appending, and still holds
    // UPDATE on an ordinary table.
    for table in APPEND_ONLY_TABLES {
        let (select, insert): (bool, bool) = sqlx::query_as(
            "SELECT has_table_privilege('pg_monitor', $1, 'SELECT'),
                    has_table_privilege('pg_monitor', $1, 'INSERT')",
        )
        .bind(table)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(select && insert, "{table}");
    }
    let ordinary: bool =
        sqlx::query_scalar("SELECT has_table_privilege('pg_monitor', 'candidates', 'UPDATE')")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(
        ordinary,
        "ALTER DEFAULT PRIVILEGES applied to the migrations"
    );

    // The startup check: nothing for that role; both tables for the owner (single-role install).
    assert_eq!(
        changeable_tables(&pool, Some("pg_monitor")).await.unwrap(),
        Vec::<String>::new()
    );
    assert_eq!(
        changeable_tables(&pool, None).await.unwrap(),
        APPEND_ONLY_TABLES
    );
}

#[tokio::test]
async fn the_startup_check_skips_tables_that_do_not_exist_yet() {
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    assert_eq!(
        changeable_tables(&pool, None).await.unwrap(),
        Vec::<String>::new()
    );
}

/// REL-01 through the repository API, with row-level security open: only the queries' own
/// filters keep other organizations, units, and candidates out.
#[tokio::test]
async fn privacy_queries_filter_on_the_organization_the_unit_and_the_candidate() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let w = world(&pool).await;
    for (org, unit, candidate) in [
        (w.a, w.a1, w.in_a1),
        (w.a, w.a2, w.in_a2),
        (w.b, w.b1, w.in_b1),
    ] {
        seed(&pool, org, unit, candidate).await;
    }
    let open = |org| testing::tenant_tx_without_row_level_security(&pool, org);

    // The ledger: latest, get, and the unit summary see only the named candidate of the unit.
    let mut tx = open(w.a).await;
    for (unit, candidate, found) in [
        (w.a1, w.in_a1, true),
        (w.a1, w.in_a2, false),
        (w.a2, w.in_a1, false),
        (w.a1, w.in_b1, false),
        (w.b1, w.in_b1, false),
    ] {
        let latest = repo::privacy_consents::latest(&mut tx, unit, candidate, Purpose::AiScoring)
            .await
            .unwrap();
        assert_eq!(latest.is_some(), found, "latest {unit} {candidate}");
        let summary = repo::privacy_consents::latest_per_purpose(&mut tx, unit, &[candidate])
            .await
            .unwrap();
        assert_eq!(
            summary.len(),
            usize::from(found),
            "summary {unit} {candidate}"
        );
    }
    let own = repo::privacy_consents::latest(&mut tx, w.a1, w.in_a1, Purpose::AiScoring)
        .await
        .unwrap()
        .unwrap();
    assert!(
        repo::privacy_consents::get(&mut tx, w.a1, w.in_a1, own.id)
            .await
            .unwrap()
            .is_some()
    );
    for (unit, candidate) in [(w.a1, w.in_a2), (w.a2, w.in_a1), (w.b1, w.in_b1)] {
        assert!(
            repo::privacy_consents::get(&mut tx, unit, candidate, own.id)
                .await
                .unwrap()
                .is_none(),
            "get {unit} {candidate}"
        );
    }
    tx.commit().await.unwrap();

    // The multi-row append stays in the organization of the transaction. Rolled back.
    let mut tx = open(w.a).await;
    repo::audit_logs::append_all(&mut tx, &[audit_entry(w.a1, w.in_a1)])
        .await
        .unwrap();
    assert_eq!(
        repo::audit_logs::list(&mut tx, &AuditFilter::default(), None, 100)
            .await
            .unwrap()
            .len(),
        3
    );
    drop(tx);

    // The trail: the organization's rows only, also when filtered on another's subject.
    let mut tx = open(w.a).await;
    let all = repo::audit_logs::list(&mut tx, &AuditFilter::default(), None, 100)
        .await
        .unwrap();
    assert_eq!(all.len(), 2);
    let foreign = AuditFilter {
        subject_kind: Some("candidate".to_owned()),
        subject_id: Some(w.in_b1.as_uuid()),
        action: None,
    };
    assert!(
        repo::audit_logs::list(&mut tx, &foreign, None, 100)
            .await
            .unwrap()
            .is_empty()
    );
    tx.commit().await.unwrap();

    // Links are stored in the transaction's organization; a session of another unit or
    // candidate is never deleted.
    let mut tx = open(w.a).await;
    let link = NewLink {
        id: PortalLinkId::new(),
        token_sha256: [7; 32],
        message_id: "link@ats.example.com".to_owned(),
        created_at: now(),
        expires_at: now(),
    };
    let err = repo::portal::insert_link(
        &mut tx,
        w.a1,
        w.in_a1,
        &link,
        "a1@example.com",
        &testing::digest_keys().proof_key_digest(w.a, ProofKind::Email, "a1@example.com"),
    )
    .await;
    assert!(err.is_err(), "a link must expire after it is created");
    tx.commit().await.ok();
    let mut tx = open(w.a).await;
    let link = NewLink {
        expires_at: "2026-12-02T10:00:00Z".parse().unwrap(),
        ..link
    };
    repo::portal::insert_link(
        &mut tx,
        w.a1,
        w.in_a1,
        &link,
        "a1@example.com",
        &testing::digest_keys().proof_key_digest(w.a, ProofKind::Email, "a1@example.com"),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let links = testing::snapshot(&pool, "portal_links").await;
    assert_eq!(links.len(), 1);
    assert!(links[0].contains(&w.a.to_string()) && links[0].contains(&w.a1.to_string()));

    let (b_session, _) =
        testing::insert_portal_session(&pool, w.b, w.b1, w.in_b1, "x@ats.example.com", now()).await;
    let (a_session, _) =
        testing::insert_portal_session(&pool, w.a, w.a1, w.in_a1, "y@ats.example.com", now()).await;
    let mut tx = open(w.a).await;
    for (unit, candidate, session) in [
        (w.b1, w.in_b1, b_session),
        (w.a2, w.in_a1, a_session),
        (w.a1, w.in_a2, a_session),
    ] {
        assert!(
            !repo::portal::delete_session(&mut tx, unit, candidate, session)
                .await
                .unwrap(),
            "{unit} {candidate}"
        );
    }
    assert!(
        repo::portal::delete_session(&mut tx, w.a1, w.in_a1, a_session)
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
    assert_eq!(testing::snapshot(&pool, "portal_sessions").await.len(), 1);

    // Every query of the modules ran above.
    let ran = testing::recorded_queries();
    for query in repo::privacy_consents::UNIT_QUERIES
        .iter()
        .chain(repo::audit_logs::QUERIES.iter())
        .chain(repo::portal::UNIT_QUERIES.iter())
    {
        assert!(ran.contains(query), "not exercised by this test:\n{query}");
    }
}
