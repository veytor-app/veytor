//! Screening session storage: constraints, the deduplication key, and tenant isolation against
//! PostgreSQL (async screening spec §5.3 to §5.7).

use ats_core::auth::OrgRole;
use ats_core::db;
use ats_core::ids::{BusinessUnitId, OrganizationId};
use ats_core::testing::{self, TestDatabase};
use sqlx::PgPool;
use uuid::Uuid;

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
    let user = testing::insert_user(pool, org, "staff@example.test", OrgRole::Owner, None).await;
    let at = "2026-01-01T00:00:00Z".parse().unwrap();
    let candidate =
        testing::insert_candidate(pool, org, unit, user, "Candidate", "c@example.test", at).await;
    let application =
        testing::pipeline::insert_application(pool, org, unit, candidate, user, at).await;
    Tenant {
        org,
        unit,
        candidate: candidate.as_uuid(),
        job: application.job_id,
        application: application.application_id,
    }
}

/// Runs `sql` in a transaction of `t`'s organization, with `$1` to `$7` bound to the
/// organization, unit, job, application, candidate, `id`, and `other`.
async fn run(pool: &PgPool, t: &Tenant, sql: &str, id: Uuid, other: Uuid) -> Result<(), String> {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(t.org.as_uuid().to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    let outcome = sqlx::query(&format!(
        "WITH bound AS (SELECT $1::uuid, $2::uuid, $3::uuid, $4::uuid, $5::uuid, $6::uuid, $7::uuid) {sql}"
    ))
    .bind(t.org.as_uuid())
    .bind(t.unit.as_uuid())
    .bind(t.job)
    .bind(t.application)
    .bind(t.candidate)
    .bind(id)
    .bind(other)
    .execute(&mut *tx)
    .await;
    match outcome {
        Ok(_) => {
            tx.commit().await.unwrap();
            Ok(())
        }
        Err(error) => Err(error
            .as_database_error()
            .and_then(|e| e.code().map(|c| c.into_owned()))
            .unwrap_or_else(|| error.to_string())),
    }
}

const SESSION: &str = "INSERT INTO messaging_sessions
    (id, organization_id, business_unit_id, job_id, application_id, candidate_id, channel,
     recipient_address, address_hash, locale, status, ai_review, questions_snapshot,
     notice_snapshot, started_by, started_at)
    VALUES ($6, $1, $2, $3, $4, $5, 'email', 'c@example.test',
     decode(repeat('ab', 32), 'hex'), 'en-US', 'initiated', 'pending', '[]', '[]',
     '{\"kind\":\"user\"}', now())";

const MESSAGE: &str = "INSERT INTO messaging_messages
    (id, organization_id, business_unit_id, session_id, candidate_id, channel, direction, role,
     turn, content_kind, body, provider_message_hash, received_at, created_at, updated_at)
    VALUES ($6, $1, $2, $7, $5, 'email', 'inbound', 'answer', 1, 'text', 'hello',
     decode(repeat('cd', 32), 'hex'), now(), now(), now())";

const PROMPT: &str = "INSERT INTO messaging_messages
    (id, organization_id, business_unit_id, session_id, candidate_id, channel, direction, role,
     turn, content_kind, body, delivery_status, created_at, updated_at)
    VALUES ($6, $1, $2, $7, $5, 'email', 'outbound', 'question', 1, 'text', 'Why?', 'pending',
     now(), now())";

#[tokio::test]
async fn sessions_and_messages_keep_their_invariants_and_their_tenant() {
    let (_database, pool) = database().await;
    let t = tenant(&pool, "screening-a").await;
    let other = tenant(&pool, "screening-b").await;
    let (session, message) = (Uuid::new_v4(), Uuid::new_v4());
    let nil = Uuid::nil();
    run(&pool, &t, SESSION, session, nil).await.unwrap();
    run(&pool, &t, MESSAGE, message, session).await.unwrap();

    // One open session per application.
    assert_eq!(
        run(&pool, &t, SESSION, Uuid::new_v4(), nil).await,
        Err("23505".to_owned())
    );
    // A redelivered provider message is the same row (spec §7.6).
    assert_eq!(
        run(&pool, &t, MESSAGE, Uuid::new_v4(), session).await,
        Err("23505".to_owned())
    );
    // Another organization cannot attach a message to this session.
    assert!(
        run(&pool, &other, MESSAGE, Uuid::new_v4(), session)
            .await
            .is_err()
    );

    for (statement, code) in [
        // `end_reason` is set exactly when the session is `expired`.
        (
            "UPDATE messaging_sessions SET status = 'expired', ended_at = now() WHERE id = $6",
            "23514",
        ),
        (
            "UPDATE messaging_sessions SET end_reason = 'cancelled' WHERE id = $6",
            "23514",
        ),
        // `ended_at` is null exactly while the session is open.
        (
            "UPDATE messaging_sessions SET status = 'completed' WHERE id = $6",
            "23514",
        ),
        (
            "UPDATE messaging_sessions SET application_id = $7 WHERE id = $6",
            "23000",
        ),
    ] {
        assert_eq!(
            run(&pool, &t, statement, session, Uuid::new_v4()).await,
            Err(code.to_owned()),
            "{statement}"
        );
    }

    // The first claim of a prompt never moves (ADR 0018 A3).
    let prompt = Uuid::new_v4();
    run(&pool, &t, PROMPT, prompt, session).await.unwrap();
    let claim = "UPDATE messaging_messages SET first_claimed_at = clock_timestamp() WHERE id = $6";
    run(&pool, &t, claim, prompt, nil).await.unwrap();
    assert_eq!(
        run(&pool, &t, claim, prompt, nil).await,
        Err("23000".to_owned())
    );

    // A terminal status never changes, and the application can then be screened again.
    run(
        &pool,
        &t,
        "UPDATE messaging_sessions SET status = 'completed', ended_at = now() WHERE id = $6",
        session,
        nil,
    )
    .await
    .unwrap();
    assert_eq!(
        run(
            &pool,
            &t,
            "UPDATE messaging_sessions SET status = 'initiated', ended_at = NULL WHERE id = $6",
            session,
            nil
        )
        .await,
        Err("23000".to_owned())
    );
    run(&pool, &t, SESSION, Uuid::new_v4(), nil).await.unwrap();

    for table in [
        "messaging_sessions",
        "messaging_messages",
        "messaging_suppressions",
        "screening_answer_scores",
        "screening_audio_exports",
    ] {
        let forced: bool = sqlx::query_scalar(
            "SELECT relrowsecurity AND relforcerowsecurity FROM pg_class WHERE oid = $1::regclass",
        )
        .bind(table)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(forced, "{table}");
    }
}

const INSERT_SCORE: &str = "INSERT INTO screening_answer_scores
        (id, organization_id, business_unit_id, session_id, candidate_id, question_id,
         status, reason, score, criteria_results, vague, scored_at)
        VALUES (gen_random_uuid(), $1, $2, $6, $5, $7, 'scored', NULL, 100, '[]', true, now())";
#[test]
fn foreign_scope_combinations_cannot_read_or_change_another_tenants_score() {
    use proptest::prelude::*;
    use proptest::test_runner::{Config, TestRunner};

    let runtime = tokio::runtime::Runtime::new().unwrap();
    let (_database, pool) = runtime.block_on(database());
    let owner = runtime.block_on(tenant(&pool, "score-owner"));
    let foreign = runtime.block_on(tenant(&pool, "score-foreign"));
    let session = Uuid::new_v4();
    let question = Uuid::new_v4();
    runtime.block_on(async {
        run(&pool, &owner, SESSION, session, Uuid::nil())
            .await
            .unwrap();
        run(&pool, &owner, INSERT_SCORE, session, question)
            .await
            .unwrap();
    });
    let mut runner = TestRunner::new(Config {
        cases: 32,
        failure_persistence: None,
        ..Config::default()
    });
    runner
        .run(
            &(any::<bool>(), any::<bool>(), any::<bool>(), 0i16..100),
            |(own_unit, own_candidate, own_session, score)| {
                let unit = if own_unit { owner.unit } else { foreign.unit };
                let candidate = if own_candidate {
                    owner.candidate
                } else {
                    foreign.candidate
                };
                let target = if own_session { session } else { Uuid::new_v4() };
                runtime.block_on(async {
                    let mut tx = testing::tenant_tx(&pool, foreign.org).await;
                    let rows =
                        ats_core::repo::screening_answer_scores::for_session(&mut tx, unit, target)
                            .await
                            .unwrap();
                    prop_assert!(rows.is_empty());
                    prop_assert_eq!(
                        testing::count_rows(&mut tx, "screening_answer_scores").await,
                        0
                    );
                    let update = format!(
                        "UPDATE screening_answer_scores SET score = {score}
                WHERE business_unit_id = $1 AND candidate_id = $2 AND session_id = '{target}'"
                    );
                    prop_assert_eq!(
                        testing::try_execute(&mut tx, &update, unit.as_uuid(), candidate)
                            .await
                            .unwrap(),
                        0
                    );
                    tx.commit().await.unwrap();

                    let scope = Tenant {
                        unit,
                        candidate,
                        ..foreign
                    };
                    let insert = run(&pool, &scope, INSERT_SCORE, target, question).await;
                    prop_assert_eq!(insert, Err("23503".into()));
                    let mut tx = testing::tenant_tx(&pool, owner.org).await;
                    let rows = ats_core::repo::screening_answer_scores::for_session(
                        &mut tx, owner.unit, session,
                    )
                    .await
                    .unwrap();
                    prop_assert_eq!(rows.len(), 1);
                    prop_assert_eq!(rows[0].question_id, question);
                    prop_assert_eq!(rows[0].score, Some(100));
                    Ok(())
                })
            },
        )
        .unwrap();
}

#[tokio::test]
async fn scores_require_the_same_tenant_unit_candidate_and_session_and_one_result_per_question() {
    let (_database, pool) = database().await;
    let t = tenant(&pool, "score-a").await;
    let other = tenant(&pool, "score-b").await;
    let session = Uuid::new_v4();
    let question = Uuid::new_v4();
    run(&pool, &t, SESSION, session, Uuid::nil()).await.unwrap();
    run(&pool, &t, INSERT_SCORE, session, question)
        .await
        .unwrap();
    assert_eq!(
        run(&pool, &t, INSERT_SCORE, session, question).await,
        Err("23505".into())
    );
    assert_eq!(
        run(&pool, &other, INSERT_SCORE, session, question).await,
        Err("23503".into())
    );
    for field in ["business_unit_id", "candidate_id", "ai_audit_log_id"] {
        let sql = format!("UPDATE screening_answer_scores SET {field} = $7 WHERE session_id = $6");
        assert_eq!(
            run(&pool, &t, &sql, session, Uuid::new_v4()).await,
            Err("23503".into())
        );
    }
    for change in [
        "score = NULL",
        "score = -1",
        "score = 101",
        "reason = 'no_answer'",
        "criteria_results = '{}'",
        "status = 'not_scored', score = NULL, criteria_results = NULL",
        "status = 'not_scored', reason = 'other', score = NULL, criteria_results = NULL",
        "status = 'not_scored', reason = 'no_answer'",
    ] {
        let sql = format!("UPDATE screening_answer_scores SET {change} WHERE session_id = $6");
        assert_eq!(
            run(&pool, &t, &sql, session, question).await,
            Err("23514".into()),
            "{change}"
        );
    }
    run(&pool, &t, "UPDATE screening_answer_scores SET status = 'not_scored',
        reason = 'transcript_withdrawn', score = NULL, criteria_results = NULL WHERE session_id = $6",
        session, question).await.unwrap();
    let mut tx = testing::tenant_tx(&pool, other.org).await;
    assert!(
        ats_core::repo::screening_answer_scores::for_session(&mut tx, t.unit, session)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn the_ledger_takes_a_screening_row_only_with_our_own_message_id() {
    let (_database, pool) = database().await;
    let t = tenant(&pool, "screening-ledger").await;
    let row = |source: &str, evidence: &str| {
        format!(
            "INSERT INTO privacy_consents
                (id, organization_id, business_unit_id, candidate_id, purpose, action,
                 notice_pack_id, notice_version, notice_sha256, locale, source,
                 evidence_message_id, occurred_at)
             VALUES ($6, $1, $2, $5, 'ai_scoring', 'granted', 'generic', 1, repeat('a', 64),
                     'en-US', '{source}', {evidence}, clock_timestamp())"
        )
    };
    let id = || Uuid::new_v4();
    run(&pool, &t, &row("screening", "$7::text"), id(), id())
        .await
        .unwrap();
    for (source, evidence) in [
        ("screening", "'wamid.HBgLMTU1NTEyMzAwMDA'"),
        ("screening", "'a@example.test'"),
        ("screening", "NULL"),
        ("portal", "$7::text"),
    ] {
        assert_eq!(
            run(&pool, &t, &row(source, evidence), id(), id()).await,
            Err("23514".to_owned()),
            "{source} {evidence}"
        );
    }
    run(&pool, &t, &row("portal", "'a@example.test'"), id(), id())
        .await
        .unwrap();
}
