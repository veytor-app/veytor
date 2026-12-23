//! Criterion 16: zero cross-tenant access to the tables of Fast Apply, and to its operations.

use ats_core::fast_apply::purge;
use proptest::test_runner::{Config, TestRunner};

use super::*;

const TABLES: [&str; 8] = [
    "application_submissions",
    "candidate_documents",
    "job_intake_drops",
    "application_confirmation_sessions",
    "upload_orphans",
    "confirmation_email_outbox",
    "confirmation_email_windows",
    "confirmation_email_days",
];

/// One organization with a confirmed and a waiting submission, so every table holds a row.
async fn tenant_in_every_table(fixture: &Fixture) -> (ApplicationSubmissionId, EmailProof) {
    let confirmed = fixture.submit("New Person", 'a').await;
    let proof = fixture.session(confirmed).await;
    fixture.confirm(&proof, confirmed).await.unwrap();
    let waiting = fixture.submit("New Person", 'b').await;
    fixture
        .run(&format!(
            "INSERT INTO job_intake_drops
                 (organization_id, business_unit_id, job_id, reason, dropped_count,
                  last_dropped_at)
             VALUES ('{}', '{}', '{}', 'limit', 1, now())",
            fixture.org.as_uuid(),
            fixture.unit.as_uuid(),
            fixture.job.as_uuid()
        ))
        .await;
    fixture
        .run(&format!(
            "INSERT INTO upload_orphans
                 (id, organization_id, business_unit_id, object_key, created_at)
             VALUES ('{}', '{}', '{}', 'orgs/{}/resumes/left', now())",
            Uuid::new_v4(),
            fixture.org.as_uuid(),
            fixture.unit.as_uuid(),
            fixture.org.as_uuid()
        ))
        .await;
    (waiting, proof)
}

async fn rows(fixture: &Fixture, table: &str, org: OrganizationId) -> i64 {
    fixture
        .scalar(&format!(
            "SELECT count(*) FROM {table} WHERE organization_id = '{}'",
            org.as_uuid()
        ))
        .await
}

/// In the victim's tenant transaction: it reads only its own rows of `table`, changes no other
/// organization's, and cannot write one in another's name.
async fn isolated(fixture: &Fixture, victim: OrganizationId, other: OrganizationId, table: &str) {
    let theirs = rows(fixture, table, other).await;
    assert!(theirs > 0, "{table}: the other organization has no row");
    let row: serde_json::Value = fixture
        .scalar(&format!(
            "SELECT to_jsonb(t) FROM {table} t WHERE organization_id = '{}' LIMIT 1",
            other.as_uuid()
        ))
        .await;

    let mut tx = fixture.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(victim.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    let visible: Vec<Uuid> = sqlx::query_scalar(&format!("SELECT organization_id FROM {table}"))
        .fetch_all(&mut *tx)
        .await
        .unwrap();
    assert!(!visible.is_empty(), "{table}");
    assert!(visible.iter().all(|id| *id == victim.as_uuid()), "{table}");
    for statement in [
        format!("UPDATE {table} SET organization_id = organization_id WHERE organization_id = $1"),
        format!("DELETE FROM {table} WHERE organization_id = $1"),
    ] {
        // A table may refuse the statement altogether; it must never reach a row.
        sqlx::query("SAVEPOINT probe")
            .execute(&mut *tx)
            .await
            .unwrap();
        if let Ok(done) = sqlx::query(&statement)
            .bind(other.as_uuid())
            .execute(&mut *tx)
            .await
        {
            assert_eq!(done.rows_affected(), 0, "{table}");
        }
        sqlx::query("ROLLBACK TO SAVEPOINT probe")
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    // PostgreSQL rejects a value for a generated column before row-level security runs.
    let columns: String = fixture
        .scalar(&format!(
            "SELECT string_agg(quote_ident(column_name), ', ' ORDER BY ordinal_position)
             FROM information_schema.columns
             WHERE table_schema = 'public' AND table_name = '{table}'
               AND is_generated = 'NEVER'"
        ))
        .await;
    let written = sqlx::query(&format!(
        "INSERT INTO {table} ({columns})
         SELECT {columns} FROM jsonb_populate_record(NULL::{table}, $1)"
    ))
    .bind(row)
    .execute(&mut *tx)
    .await;
    let code = match &written {
        Err(sqlx::Error::Database(error)) => error.code(),
        _ => None,
    };
    assert_eq!(code.as_deref(), Some("42501"), "{table}: {written:?}");
    drop(tx);
    assert_eq!(rows(fixture, table, other).await, theirs, "{table}");
}

#[test]
fn no_organization_reaches_another_organizations_fast_apply_records() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (one, other) = runtime.block_on(async {
        let one = fixture().await;
        let other = one.neighbor().await;
        (one, other)
    });
    let seeded = runtime.block_on(async {
        [
            tenant_in_every_table(&one).await,
            tenant_in_every_table(&other).await,
        ]
    });
    let tenants = [&one, &other];
    let mut runner = TestRunner::new(Config {
        cases: 32,
        failure_persistence: None,
        ..Config::default()
    });

    runner
        .run(&(0..2usize, 0..TABLES.len()), |(victim, table)| {
            let (mine, theirs) = (tenants[victim], tenants[1 - victim]);
            let (their_waiting, _) = &seeded[1 - victim];
            let (_, my_proof) = &seeded[victim];
            runtime.block_on(async {
                isolated(mine, mine.org, theirs.org, TABLES[table]).await;
                let crossed = mine.confirm(my_proof, *their_waiting).await;
                assert!(
                    matches!(crossed, Err(ConfirmError::NotFound)),
                    "{crossed:?}"
                );
                let listed = session::list(&mine.pool, &mine.keys, my_proof, mine.clock_now())
                    .await
                    .unwrap()
                    .unwrap();
                assert!(listed.items.iter().all(|item| item.id != *their_waiting));
            });
            Ok(())
        })
        .unwrap();

    // The system purge deletes by organization: each job counts only its own.
    runtime.block_on(async {
        let later = now()
            .checked_add(jiff::SignedDuration::from_hours(49))
            .unwrap();
        assert_eq!(purge::expired(&one.pool, later).await.unwrap(), 2);
        for tenant in tenants {
            let counted: i64 = tenant
                .scalar(&format!(
                    "SELECT dropped_count FROM job_intake_drops
                     WHERE reason = 'expired' AND organization_id = '{}'",
                    tenant.org.as_uuid()
                ))
                .await;
            assert_eq!(counted, 1);
        }
    });
}
