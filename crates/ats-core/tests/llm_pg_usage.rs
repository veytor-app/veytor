//! `PgUsageStore` on a real PostgreSQL 17 database: atomic reservations under concurrency,
//! persistence across pools, the table layout (Board decision D2), and the gateway on top.

use std::sync::Arc;
use std::time::Duration;

use ats_core::ai::clock::Clock;
use ats_core::ai::provider::ProviderKind;
use ats_core::ai::usage::{BudgetCounter, Operation, budget_window, rate_window};
use ats_core::ai::{
    AiCallContext, FakeProvider, GatewaySettings, JsonSchema, Label, LlmError, LlmGateway,
    ManualClock, PgUsageStore, ProviderConfig, StaticCredentialResolver, StructuredRequest,
    UntrustedInput, UsageOutcome, UsageRecord, UsageStore,
};
use ats_core::db;
use ats_core::secret::Secret;
use ats_core::testing::TestDatabase;
use jiff::Timestamp;
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::sync::Barrier;
use uuid::Uuid;

const MAX_OUTPUT: u32 = 100;

fn start() -> Timestamp {
    "2026-11-30T10:15:30Z".parse().unwrap()
}

async fn migrated(test_db: &TestDatabase) -> PgPool {
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    pool
}

/// A real organization: the metering tables reference `organizations` (ATS-001 §5.7).
async fn new_org(pool: &PgPool) -> Uuid {
    ats_core::testing::any_organization(pool).await.as_uuid()
}

fn gateway(
    pool: &PgPool,
    clock: Arc<ManualClock>,
    settings: GatewaySettings,
) -> (LlmGateway, Arc<FakeProvider>) {
    let fake = Arc::new(FakeProvider::new());
    let config = ProviderConfig {
        endpoint_source: ats_core::ai::EndpointSource::Operator,
        provider: ProviderKind::Fake,
        base_url: None,
        model: "fake-model".to_owned(),
        api_key: Secret::default(),
        embedding_model: Some("fake-embed".to_owned()),
        account_generation: None,
    };
    let gateway = LlmGateway::new(
        settings,
        Arc::new(StaticCredentialResolver::new(config)),
        Arc::new(PgUsageStore::new(pool.clone())),
        clock,
    )
    .with_provider(fake.clone());
    (gateway, fake)
}

fn ctx(organization_id: Uuid) -> AiCallContext {
    AiCallContext {
        organization_id,
        purpose: "test.extract",
        request_id: "req-pg".to_owned(),
    }
}

fn request() -> StructuredRequest {
    StructuredRequest {
        instructions: "Extract the skills.".to_owned(),
        untrusted: vec![UntrustedInput::new(Label::new("resume").unwrap(), "Rust")],
        schema: JsonSchema::new(json!({
            "type": "object",
            "required": ["skills"],
            "properties": {"skills": {"type": "array", "items": {"type": "string"}}}
        }))
        .unwrap(),
        max_output_tokens: MAX_OUTPUT,
    }
}

/// The reservation the gateway makes for [`request`]: its estimated input plus the output limit.
async fn reservation_for_request(pool: &PgPool) -> u64 {
    let clock = Arc::new(ManualClock::new(start()));
    let (gateway, fake) = gateway(pool, clock, GatewaySettings::default());
    gateway
        .complete::<Value>(&ctx(new_org(pool).await), request())
        .await
        .unwrap();
    let sent = &fake.requests()[0];
    let chars = sent.instructions.chars().count() + sent.content.chars().count();
    (chars as u64).div_ceil(4) + u64::from(MAX_OUTPUT)
}

async fn budget(store: &PgUsageStore, org: Uuid) -> BudgetCounter {
    store
        .budget_counter(org, budget_window(start()).0)
        .await
        .unwrap()
}

