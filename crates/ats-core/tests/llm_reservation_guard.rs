//! The budget reservation on PostgreSQL: released when a call is cancelled mid-flight, settled
//! to the usage a provider billed before it failed, and safe from absurd reported usage.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use ats_core::ai::provider::{
    LlmProvider, ProviderEmbedRequest, ProviderEmbeddings, ProviderKind, ProviderRequest,
    ProviderResponse,
};
use ats_core::ai::usage::{BudgetCounter, UsageRecord, budget_window};
use ats_core::ai::{
    AiCallContext, BoxFuture, FakeProvider, FakeStep, GatewaySettings, JsonSchema, Label, LlmError,
    LlmGateway, ManualClock, PgUsageStore, ProviderConfig, ProviderError, StaticCredentialResolver,
    StructuredRequest, TokenUsage, UntrustedInput, UsageStore,
};
use ats_core::db::{self, DbError};
use ats_core::secret::Secret;
use ats_core::testing::TestDatabase;
use jiff::Timestamp;
use serde_json::{Value, json};
use sqlx::PgPool;
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

/// The longest the test waits for the released reservation. A bound on the wait, not a delay.
const RELEASE_WAIT: Duration = Duration::from_secs(30);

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

fn config() -> ProviderConfig {
    ProviderConfig {
        endpoint_source: ats_core::ai::EndpointSource::Operator,
        provider: ProviderKind::Fake,
        base_url: None,
        model: "fake-model".to_owned(),
        api_key: Secret::default(),
        embedding_model: None,
        account_generation: None,
    }
}

fn ctx(organization_id: Uuid) -> AiCallContext {
    AiCallContext {
        organization_id,
        purpose: "test.extract",
        request_id: "req-guard".to_owned(),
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
        max_output_tokens: 100,
    }
}

/// [`PgUsageStore`] that reports each completed settlement on a channel.
struct NotifyingStore {
    inner: PgUsageStore,
    settled: mpsc::UnboundedSender<BudgetCounter>,
}

impl UsageStore for NotifyingStore {
    fn take_rate_slot(
        &self,
        organization_id: Uuid,
        window_start: Timestamp,
        limit: u32,
    ) -> BoxFuture<'_, Result<bool, DbError>> {
        self.inner
            .take_rate_slot(organization_id, window_start, limit)
    }

    fn reserve(
        &self,
        organization_id: Uuid,
        window_start: Timestamp,
        tokens: u64,
        default_limit: u64,
    ) -> BoxFuture<'_, Result<Option<BudgetCounter>, DbError>> {
        self.inner
            .reserve(organization_id, window_start, tokens, default_limit)
    }

    fn settle(
        &self,
        organization_id: Uuid,
        window_start: Timestamp,
        reserved: u64,
        actual: u64,
    ) -> BoxFuture<'_, Result<BudgetCounter, DbError>> {
        Box::pin(async move {
            let counter = self
                .inner
                .settle(organization_id, window_start, reserved, actual)
                .await?;
            let _ = self.settled.send(counter);
            Ok(counter)
        })
    }

    fn budget_counter(
        &self,
        organization_id: Uuid,
        window_start: Timestamp,
    ) -> BoxFuture<'_, Result<BudgetCounter, DbError>> {
        self.inner.budget_counter(organization_id, window_start)
    }

    fn set_budget_override(
        &self,
        organization_id: Uuid,
        monthly_tokens: Option<u64>,
    ) -> BoxFuture<'_, Result<(), DbError>> {
        self.inner
            .set_budget_override(organization_id, monthly_tokens)
    }

    fn record<'a>(&'a self, record: &'a UsageRecord) -> BoxFuture<'a, Result<(), DbError>> {
        self.inner.record(record)
    }
}

/// A provider that signals when the gateway calls it, then never answers.
struct HangingProvider {
    entered: Mutex<Option<oneshot::Sender<()>>>,
}

impl LlmProvider for HangingProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Fake
    }

    fn complete<'a>(
        &'a self,
        _config: &'a ProviderConfig,
        _request: &'a ProviderRequest,
    ) -> BoxFuture<'a, Result<ProviderResponse, ProviderError>> {
        Box::pin(async move {
            if let Some(entered) = self.entered.lock().unwrap().take() {
                let _ = entered.send(());
            }
            std::future::pending().await
        })
    }

    fn embed<'a>(
        &'a self,
        _config: &'a ProviderConfig,
        _request: &'a ProviderEmbedRequest,
    ) -> BoxFuture<'a, Result<ProviderEmbeddings, ProviderError>> {
        Box::pin(std::future::pending())
    }
}

