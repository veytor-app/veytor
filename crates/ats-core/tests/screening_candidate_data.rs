//! The screening candidate data provider against PostgreSQL (async screening spec §7.14, §6.2):
//! what an export lists, what a `recipient_unverified` session hides, and what erasure removes.

use ats_core::db;
use ats_core::ids::OrganizationId;
use ats_core::messaging::view;
use ats_core::privacy::ExportAudience;
use ats_core::privacy::registry::{CandidateRef, CurrentKeys, PROVIDERS};
use ats_core::testing::{self, TestDatabase, pipeline::insert_application};
use serde_json::json;
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

/// A transaction that row-level security binds to `org`.
async fn begin(pool: &PgPool, org: OrganizationId) -> Transaction<'static, Postgres> {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(org.as_uuid().to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    tx
}

#[tokio::test]
async fn export_lists_sessions_and_erasure_removes_their_content() {
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let (org, unit) = testing::create_organization(&pool, "screening-data").await;
    let user = ats_core::ids::UserId::new();
    let at = "2026-01-01T09:00:00Z".parse().unwrap();
    let candidate = testing::insert_candidate(
        &pool,
        org,
        unit,
        user,
        "Candidate",
        "screening-data@example.test",
        at,
    )
    .await;
    let application = insert_application(&pool, org, unit, candidate, user, at).await;

    // One ended session whose recipient was corrected away, and one open session.
    let (hidden, open) = (Uuid::new_v4(), Uuid::new_v4());
    for (session, status, unverified, address) in [
        (
            hidden,
            "completed",
            true,
            "hidden-address-canary@example.test",
        ),
        (
            open,
            "in_question_loop",
            false,
            "open-address-canary@example.test",
        ),
    ] {
        let mut tx = begin(&pool, org).await;
        sqlx::query(
            "INSERT INTO messaging_sessions
                (id, organization_id, business_unit_id, job_id, application_id, candidate_id,
                 channel, recipient_address, address_hash, recipient_unverified_at, locale,
                 status, ai_review, questions_snapshot, notice_snapshot, started_by, started_at,
                 ended_at)
             VALUES ($1, $2, $3, $4, $5, $6, 'email', $7, decode(repeat('ab', 32), 'hex'),
                 CASE WHEN $9 THEN now() END, 'en-US', $8, 'granted',
                 '[{\"text\":\"Why?\"}]', '[]', '{\"kind\":\"user\"}', '2026-01-02T00:00:00Z',
                 CASE WHEN $8 = 'completed' THEN now() END)",
        )
        .bind(session)
        .bind(org.as_uuid())
        .bind(unit.as_uuid())
        .bind(application.job_id)
        .bind(application.application_id)
        .bind(candidate.as_uuid())
        .bind(address)
        .bind(status)
        .bind(unverified)
        .execute(&mut *tx)
        .await
        .unwrap();
        let body = if unverified { "hidden" } else { "open" };
        sqlx::query(
            "INSERT INTO messaging_messages
                (id, organization_id, business_unit_id, session_id, candidate_id, channel,
                 direction, role, turn, content_kind, body, provider_message_hash, received_at,
                 created_at, updated_at)
             VALUES (gen_random_uuid(), $1, $2, $3, $4, 'email', 'inbound', 'answer', 1, 'text',
                 $5 || '-answer-canary', sha256(convert_to($5, 'UTF8')), now(),
                 '2026-01-02T00:02:00Z', now())",
        )
        .bind(org.as_uuid())
        .bind(unit.as_uuid())
        .bind(session)
        .bind(candidate.as_uuid())
        .bind(body)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO messaging_messages
                (id, organization_id, business_unit_id, session_id, candidate_id, channel,
                 direction, role, turn, content_kind, body, template, delivery_status,
                 created_at, updated_at)
             VALUES (gen_random_uuid(), $1, $2, $3, $4, 'email', 'outbound', 'question', 1,
                 'template', $5 || '-greeting-canary',
                 jsonb_build_object('name', $5 || '-template-canary'), 'pending',
                 '2026-01-02T00:01:00Z', now())",
        )
        .bind(org.as_uuid())
        .bind(unit.as_uuid())
        .bind(session)
        .bind(candidate.as_uuid())
        .bind(body)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }

    // A stop and its confirmation share their turn and time, and their IDs are random.
    let mut tx = begin(&pool, org).await;
    sqlx::query(
        "INSERT INTO messaging_messages
            (id, organization_id, business_unit_id, session_id, candidate_id, channel,
             direction, role, turn, content_kind, body, delivery_status, received_at,
             created_at, updated_at)
         SELECT gen_random_uuid(), $1, $2, $3, $4, 'email', direction, role, turn, 'text',
             'open-stop-canary', status, CASE WHEN direction = 'inbound' THEN at END, at, at
         FROM generate_series(2, 41) AS turn,
             (VALUES ('outbound', 'opt_out_ack', 'sent'), ('inbound', 'opt_out', NULL))
                 AS pair (direction, role, status),
             (VALUES ('2026-01-02T00:03:00Z'::timestamptz)) AS clock (at)",
    )
    .bind(org.as_uuid())
    .bind(unit.as_uuid())
    .bind(open)
    .bind(candidate.as_uuid())
    .execute(&mut *tx)
    .await
    .unwrap();
    // So do an acknowledgement and the first question, both outbound.
    sqlx::query(
        "INSERT INTO messaging_messages
            (id, organization_id, business_unit_id, session_id, candidate_id, channel,
             direction, role, turn, content_kind, body, delivery_status, created_at, updated_at)
         SELECT gen_random_uuid(), $1, $2, $3, $4, 'email', 'outbound', role, turn, 'text',
             'open-stop-canary', 'sent', at, at
         FROM generate_series(42, 81) AS turn,
             (VALUES ('question'), ('consent_ack')) AS pair (role),
             (VALUES ('2026-01-02T00:03:00Z'::timestamptz)) AS clock (at)",
    )
    .bind(org.as_uuid())
    .bind(unit.as_uuid())
    .bind(open)
    .bind(candidate.as_uuid())
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let mut stops = ["opt_out", "opt_out_ack"].repeat(40);
    stops.extend(["consent_ack", "question"].repeat(40));
    let mut tx = testing::tenant_tx(&pool, org).await;
    let timeline = view::session(&mut tx, unit, open, true)
        .await
        .unwrap()
        .unwrap()
        .timeline;
    drop(tx);
    let listed: Vec<&str> = timeline
        .iter()
        .filter(|entry| entry.turn > 1)
        .map(|entry| entry.role.as_str())
        .collect();
    assert_eq!(listed, stops);

    let provider = PROVIDERS
        .iter()
        .find(|provider| provider.tables().contains(&"messaging_sessions"))
        .expect("a provider claims the screening tables");
    assert!(provider.tables().contains(&"messaging_messages"));
    let reference = CandidateRef {
        business_unit_id: unit,
        candidate_id: candidate,
        at: "2026-02-01T00:00:00Z".parse().unwrap(),
    };
    let (_, token) = testing::insert_portal_session(
        &pool,
        org,
        unit,
        candidate,
        "screening-data@example.test",
        at,
    )
    .await;
    let clock = ats_core::ai::ManualClock::new(at);
    let principal =
        ats_core::portal::sessions::authenticate(&pool, &testing::digest_keys(), &token, &clock)
            .await
            .unwrap()
            .unwrap();
    let audience = ExportAudience::Candidate(principal);

    let mut tx = testing::tenant_tx(&pool, org).await;
    let section = provider
        .export(&mut tx, &reference, &audience, &CurrentKeys::default())
        .await
        .unwrap();
    drop(tx);
    let screenings = section["screenings"].as_array().unwrap();
    assert_eq!(screenings.len(), 2);
    let exported: Vec<&str> = screenings
        .iter()
        .filter_map(|entry| entry["messages"].as_array())
        .flatten()
        .filter(|message| message["turn"].as_i64() > Some(1))
        .filter_map(|message| message["role"].as_str())
        .collect();
    assert_eq!(exported, stops);
    let text = serde_json::to_string(screenings).unwrap();
    for canary in ["open-answer", "open-greeting", "open-template"] {
        assert!(text.contains(canary), "{canary} is missing: {text}");
    }
    assert!(!text.contains("hidden-"), "{text}");
    let hidden_entry = screenings
        .iter()
        .find(|entry| entry["recipient_unverified"] == json!(true))
        .unwrap();
    assert_eq!(hidden_entry["status"], "completed");
    assert_eq!(hidden_entry["channel"], "email");
    assert_eq!(hidden_entry["job_title"], "Example job");
    assert!(hidden_entry.get("messages").is_none());
    assert!(hidden_entry.get("questions").is_none());

    let mut tx = testing::tenant_tx(&pool, org).await;
    provider
        .erase(&mut tx, &reference, &CurrentKeys::default())
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let sessions = testing::snapshot(&pool, "messaging_sessions").await;
    let messages = testing::snapshot(&pool, "messaging_messages").await;
    let stored = format!("{sessions:?}{messages:?}");
    assert!(!stored.contains("canary"), "{stored}");
    let mut tx = begin(&pool, org).await;
    let rows: Vec<(String, Option<String>, bool)> = sqlx::query_as(
        "SELECT status, end_reason, address_hash IS NULL AND ended_at IS NOT NULL
         FROM messaging_sessions ORDER BY status",
    )
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    assert_eq!(
        rows,
        [
            ("completed".to_owned(), None, true),
            (
                "expired".to_owned(),
                Some("candidate_erased".to_owned()),
                true
            ),
        ]
    );
    let ended: Vec<String> = sqlx::query_scalar(
        "SELECT details::text FROM audit_logs WHERE action = 'screening.status_changed'",
    )
    .fetch_all(&mut *tx)
    .await
    .unwrap();
    assert_eq!(ended.len(), 1, "{ended:?}");
    for part in [&open.to_string(), "in_question_loop", "candidate_erased"] {
        assert!(ended[0].contains(part), "{ended:?}");
    }
    assert!(!ended[0].contains("canary"), "{ended:?}");
    let (hashes, skipped): (i64, i64) = sqlx::query_as(
        "SELECT count(provider_message_hash),
             count(*) FILTER (WHERE delivery_status = 'skipped' AND outcome_code = 'candidate_erased')
         FROM messaging_messages",
    )
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert_eq!((hashes, skipped), (0, 2));
}