/// AC 8 at the store: many concurrent check-and-increments never overshoot the limit.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_reservations_and_rate_slots_never_exceed_the_limit() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let store = Arc::new(PgUsageStore::new(pool.clone()));
    let org = new_org(&pool).await;
    let (month, _) = budget_window(start());
    let (minute, _) = rate_window(start());
    let barrier = Arc::new(Barrier::new(20));

    let tasks: Vec<_> = (0..20)
        .map(|_| {
            let (store, barrier) = (store.clone(), barrier.clone());
            tokio::spawn(async move {
                barrier.wait().await;
                let reserved = store.reserve(org, month, 10, 75).await.unwrap().is_some();
                let slot = store.take_rate_slot(org, minute, 7).await.unwrap();
                (reserved, slot)
            })
        })
        .collect();
    let mut reserved = 0;
    let mut slots = 0;
    for task in tasks {
        let (r, s) = task.await.unwrap();
        reserved += usize::from(r);
        slots += usize::from(s);
    }
    assert_eq!(reserved, 7, "75 tokens fit seven reservations of 10");
    assert_eq!(slots, 7);
    assert_eq!(
        store.budget_counter(org, month).await.unwrap(),
        BudgetCounter {
            used: 0,
            reserved: 70
        }
    );
    pool.close().await;
}

/// AC 8 through the gateway: budget for exactly one call, and the last rate slot.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_simultaneous_calls_for_the_last_budget_or_rate_slot_get_one_success() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let reservation = reservation_for_request(&pool).await;
    let clock = Arc::new(ManualClock::new(start()));

    for case in ["budget", "rate"] {
        let settings = match case {
            "budget" => GatewaySettings {
                monthly_token_budget: reservation,
                ..GatewaySettings::default()
            },
            _ => GatewaySettings {
                rate_per_minute: 1,
                ..GatewaySettings::default()
            },
        };
        let (gateway, fake) = gateway(&pool, clock.clone(), settings);
        let org = new_org(&pool).await;
        let barrier = Arc::new(Barrier::new(2));
        let calls: Vec<_> = (0..2)
            .map(|_| {
                let (gateway, barrier) = (gateway.clone(), barrier.clone());
                tokio::spawn(async move {
                    barrier.wait().await;
                    gateway.complete::<Value>(&ctx(org), request()).await
                })
            })
            .collect();
        let mut results = Vec::new();
        for call in calls {
            results.push(call.await.unwrap());
        }
        let successes = results.iter().filter(|r| r.is_ok()).count();
        let refused = results
            .iter()
            .filter(|r| match case {
                "budget" => matches!(r, Err(LlmError::BudgetExhausted { .. })),
                _ => matches!(r, Err(LlmError::RateLimited { .. })),
            })
            .count();
        assert_eq!((successes, refused), (1, 1), "{case}: {results:?}");
        assert_eq!(fake.requests().len(), 1, "{case}");
    }
    pool.close().await;
}

/// AC 9 and AC 11: reserve and settle are single statements; the counter between them holds
/// the reservation, and after settling, the reported usage.
#[tokio::test]
async fn the_counter_holds_the_reservation_until_settlement_replaces_it_with_actual_usage() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let store = PgUsageStore::new(pool.clone());
    let org = new_org(&pool).await;
    let (month, _) = budget_window(start());

    let after_reserve = store.reserve(org, month, 120, 1_000).await.unwrap();
    assert_eq!(
        after_reserve,
        Some(BudgetCounter {
            used: 0,
            reserved: 120
        })
    );
    assert_eq!(budget(&store, org).await, after_reserve.unwrap());
    let after_settle = store.settle(org, month, 120, 37).await.unwrap();
    assert_eq!(
        after_settle,
        BudgetCounter {
            used: 37,
            reserved: 0
        }
    );
    assert_eq!(budget(&store, org).await, after_settle);

    // Exactly up to the limit, then nothing more, and a refusal changes nothing.
    assert!(
        store
            .reserve(org, month, 963, 1_000)
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(store.reserve(org, month, 1, 1_000).await.unwrap(), None);
    assert_eq!(
        budget(&store, org).await,
        BudgetCounter {
            used: 37,
            reserved: 963
        }
    );
    // A release (settling to zero) frees the tokens.
    store.settle(org, month, 963, 0).await.unwrap();
    assert!(
        store
            .reserve(org, month, 963, 1_000)
            .await
            .unwrap()
            .is_some()
    );
    // An override replaces the default limit.
    store.set_budget_override(org, Some(2_000)).await.unwrap();
    assert!(
        store
            .reserve(org, month, 1_000, 1_000)
            .await
            .unwrap()
            .is_some()
    );
    store.set_budget_override(org, None).await.unwrap();
    assert_eq!(store.reserve(org, month, 1, 1_000).await.unwrap(), None);

    // A failed gateway call releases its reservation.
    let clock = Arc::new(ManualClock::new(start()));
    let (gateway, fake) = gateway(&pool, clock, GatewaySettings::default());
    let other = new_org(&pool).await;
    fake.script(ats_core::ai::FakeStep::Fail(LlmError::ProviderRejected {
        status: 400,
    }));
    assert!(
        gateway
            .complete::<Value>(&ctx(other), request())
            .await
            .is_err()
    );
    assert_eq!(budget(&store, other).await, BudgetCounter::default());
    let answer = gateway
        .complete::<Value>(&ctx(other), request())
        .await
        .unwrap();
    assert_eq!(
        budget(&store, other).await,
        BudgetCounter {
            used: answer.usage.total(),
            reserved: 0
        }
    );
    pool.close().await;
}