/// S4 forward condition 1: a call dropped between `reserve` and `settle` releases its
/// reservation, so the budget is not left over-counted.
#[tokio::test]
async fn a_call_cancelled_mid_flight_releases_its_reservation() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let (settled_tx, mut settled) = mpsc::unbounded_channel();
    let store = Arc::new(NotifyingStore {
        inner: PgUsageStore::new(pool.clone()),
        settled: settled_tx,
    });
    let (entered_tx, entered) = oneshot::channel();
    let gateway = LlmGateway::new(
        GatewaySettings::default(),
        Arc::new(StaticCredentialResolver::new(config())),
        store.clone(),
        // Time stands still and no timeout fires: only the cancellation can end the call.
        Arc::new(ManualClock::new(start()).holding_every_sleep()),
    )
    .with_provider(Arc::new(HangingProvider {
        entered: Mutex::new(Some(entered_tx)),
    }));
    let org = new_org(&pool).await;
    let window = budget_window(start()).0;

    let context = ctx(org);
    let mut call = Box::pin(gateway.complete::<Value>(&context, request()));
    tokio::select! {
        biased;
        _ = &mut call => panic!("the hanging provider never answers"),
        entered = entered => entered.expect("the provider was called"),
    }
    let held = store.budget_counter(org, window).await.unwrap();
    assert!(
        held.reserved > 0,
        "the call holds its reservation: {held:?}"
    );
    assert_eq!(held.used, 0);

    drop(call);

    let released = tokio::time::timeout(RELEASE_WAIT, settled.recv())
        .await
        .expect("the reservation is released within the wait bound")
        .expect("a settlement");
    assert_eq!(
        released,
        BudgetCounter {
            used: 0,
            reserved: 0
        }
    );
    assert_eq!(
        store.budget_counter(org, window).await.unwrap(),
        BudgetCounter::default(),
        "the counters on PostgreSQL are back where they started"
    );
    pool.close().await;
}

/// A provider whose first call fails transiently after billing [`BILLED_BEFORE_FAILURE`], and
/// which signals that call. The gateway then waits out its backoff, which never ends here.
struct BilledThenFailingProvider {
    entered: Mutex<Option<oneshot::Sender<()>>>,
}

const BILLED_BEFORE_FAILURE: TokenUsage = TokenUsage {
    input: 40,
    output: 10,
};

impl LlmProvider for BilledThenFailingProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Fake
    }

    fn complete<'a>(
        &'a self,
        _config: &'a ProviderConfig,
        _request: &'a ProviderRequest,
    ) -> BoxFuture<'a, Result<ProviderResponse, ProviderError>> {
        Box::pin(async move {
            if let Some(entered) = self.entered.lock().unwrap().take() {
                let _ = entered.send(());
            }
            Err(ProviderError::billed(
                LlmError::ProviderUnavailable,
                BILLED_BEFORE_FAILURE,
            ))
        })
    }

    fn embed<'a>(
        &'a self,
        _config: &'a ProviderConfig,
        _request: &'a ProviderEmbedRequest,
    ) -> BoxFuture<'a, Result<ProviderEmbeddings, ProviderError>> {
        Box::pin(std::future::pending())
    }
}

/// A call dropped after an attempt the provider billed settles that usage, not zero.
#[tokio::test]
async fn a_call_cancelled_after_a_billed_attempt_settles_what_was_billed() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let (settled_tx, mut settled) = mpsc::unbounded_channel();
    let store = Arc::new(NotifyingStore {
        inner: PgUsageStore::new(pool.clone()),
        settled: settled_tx,
    });
    let (entered_tx, entered) = oneshot::channel();
    let gateway = LlmGateway::new(
        GatewaySettings::default(),
        Arc::new(StaticCredentialResolver::new(config())),
        store.clone(),
        // The backoff after the billed failure never ends: only the cancellation ends the call.
        Arc::new(ManualClock::new(start()).holding_every_sleep()),
    )
    .with_provider(Arc::new(BilledThenFailingProvider {
        entered: Mutex::new(Some(entered_tx)),
    }));
    let org = new_org(&pool).await;
    let window = budget_window(start()).0;

    let context = ctx(org);
    let mut call = Box::pin(gateway.complete::<Value>(&context, request()));
    tokio::select! {
        biased;
        _ = &mut call => panic!("the backoff never ends"),
        entered = entered => entered.expect("the provider was called"),
    }
    drop(call);

    let released = tokio::time::timeout(RELEASE_WAIT, settled.recv())
        .await
        .expect("the reservation is settled within the wait bound")
        .expect("a settlement");
    let billed = BudgetCounter {
        used: BILLED_BEFORE_FAILURE.total(),
        reserved: 0,
    };
    assert_eq!(released, billed);
    assert_eq!(store.budget_counter(org, window).await.unwrap(), billed);
    pool.close().await;
}

fn fake_gateway(pool: &PgPool) -> (LlmGateway, Arc<FakeProvider>, Arc<PgUsageStore>) {
    let fake = Arc::new(FakeProvider::new());
    let store = Arc::new(PgUsageStore::new(pool.clone()));
    let gateway = LlmGateway::new(
        GatewaySettings::default(),
        Arc::new(StaticCredentialResolver::new(config())),
        store.clone(),
        Arc::new(ManualClock::new(start())),
    )
    .with_provider(fake.clone());
    (gateway, fake, store)
}