/// AC 10 and AC 11: counters survive a new pool, two gateways share one budget, and
/// organizations stay independent.
#[tokio::test]
async fn counters_survive_restarts_and_are_shared_by_every_gateway() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let reservation = reservation_for_request(&pool).await;
    let (org, other) = (new_org(&pool).await, new_org(&pool).await);
    let settings = GatewaySettings {
        monthly_token_budget: reservation * 3 / 2,
        ..GatewaySettings::default()
    };
    let clock = Arc::new(ManualClock::new(start()));

    let (first, _) = gateway(&pool, clock.clone(), settings.clone());
    let answer = first.complete::<Value>(&ctx(org), request()).await.unwrap();
    pool.close().await;

    // A simulated restart: a new pool on the same database.
    let pool = db::connect(&test_db.settings()).await.unwrap();
    let store = PgUsageStore::new(pool.clone());
    assert_eq!(budget(&store, org).await.used, answer.usage.total());

    // A second gateway (its own pool) sees the budget the first one used.
    let second_pool = db::connect(&test_db.settings()).await.unwrap();
    let (second, fake) = gateway(&second_pool, clock.clone(), settings.clone());
    let err = second
        .complete::<Value>(&ctx(org), request())
        .await
        .unwrap_err();
    assert!(matches!(err, LlmError::BudgetExhausted { .. }), "{err:?}");
    assert!(fake.requests().is_empty());
    second
        .complete::<Value>(&ctx(other), request())
        .await
        .expect("another organization has its own budget");

    // One row per organization per budget window. Since ATS-001 the column references
    // `organizations` with no ON DELETE action (spec §5.7).
    let rows: i64 =
        sqlx::query_scalar("SELECT count(*) FROM llm_token_budgets WHERE organization_id = $1")
            .bind(org)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(rows, 1);
    let foreign_keys: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT conrelid::regclass::text, confrelid::regclass::text, confdeltype::text
         FROM pg_constraint WHERE contype = 'f' AND conrelid IN (
            'llm_token_budgets'::regclass, 'llm_token_budget_overrides'::regclass,
            'llm_rate_windows'::regclass, 'llm_usage_records'::regclass)
         ORDER BY 1",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    // `a` is NO ACTION: deleting an organization with metering rows fails instead of cascading.
    assert_eq!(
        foreign_keys,
        [
            "llm_rate_windows",
            "llm_token_budget_overrides",
            "llm_token_budgets",
            "llm_usage_records",
        ]
        .map(|table| (table.to_owned(), "organizations".to_owned(), "a".to_owned()))
    );
    for table in [
        "llm_token_budgets",
        "llm_token_budget_overrides",
        "llm_rate_windows",
        "llm_usage_records",
    ] {
        let column: String = sqlx::query_scalar(
            "SELECT data_type FROM information_schema.columns
             WHERE table_name = $1 AND column_name = 'organization_id'",
        )
        .bind(table)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(column, "uuid", "{table}");
    }

    // The next UTC month is a new window with a fresh budget.
    clock.set("2026-12-01T00:00:00Z".parse().unwrap());
    second
        .complete::<Value>(&ctx(org), request())
        .await
        .unwrap();
    let rows: i64 =
        sqlx::query_scalar("SELECT count(*) FROM llm_token_budgets WHERE organization_id = $1")
            .bind(org)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(rows, 2);

    second_pool.close().await;
    pool.close().await;
}

/// purpose, operation, provider, model, input and output tokens, attempts, duration, outcome,
/// request ID, and the time as epoch seconds.
type RecordRow = (
    String,
    String,
    Option<String>,
    Option<String>,
    i64,
    i64,
    i32,
    i64,
    String,
    String,
    f64,
);