async fn records(pool: &PgPool, org: Uuid) -> Vec<(String, i64, i64)> {
    sqlx::query_as(
        "SELECT outcome, input_tokens, output_tokens FROM llm_usage_records \
         WHERE organization_id = $1 ORDER BY occurred_at, id",
    )
    .bind(org)
    .fetch_all(pool)
    .await
    .unwrap()
}

/// S4 forward condition 2 (S4 AC 9, second half): usage the provider billed before it failed is
/// settled and recorded, not released as zero.
#[tokio::test]
async fn usage_billed_before_a_provider_failure_is_settled() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let (gateway, fake, store) = fake_gateway(&pool);
    let window = budget_window(start()).0;

    let org = new_org(&pool).await;
    fake.script(FakeStep::FailBilled(
        LlmError::ProviderRejected { status: 400 },
        TokenUsage {
            input: 30,
            output: 12,
        },
    ));
    let err = gateway
        .complete::<Value>(&ctx(org), request())
        .await
        .unwrap_err();
    assert!(matches!(err, LlmError::ProviderRejected { status: 400 }));
    assert_eq!(
        store.budget_counter(org, window).await.unwrap(),
        BudgetCounter {
            used: 42,
            reserved: 0
        }
    );
    assert_eq!(
        records(&pool, org).await,
        vec![("provider_rejected".to_owned(), 30, 12)]
    );

    // A transient failure that billed, then a retry that answers: both count.
    let org = new_org(&pool).await;
    fake.script(FakeStep::FailBilled(
        LlmError::ProviderUnavailable,
        TokenUsage {
            input: 5,
            output: 1,
        },
    ));
    fake.script(FakeStep::RespondBilled(
        r#"{"skills": []}"#.to_owned(),
        TokenUsage {
            input: 7,
            output: 3,
        },
    ));
    let answer = gateway
        .complete::<Value>(&ctx(org), request())
        .await
        .unwrap();
    assert_eq!(
        answer.usage,
        TokenUsage {
            input: 12,
            output: 4
        }
    );
    assert_eq!(store.budget_counter(org, window).await.unwrap().used, 16);
    pool.close().await;
}

/// S4 forward condition 3: absurd reported usage is capped before settlement, so it can neither
/// overflow nor wrap the counters.
#[tokio::test]
async fn absurd_reported_usage_is_capped_and_never_overflows() {
    let test_db = TestDatabase::create().await;
    let pool = migrated(&test_db).await;
    let (gateway, fake, store) = fake_gateway(&pool);
    let window = budget_window(start()).0;
    let cap = GatewaySettings::MAX_REPORTED_TOKENS;
    let absurd = TokenUsage {
        input: u64::MAX,
        output: u64::MAX,
    };

    let org = new_org(&pool).await;
    // Room for the capped usage, so the second call is not refused by the budget.
    store
        .set_budget_override(org, Some(i64::MAX as u64))
        .await
        .unwrap();
    fake.script(FakeStep::RespondBilled(
        r#"{"skills": []}"#.to_owned(),
        absurd,
    ));
    let answer = gateway
        .complete::<Value>(&ctx(org), request())
        .await
        .unwrap();
    assert_eq!(
        answer.usage,
        TokenUsage {
            input: cap,
            output: cap
        }
    );
    for _ in 0..=GatewaySettings::MAX_TRANSIENT_RETRIES {
        fake.script(FakeStep::FailBilled(LlmError::ProviderUnavailable, absurd));
    }
    let err = gateway
        .complete::<Value>(&ctx(org), request())
        .await
        .unwrap_err();
    assert!(matches!(err, LlmError::ProviderUnavailable));
    let attempts = 1 + u64::from(GatewaySettings::MAX_TRANSIENT_RETRIES) + 1;
    assert_eq!(
        store.budget_counter(org, window).await.unwrap(),
        BudgetCounter {
            used: attempts * 2 * cap,
            reserved: 0
        }
    );
    let recorded = records(&pool, org).await;
    assert!(
        recorded
            .iter()
            .all(|(_, i, o)| *i >= 0 && *o >= 0 && *i as u64 <= 3 * cap),
        "{recorded:?}"
    );

    // The store itself saturates instead of failing, whatever it is asked to settle.
    let org = new_org(&pool).await;
    assert!(store.reserve(org, window, 1, 10).await.unwrap().is_some());
    store.settle(org, window, 1, u64::MAX).await.unwrap();
    let counter = store.settle(org, window, 0, u64::MAX).await.unwrap();
    assert_eq!(
        counter,
        BudgetCounter {
            used: i64::MAX as u64,
            reserved: 0
        }
    );
    assert_eq!(
        store.reserve(org, window, 1, u64::MAX).await.unwrap(),
        None,
        "a saturated counter refuses further reservations instead of failing"
    );
    pool.close().await;
}