/// AC 12 in PostgreSQL: the record row has the §5.6 fields and nothing else.
#[tokio::test]
async fn usage_records_are_stored_with_ids_names_and_counts_only() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let clock = Arc::new(ManualClock::new(start()));
    let (gateway, _) = gateway(&pool, clock.clone(), GatewaySettings::default());
    let org = new_org(&pool).await;
    let answer = gateway
        .complete::<Value>(&ctx(org), request())
        .await
        .unwrap();

    let row: RecordRow = sqlx::query_as(
        "SELECT purpose, operation, provider, model, input_tokens, output_tokens, attempts,
                    duration_ms, outcome, request_id, extract(epoch FROM occurred_at)::float8
             FROM llm_usage_records WHERE organization_id = $1",
    )
    .bind(org)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        row,
        (
            "test.extract".to_owned(),
            "structured".to_owned(),
            Some("fake".to_owned()),
            Some("fake-model".to_owned()),
            answer.usage.input as i64,
            answer.usage.output as i64,
            1,
            0,
            "success".to_owned(),
            "req-pg".to_owned(),
            start().as_second() as f64,
        )
    );
    let columns: Vec<String> = sqlx::query_scalar(
        "SELECT column_name::text FROM information_schema.columns
         WHERE table_name = 'llm_usage_records' ORDER BY ordinal_position",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        columns,
        [
            "id",
            "organization_id",
            "purpose",
            "operation",
            "provider",
            "model",
            "input_tokens",
            "output_tokens",
            "attempts",
            "truncated_inputs",
            "duration_ms",
            "outcome",
            "request_id",
            "occurred_at",
            "pending_job_id",
            "pending_unit_id",
            "pending_actor_kind",
            "pending_actor_id",
            "pending_until",
            "pending_prompt_version"
        ]
    );

    let failed = UsageRecord {
        id: uuid::Uuid::new_v4(),
        organization_id: org,
        purpose: "test.extract",
        operation: Operation::Embed,
        provider: None,
        model: None,
        input_tokens: 0,
        output_tokens: 0,
        attempts: 0,
        truncated_inputs: 0,
        duration: Duration::from_millis(1500),
        outcome: UsageOutcome::NotConfigured,
        request_id: "req-2".to_owned(),
        occurred_at: clock.now(),
    };
    PgUsageStore::new(pool.clone())
        .record(&failed)
        .await
        .unwrap();
    let stored: (Option<String>, i64, String) = sqlx::query_as(
        "SELECT provider, duration_ms, outcome FROM llm_usage_records WHERE request_id = 'req-2'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(stored, (None, 1500, "not_configured".to_owned()));
    pool.close().await;
}

/// Rate windows before the current minute are removed; the current one stays.
#[tokio::test]
async fn purging_removes_only_expired_rate_windows() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let store = PgUsageStore::new(pool.clone());
    let org = new_org(&pool).await;
    let now = start();
    let (current, _) = rate_window(now);
    let earlier = rate_window("2026-11-30T10:14:59Z".parse().unwrap()).0;
    assert!(store.take_rate_slot(org, earlier, 5).await.unwrap());
    assert!(store.take_rate_slot(org, current, 5).await.unwrap());

    assert_eq!(store.purge_expired_rate_windows(now).await.unwrap(), 1);
    let left: Vec<f64> =
        sqlx::query_scalar("SELECT extract(epoch FROM window_start)::float8 FROM llm_rate_windows")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(left, vec![current.as_second() as f64]);
    pool.close().await;
}

/// AC 16 and AC 17: no vector column, and no provider key stored in clear.
#[tokio::test]
async fn no_migration_adds_another_vector_column_or_stores_provider_keys() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    // The only vector columns are the tenant-owned embeddings of ADR 0012 and ADR 0016 A4.
    let vector_columns: Vec<String> = sqlx::query_scalar(
        "SELECT table_name || '.' || column_name FROM information_schema.columns
         WHERE table_schema = 'public' AND udt_name = 'vector' ORDER BY 1",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        vector_columns,
        [
            "candidate_skill_embeddings.embedding",
            "job_criterion_embeddings.embedding",
            "talent_profile_embeddings.embedding",
            "talent_query_embeddings.embedding"
        ]
    );
    let key_columns: Vec<String> = sqlx::query_scalar(
        "SELECT table_name || '.' || column_name FROM information_schema.columns
         WHERE table_schema = 'public' AND (column_name ILIKE '%key%'
            OR column_name ILIKE '%secret%' OR column_name ILIKE '%credential%'
            OR column_name ILIKE '%password%')",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    // ATS-001 stores one-way hashes of Veytor's own credentials (ADR 0003 §2-§3), never a
    // provider key: the Argon2id password hash, the SHA-256 hashes of session tokens and API key
    // secrets, and the SHA-256 keys of the login and password reset throttling counters.
    let hashes = [
        "api_keys.secret_hash",
        // Resume parsing spec §5.1a: the keyed digest of the sender of an inbound email.
        "candidate_documents.sender_key_digest",
        // Career site spec §§5.7, 5.9: the keyed digests of the email or phone a submission or a
        // confirmation session proves (ADR 0010 section 2).
        "application_confirmation_sessions.proof_key_digest",
        "application_submissions.contact_key_digest",
        // The same digest, counting one day of confirmation emails to an address (A9).
        "confirmation_email_windows.contact_key_digest",
        // Which kind of key it is, `email` or `phone`: no key material.
        "application_submissions.contact_key_kind",
        "login_throttle_windows.key_hash",
        // ATS-008 S1a: the one-way digest of a webhook secret that keeps two organizations from
        // sharing it (ADR 0018 A1). It cannot recover the secret.
        "messaging_channel_accounts.webhook_secret_digest",
        // The 32-byte digest that identifies the parse, consent grant and criteria of a re-score;
        // no key material.
        "job_rescore_recovery_attempts.evidence_key",
        // ADR 0010 section 6: the keyed digest of the email or phone a portal credential proved.
        "portal_links.proof_key_digest",
        "portal_sessions.proof_key_digest",
        // The same digest, of the session that filed a review or dispute request.
        "privacy_requests.proof_key_digest",
        "password_reset_windows.key_hash",
        "sessions.token_hash",
        // ATS-001 S11a: the domain-separated hash of an OIDC sign-in cookie, which finds a
        // single-use flow without storing the cookie.
        "sso_sign_in_flows.lookup_key",
        // Interview scheduling (ADR 0023 A2): the SHA-256 of the connect cookie, which finds a
        // single-use authorization request without storing the cookie.
        "calendar_oauth_requests.lookup_key",
        "users.password_hash",
        // Talent pool spec §6.4: the normalized skill names of a profile, not key material.
        "talent_profiles.skill_keys",
    ];
    // ATS-001 S9a stores each organization's provider key only as AES-256-GCM ciphertext, bound
    // to its organization, table, and column (ADR 0003 §6): one binary column, never text.
    // ATS-001 S11a stores an organization's OIDC client secret the same way.
    let encrypted = [
        "llm_credentials.api_key_ciphertext",
        "sso_oidc_configurations.client_secret_ciphertext",
        // The webhook signing secret, encrypted the same way, and when it last changed.
        "webhook_endpoints.secret_ciphertext",
        "webhook_endpoints.secret_rotated_at",
        // ATS-008 S1a: a messaging account's provider secrets, the same way (ADR 0018 A1).
        "messaging_channel_accounts.access_secret",
        "messaging_channel_accounts.verify_token",
        "messaging_channel_accounts.webhook_secret",
    ];
    // ATS-002 S7's erasure outbox stores object storage keys: paths of IDs (consent and privacy
    // spec §4, §5.7.1), not credentials.
    // Candidate documents and upload orphans name their objects the same way (ADR 0014 A5).
    let object_keys = [
        "candidate_documents.object_key",
        "object_deletions.object_key",
        "upload_orphans.object_key",
        // The uploaded file of an import batch.
        "import_batches.object_key",
        // The recording paths of ADR 0026 A2 contain IDs only.
        "interviews.recording_object_key",
        "interview_attempts.recording_object_key",
        "interview_pending_uploads.object_key",
        // Tenant-scoped screening audio path under the session and message IDs.
        "messaging_messages.media_object_key",
    ];
    // An integration key's public ID is separate from the secret and cannot authenticate.
    let public_key_id = "api_keys.key_id";
    // ADR 0017 B7 records only the public ID of a revoked outreach link key.
    let revoked_outreach_key_id = "outreach_link_key_revocations.key_id";
    let revocation_columns: Vec<String> = sqlx::query_scalar(
        "SELECT column_name::text FROM information_schema.columns
         WHERE table_schema = 'public' AND table_name = 'outreach_link_key_revocations'
         ORDER BY ordinal_position",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        revocation_columns,
        ["organization_id", "key_id", "revoked_at"]
    );
    // The pipeline migration restricts this localization key to the six default stages.
    let default_stage_key = "pipeline_stages.default_key";
    // The notice outbox's key kind is restricted to a contact channel.
    let notice_key_kind = "key_notice_outcomes.key_kind";
    // Names one outbound AI call of a parse, so its outcome is written once.
    let call_attempt_key = "ai_call_finalizations.call_attempt_key";
    // The normalized name and email that the candidate search matches, not key material.
    let search_key = "candidates.search_key";
    // Which API key record a gate proposal came through: its row ID, never the token.
    let proposal_key_reference = "mcp_gate_proposals.via_api_key_id";
    // How many duplicate keys an imported row added: a count, no key material.
    let added_key_count = "import_rows.keys_added";
    let allowed_notice_kinds: String = sqlx::query_scalar(
        "SELECT pg_get_constraintdef(oid) FROM pg_constraint
         WHERE conrelid = 'key_notice_outcomes'::regclass
           AND conname = 'key_notice_outcomes_key_kind_check' AND convalidated",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        allowed_notice_kinds,
        "CHECK ((key_kind = ANY (ARRAY['email'::text, 'phone'::text])))"
    );
    let key_columns: Vec<&String> = key_columns
        .iter()
        .filter(|column| {
            !hashes.contains(&column.as_str())
                && !encrypted.contains(&column.as_str())
                && !object_keys.contains(&column.as_str())
                && column.as_str() != public_key_id
                && column.as_str() != revoked_outreach_key_id
                && column.as_str() != default_stage_key
                && column.as_str() != notice_key_kind
                && column.as_str() != call_attempt_key
                && column.as_str() != search_key
                && column.as_str() != proposal_key_reference
                && column.as_str() != added_key_count
        })
        .collect();
    assert!(key_columns.is_empty(), "{key_columns:?}");
    let proposal_key_reference_type: String = sqlx::query_scalar(
        "SELECT data_type FROM information_schema.columns
         WHERE table_schema = 'public' AND table_name = 'mcp_gate_proposals'
           AND column_name = 'via_api_key_id'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(proposal_key_reference_type, "uuid");
    let ciphertext_type: String = sqlx::query_scalar(
        "SELECT data_type FROM information_schema.columns
         WHERE table_schema = 'public' AND table_name = 'llm_credentials'
           AND column_name = 'api_key_ciphertext'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(ciphertext_type, "bytea");
    let account_secret_types: Vec<(String, String)> = sqlx::query_as(
        "SELECT column_name, data_type FROM information_schema.columns
         WHERE table_schema = 'public' AND table_name = 'messaging_channel_accounts'
           AND column_name IN ('access_secret', 'webhook_secret', 'webhook_secret_digest',
                               'verify_token')
         ORDER BY column_name",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        account_secret_types,
        [
            "access_secret",
            "verify_token",
            "webhook_secret",
            "webhook_secret_digest"
        ]
        .map(|column| (column.to_owned(), "bytea".to_owned())),
    );
    let integration_key_columns: Vec<(String, String)> = sqlx::query_as(
        "SELECT column_name, data_type FROM information_schema.columns
         WHERE table_schema = 'public' AND table_name = 'api_keys'
           AND column_name IN ('key_id', 'secret_hash')
         ORDER BY column_name",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        integration_key_columns,
        [
            ("key_id".to_owned(), "text".to_owned()),
            ("secret_hash".to_owned(), "bytea".to_owned())
        ],
    );
    pool.close().await;
}

#[tokio::test]
async fn architect_reservation_is_committed_with_only_recovery_metadata() {
    use ats_core::ids::{BusinessUnitId, JobId, UserId};
    use ats_core::privacy::audit::Actor;
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let org = new_org(&pool).await;
    let ctx = AiCallContext {
        organization_id: org,
        purpose: ats_core::jobs::architect::PURPOSE,
        request_id: "request-1".into(),
    };
    let (unit, job, user) = (BusinessUnitId::new(), JobId::new(), UserId::new());
    let store = PgUsageStore::new(pool.clone());
    let id = store
        .reserve_architect(&ctx, unit, job, Actor::User(user), &Default::default())
        .await
        .unwrap();
    let reader = db::connect(&test_db.settings()).await.unwrap();
    let row: (Uuid, Uuid, Uuid, String) = sqlx::query_as(
        "SELECT pending_unit_id, pending_job_id, pending_actor_id, pending_actor_kind
         FROM llm_usage_records WHERE organization_id = $1 AND id = $2
         AND outcome = 'pending' AND request_id = 'request-1' AND attempts = 0",
    )
    .bind(org)
    .bind(id)
    .fetch_one(&reader)
    .await
    .unwrap();
    assert_eq!(
        row,
        (unit.as_uuid(), job.as_uuid(), user.as_uuid(), "user".into())
    );
    assert!(
        store
            .reserve_architect(&ctx, unit, job, Actor::System, &Default::default())
            .await
            .is_err()
    );
    reader.close().await;
    pool.close().await;
}

#[tokio::test]
async fn competing_recovery_transactions_interrupt_only_stale_tenant_attempts_once() {
    use ats_core::{
        ids::{JobId, UserId},
        privacy::audit::Actor,
        testing,
    };
    let db = TestDatabase::create().await;
    let pool = migrated(&db).await;
    let org = testing::any_organization(&pool).await;
    let unit = testing::create_business_unit(&pool, org, "Architect").await;
    let job = JobId::new();
    let user = UserId::new();
    let ctx = AiCallContext {
        organization_id: org.as_uuid(),
        purpose: ats_core::jobs::architect::PURPOSE,
        request_id: "recovery".into(),
    };
    let store = PgUsageStore::new(pool.clone());
    let id = store
        .reserve_architect(&ctx, unit, job, Actor::User(user), &Default::default())
        .await
        .unwrap();
    let recover = || async {
        let mut tx = testing::tenant_tx(&pool, org).await;
        let count = PgUsageStore::recover_architect(&mut tx).await.unwrap();
        tx.commit().await.unwrap();
        count
    };
    assert_eq!(recover().await, 0);
    sqlx::query("UPDATE llm_usage_records SET occurred_at = now() - interval '1 day' WHERE organization_id = $1 AND id = $2")
        .bind(org.as_uuid()).bind(id).execute(&pool).await.unwrap();
    assert_eq!(
        recover().await,
        0,
        "the reservation deadline is still in the future"
    );
    sqlx::query("UPDATE llm_usage_records SET pending_until = now() - interval '1 second', pending_prompt_version = 'previous-version' WHERE organization_id = $1 AND id = $2")
        .bind(org.as_uuid()).bind(id).execute(&pool).await.unwrap();
    let other = testing::any_organization(&pool).await;
    let mut foreign = testing::tenant_tx(&pool, other).await;
    assert_eq!(
        PgUsageStore::recover_architect(&mut foreign).await.unwrap(),
        0
    );
    foreign.commit().await.unwrap();
    let (a, b) = tokio::join!(recover(), recover());
    assert_eq!(a + b, 1);
    assert_eq!(recover().await, 0);
    let mut read = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(org.to_string())
        .execute(&mut *read)
        .await
        .unwrap();
    let rows: Vec<(Value, Value, Value)> = sqlx::query_as(
        "SELECT a.actor,a.subject,a.details FROM audit_logs a JOIN llm_usage_records u
         ON a.organization_id=u.organization_id AND a.details->>'usage_record_id'=u.id::text
         WHERE u.organization_id=$1 AND u.id=$2 AND u.outcome='interrupted'
         AND u.attempts=0 AND u.provider IS NULL AND a.action='job.ai_draft_generated'",
    )
    .bind(org.as_uuid())
    .bind(id)
    .fetch_all(&mut *read)
    .await
    .unwrap();
    read.commit().await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0["id"], user.as_uuid().to_string());
    assert_eq!(rows[0].1["id"], job.as_uuid().to_string());
    assert_eq!(rows[0].2["outcome"], "interrupted");
    assert_eq!(rows[0].2["prompt_version"], "previous-version");
    pool.close().await;
}
