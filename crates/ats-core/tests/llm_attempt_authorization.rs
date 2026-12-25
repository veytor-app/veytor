//! Every outbound attempt of a candidate call is authorized again (ADR 0004 §2, amendment of
//! 2026-12-16), proven with a recording provider.
//!
//! - **Every attempt boundary:** the first request, a transport retry, the schema repair attempt
//!   and a retry of that repair. A control with the consent unchanged reaches the boundary and the
//!   provider records the attempt; the same run with the consent withdrawn just before it, or
//!   withdrawn and granted again, records no request from it on.
//! - Budget is reserved before every attempt, retries included, and released on a refusal.
//! - A feature check can refuse with its own reason; a lock timeout of the authorization after a
//!   send ends the call without another attempt; an expiry judged under a lock refuses.
//! - Nothing is held across the provider call: a pool of one connection serves both the
//!   authorizations and a withdrawal that commits while the request is held.
//!
//! The tests stop a call at a boundary on the usage store's `reserve`, which runs before the
//! authorization of every attempt. They never sleep.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ats_core::ai::usage::budget_window;
use ats_core::ai::{
    AiCallContext, AttemptCheck, AttemptRefusal, BoxFuture, CandidateCallError,
    CandidateCompletion, CandidateRequest, Clock, FakeProvider, FakeStep, GatewaySettings,
    InMemoryUsageStore, LlmError, LlmGateway, ManualClock, NoFurtherCheck, ProviderConfig,
    ProviderKind, RefusalReason, StaticCredentialResolver, UsageOutcome, UsageRecord, UsageStore,
};
use ats_core::auth::OrgRole;
use ats_core::country_packs::Purpose;
use ats_core::db;
use ats_core::ids::{BusinessUnitId, CandidateId, OrganizationId};
use ats_core::privacy::ai_audit::{
    self, AiAuditFilter, AppendError, NewScoreEntry, ScoreEmbeddings, Weights,
};
use ats_core::privacy::ai_inputs::{self, CandidateAiInput, SkillInput};
use ats_core::privacy::consents::ConsentAction;
use ats_core::privacy::guard::{ConsentError, ConsentProof, ConsentTicket, require_active_consent};
use ats_core::repo;
use ats_core::talent::EmbeddingConfiguration;
use ats_core::tenancy::TenantTx;
use ats_core::testing::ai_feature::{self, append_consent};
use ats_core::testing::{self, TestDatabase};
use jiff::Timestamp;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;
use tokio::sync::Notify;

/// A bound on waits for work that normally finishes in milliseconds; never a delay.
const BOUND: Duration = Duration::from_secs(60);

fn start() -> Timestamp {
    "2026-12-07T09:00:00Z".parse().unwrap()
}

/// The attempt to stop at, what the test waits on, and what it signals to go on.
type Stop = (usize, Arc<Notify>, Arc<Notify>);

/// A usage store that stops the call in `reserve`, before the attempt's authorization, on the
/// attempt a test names, and counts every reservation.
struct StoppingStore {
    inner: InMemoryUsageStore,
    reservations: AtomicUsize,
    refuse_usage_write: AtomicBool,
    refuse_settlement: AtomicBool,
    stop: Mutex<Option<Stop>>,
}

impl StoppingStore {
    fn new() -> Self {
        Self {
            inner: InMemoryUsageStore::new(),
            reservations: AtomicUsize::new(0),
            refuse_usage_write: AtomicBool::new(false),
            refuse_settlement: AtomicBool::new(false),
            stop: Mutex::new(None),
        }
    }

    /// Stops the call at its `attempt`th reservation (1-based). Returns what the test waits on
    /// when the call is stopped, and what it signals to let the call go on.
    fn stop_at(&self, attempt: usize) -> (Arc<Notify>, Arc<Notify>) {
        let (reached, proceed) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
        *self.stop.lock().unwrap() = Some((attempt, reached.clone(), proceed.clone()));
        (reached, proceed)
    }
}

impl UsageStore for StoppingStore {
    fn take_rate_slot(
        &self,
        organization_id: uuid::Uuid,
        window_start: Timestamp,
        limit: u32,
    ) -> BoxFuture<'_, Result<bool, ats_core::db::DbError>> {
        self.inner
            .take_rate_slot(organization_id, window_start, limit)
    }

    fn reserve(
        &self,
        organization_id: uuid::Uuid,
        window_start: Timestamp,
        tokens: u64,
        default_limit: u64,
    ) -> BoxFuture<'_, Result<Option<ats_core::ai::usage::BudgetCounter>, ats_core::db::DbError>>
    {
        Box::pin(async move {
            let nth = self.reservations.fetch_add(1, Ordering::SeqCst) + 1;
            let stop = self.stop.lock().unwrap().clone();
            if let Some((attempt, reached, proceed)) = stop
                && attempt == nth
            {
                reached.notify_one();
                proceed.notified().await;
            }
            self.inner
                .reserve(organization_id, window_start, tokens, default_limit)
                .await
        })
    }

    fn settle(
        &self,
        organization_id: uuid::Uuid,
        window_start: Timestamp,
        reserved: u64,
        actual: u64,
    ) -> BoxFuture<'_, Result<ats_core::ai::usage::BudgetCounter, ats_core::db::DbError>> {
        if self.refuse_settlement.load(Ordering::SeqCst) {
            return Box::pin(async {
                Err(db::DbError::Query(Box::new(std::io::Error::other(
                    "injected reservation settlement failure",
                ))))
            });
        }
        self.inner
            .settle(organization_id, window_start, reserved, actual)
    }

    fn budget_counter(
        &self,
        organization_id: uuid::Uuid,
        window_start: Timestamp,
    ) -> BoxFuture<'_, Result<ats_core::ai::usage::BudgetCounter, ats_core::db::DbError>> {
        self.inner.budget_counter(organization_id, window_start)
    }

    fn set_budget_override(
        &self,
        organization_id: uuid::Uuid,
        monthly_tokens: Option<u64>,
    ) -> BoxFuture<'_, Result<(), ats_core::db::DbError>> {
        self.inner
            .set_budget_override(organization_id, monthly_tokens)
    }

    fn record<'a>(
        &'a self,
        record: &'a UsageRecord,
    ) -> BoxFuture<'a, Result<(), ats_core::db::DbError>> {
        if self.refuse_usage_write.load(Ordering::SeqCst) {
            return Box::pin(async {
                Err(ats_core::db::DbError::Query(Box::new(
                    std::io::Error::other("injected usage write failure"),
                )))
            });
        }
        self.inner.record(record)
    }
}

/// A feature check that refuses once told to.
struct ToggleCheck {
    refuse: AtomicBool,
}

impl AttemptCheck for ToggleCheck {
    fn check<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _proof: &'a ConsentProof,
    ) -> BoxFuture<'a, Result<(), AttemptRefusal>> {
        Box::pin(async move {
            if self.refuse.load(Ordering::SeqCst) {
                Err(AttemptRefusal::Refused("calibration_changed"))
            } else {
                Ok(())
            }
        })
    }
}

struct World {
    _db: TestDatabase,
    pool: PgPool,
    org: OrganizationId,
    unit: BusinessUnitId,
    candidate: CandidateId,
    clock: Arc<ManualClock>,
    fake: Arc<FakeProvider>,
    store: Arc<StoppingStore>,
}

async fn world() -> World {
    world_with(FakeProvider::new()).await
}

async fn world_with(fake: FakeProvider) -> World {
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    let (org, unit) = testing::create_organization(&pool, "acme").await;
    let user = testing::insert_user(&pool, org, "owner@acme.test", OrgRole::Owner, None).await;
    let candidate = testing::insert_candidate(
        &pool,
        org,
        unit,
        user,
        "Ana Souza",
        "ana@acme.test",
        start(),
    )
    .await;
    // The gateway's request timeout never fires: a call held on the fake's gate stays in flight.
    let clock =
        Arc::new(ManualClock::new(start()).holding(GatewaySettings::default().request_timeout));
    let w = World {
        _db: test_db,
        pool,
        org,
        unit,
        candidate,
        clock,
        fake: Arc::new(fake),
        store: Arc::new(StoppingStore::new()),
    };
    w.consent(ConsentAction::Granted, None).await;
    w
}

impl World {
    async fn consent(&self, action: ConsentAction, expires_at: Option<Timestamp>) {
        self.consent_on(&self.pool, action, expires_at).await;
    }

    async fn consent_on(
        &self,
        pool: &PgPool,
        action: ConsentAction,
        expires_at: Option<Timestamp>,
    ) {
        // Ledger rows of one pair need distinct times.
        self.clock.advance(Duration::from_secs(1));
        append_consent(
            pool,
            self.org,
            self.unit,
            self.candidate,
            Purpose::AiScoring,
            action,
            1,
            expires_at,
            self.clock.now(),
        )
        .await;
    }

    fn gateway(&self, pool: Option<&PgPool>, lock_timeout: Duration) -> LlmGateway {
        let settings = GatewaySettings {
            rate_per_minute: u32::MAX,
            monthly_token_budget: u64::MAX / 4,
            authorization_lock_timeout: lock_timeout,
            ..GatewaySettings::default()
        };
        let config = ProviderConfig {
            endpoint_source: ats_core::ai::EndpointSource::Operator,
            provider: ProviderKind::Fake,
            base_url: None,
            model: "fake-model".to_owned(),
            api_key: Default::default(),
            embedding_model: Some("fake-embed".to_owned()),
            account_generation: None,
        };
        let gateway = LlmGateway::new(
            settings,
            Arc::new(StaticCredentialResolver::new(config)),
            self.store.clone(),
            self.clock.clone(),
        )
        .with_provider(self.fake.clone());
        match pool {
            Some(pool) => gateway.with_authorization_pool(pool.clone()),
            None => gateway,
        }
    }

    /// A ticket and the input read with it, as the first step of a feature does.
    async fn read(&self) -> (ConsentTicket, CandidateRequest) {
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        let proof = require_active_consent(
            &mut tx,
            self.unit,
            self.candidate,
            Purpose::AiScoring,
            self.clock.now(),
        )
        .await
        .expect("an active consent");
        let input = ai_inputs::profile(&mut tx, &proof).await.unwrap();
        let ticket = proof.ticket();
        tx.commit().await.unwrap();
        let request = CandidateRequest {
            instructions: "Score.".to_owned(),
            inputs: vec![input],
            image: None,
            schema: ai_feature::schema(),
            max_output_tokens: 100,
        };
        (ticket, request)
    }

    fn ctx(&self) -> AiCallContext {
        AiCallContext {
            organization_id: self.org.as_uuid(),
            purpose: ai_feature::LLM_PURPOSE,
            request_id: String::new(),
        }
    }

    /// Starts a call on its own task.
    async fn spawn_call(
        &self,
        gateway: LlmGateway,
        check: Arc<dyn AttemptCheck>,
    ) -> tokio::task::JoinHandle<Result<CandidateCompletion<Value>, CandidateCallError>> {
        let (ticket, request) = self.read().await;
        let ctx = self.ctx();
        tokio::spawn(async move {
            gateway
                .complete_for_candidate::<Value>(&ctx, &ticket, request, check.as_ref())
                .await
        })
    }

    async fn reserved_tokens(&self) -> u64 {
        let (window, _) = budget_window(self.clock.now());
        self.store
            .budget_counter(self.org.as_uuid(), window)
            .await
            .unwrap()
            .reserved
    }
}

fn valid() -> String {
    json!({ "score": 80, "citations": [] }).to_string()
}

async fn finished(
    task: tokio::task::JoinHandle<Result<CandidateCompletion<Value>, CandidateCallError>>,
) -> Result<CandidateCompletion<Value>, CandidateCallError> {
    tokio::time::timeout(BOUND, task)
        .await
        .expect("the call ended")
        .expect("the task ran")
}

/// What happens to the consent just before a boundary.
#[derive(Clone, Copy, Debug)]
enum Change {
    Nothing,
    Withdrawn,
    WithdrawnThenGranted,
}

/// The scripted provider answers of each boundary, and how many requests a call that reaches
/// its end makes.
struct Scenario {
    name: &'static str,
    script: fn() -> Vec<FakeStep>,
    /// The attempt (1-based) whose authorization the change precedes.
    boundary: usize,
}

fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            name: "the first request",
            script: || vec![FakeStep::Respond(valid())],
            boundary: 1,
        },
        Scenario {
            name: "a transport retry",
            script: || {
                vec![
                    FakeStep::Fail(LlmError::ProviderUnavailable),
                    FakeStep::Respond(valid()),
                ]
            },
            boundary: 2,
        },
        Scenario {
            name: "the schema repair attempt",
            script: || {
                vec![
                    FakeStep::Respond("not json".to_owned()),
                    FakeStep::Respond(valid()),
                ]
            },
            boundary: 2,
        },
        Scenario {
            name: "a retry of the repair attempt",
            script: || {
                vec![
                    FakeStep::Respond("not json".to_owned()),
                    FakeStep::Fail(LlmError::ProviderUnavailable),
                    FakeStep::Respond(valid()),
                ]
            },
            boundary: 3,
        },
    ]
}

#[tokio::test]
async fn every_attempt_boundary_is_authorized_again() {
    for scenario in scenarios() {
        for change in [
            Change::Nothing,
            Change::Withdrawn,
            Change::WithdrawnThenGranted,
        ] {
            let w = world().await;
            for step in (scenario.script)() {
                w.fake.script(step);
            }
            let (reached, proceed) = w.store.stop_at(scenario.boundary);
            let gateway = w.gateway(Some(&w.pool), Duration::from_secs(5));
            let task = w.spawn_call(gateway, Arc::new(NoFurtherCheck)).await;
            tokio::time::timeout(BOUND, reached.notified())
                .await
                .expect("the call reached the boundary");
            let before = w.fake.requests().len();
            assert_eq!(
                before,
                scenario.boundary - 1,
                "{}: requests sent before the boundary",
                scenario.name
            );
            match change {
                Change::Nothing => {}
                Change::Withdrawn => w.consent(ConsentAction::Withdrawn, None).await,
                Change::WithdrawnThenGranted => {
                    w.consent(ConsentAction::Withdrawn, None).await;
                    w.consent(ConsentAction::Granted, None).await;
                }
            }
            proceed.notify_one();
            let result = finished(task).await;
            let sent = w.fake.requests().len();
            match change {
                Change::Nothing => {
                    assert!(result.is_ok(), "{} control: {result:?}", scenario.name);
                    assert_eq!(sent, scenario.boundary, "{} control sends", scenario.name);
                    assert_eq!(
                        w.store.reservations.load(Ordering::SeqCst),
                        scenario.boundary,
                        "{}: one reservation before every attempt, retries included",
                        scenario.name
                    );
                }
                Change::Withdrawn | Change::WithdrawnThenGranted => {
                    let Err(CandidateCallError::AttemptRefused { reason, sent: ids }) = result
                    else {
                        panic!("{} {change:?}: {result:?}", scenario.name);
                    };
                    assert_eq!(
                        reason,
                        RefusalReason::Consent,
                        "{} {change:?}",
                        scenario.name
                    );
                    assert_eq!(
                        sent,
                        scenario.boundary - 1,
                        "{} {change:?}: nothing is sent from the boundary on",
                        scenario.name
                    );
                    assert_eq!(
                        ids.len(),
                        before,
                        "{} {change:?}: one ID per send",
                        scenario.name
                    );
                    let recorded_ids: Vec<_> = w
                        .store
                        .inner
                        .records()
                        .into_iter()
                        .filter(|record| record.attempts > 0)
                        .map(|record| {
                            assert_eq!(record.attempts, 1);
                            record.id
                        })
                        .collect();
                    assert_eq!(ids, recorded_ids, "usage IDs follow dispatch order");
                    assert_eq!(
                        w.reserved_tokens().await,
                        0,
                        "{} {change:?}: the refused attempt's reservation is released",
                        scenario.name
                    );
                }
            }
        }
    }
}

#[tokio::test]
async fn a_terminal_provider_failure_retains_the_typed_cause_and_all_committed_ids() {
    let w = world().await;
    w.fake.script(FakeStep::Fail(LlmError::ProviderUnavailable));
    w.fake
        .script(FakeStep::Fail(LlmError::ProviderRejected { status: 400 }));
    let gateway = w.gateway(Some(&w.pool), Duration::from_secs(5));
    let task = w.spawn_call(gateway, Arc::new(NoFurtherCheck)).await;

    let result = finished(task).await;
    let Err(CandidateCallError::AfterDispatch {
        cause: LlmError::ProviderRejected { status: 400 },
        sent,
    }) = result
    else {
        panic!("expected a terminal provider rejection with usage IDs: {result:?}");
    };
    assert_eq!(w.fake.requests().len(), 2);
    let ids: Vec<_> = w.store.inner.records().iter().map(|row| row.id).collect();
    assert_eq!(ids.len(), 2);
    assert_eq!(sent, ids);
    assert_eq!(w.reserved_tokens().await, 0);
}

#[tokio::test]
async fn repair_records_each_validation_outcome_and_returns_its_committed_id() {
    #[derive(serde::Deserialize)]
    struct Score {
        score: u8,
        citations: Vec<u32>,
    }

    let w = world().await;
    let (ticket, request) = w.read().await;
    // The first answer satisfies the JSON schema but cannot be decoded as a Score.
    let wrong_type = json!({ "score": 80, "citations": ["profile"] });
    assert!(request.schema.is_valid(&wrong_type));
    w.fake.script(FakeStep::Respond(wrong_type.to_string()));
    w.fake.script(FakeStep::Respond(valid()));
    let gateway = w.gateway(Some(&w.pool), Duration::from_secs(5));
    let completion = gateway
        .complete_for_candidate::<Score>(&w.ctx(), &ticket, request, &NoFurtherCheck)
        .await
        .expect("the repair succeeds");
    assert_eq!(completion.value.score, 80);
    assert!(completion.value.citations.is_empty());
    assert_eq!(w.fake.requests().len(), 2);
    let rows = w.store.inner.records();
    let [first, repair] = rows.as_slice() else {
        panic!("expected one row per dispatched attempt");
    };
    assert_eq!(first.outcome, UsageOutcome::SchemaViolation);
    assert_eq!(repair.outcome, UsageOutcome::Success);
    assert_eq!(completion.sent, [first.id, repair.id]);
    assert_eq!(completion.usage_record_id, repair.id);
}

#[tokio::test]
async fn invalid_repair_returns_both_schema_violation_records() {
    let w = world().await;
    w.fake.script(FakeStep::Respond("not json".to_owned()));
    w.fake
        .script(FakeStep::Respond(json!({"score": "invalid"}).to_string()));
    let gateway = w.gateway(Some(&w.pool), Duration::from_secs(5));
    let task = w.spawn_call(gateway, Arc::new(NoFurtherCheck)).await;

    let result = finished(task).await;
    let Err(CandidateCallError::AfterDispatch {
        cause: LlmError::SchemaViolation,
        sent,
    }) = result
    else {
        panic!("expected schema failure with both usage IDs: {result:?}");
    };
    assert_eq!(w.fake.requests().len(), 2);
    let rows = w.store.inner.records();
    let [first, repair] = rows.as_slice() else {
        panic!("expected one row per dispatched attempt");
    };
    assert_eq!(first.outcome, UsageOutcome::SchemaViolation);
    assert_eq!(repair.outcome, UsageOutcome::SchemaViolation);
    assert_eq!(sent, [first.id, repair.id]);
}

#[tokio::test]
async fn budget_exhaustion_on_a_retry_retains_the_committed_id() {
    let w = world().await;
    w.fake.script(FakeStep::Fail(LlmError::ProviderUnavailable));
    w.fake.script(FakeStep::Respond(valid()));
    let (reached, proceed) = w.store.stop_at(2);
    let gateway = w.gateway(Some(&w.pool), Duration::from_secs(5));
    let task = w.spawn_call(gateway, Arc::new(NoFurtherCheck)).await;
    tokio::time::timeout(BOUND, reached.notified())
        .await
        .expect("the retry boundary");
    w.store
        .set_budget_override(w.org.as_uuid(), Some(1))
        .await
        .unwrap();
    proceed.notify_one();

    let result = finished(task).await;
    let Err(CandidateCallError::AfterDispatch {
        cause: LlmError::BudgetExhausted { .. },
        sent,
    }) = result
    else {
        panic!("expected budget exhaustion with the committed usage ID: {result:?}");
    };
    assert_eq!(w.fake.requests().len(), 1);
    let rows = w.store.inner.records();
    assert_eq!(rows.len(), 1);
    assert_eq!(sent, [rows[0].id]);
    assert_eq!(w.reserved_tokens().await, 0);
}

#[tokio::test]
async fn a_reservation_release_error_preserves_the_consent_refusal_and_prior_ids() {
    let w = world().await;
    w.fake.script(FakeStep::Respond("not json".to_owned()));
    w.fake.script(FakeStep::Respond(valid()));
    let (reached, proceed) = w.store.stop_at(2);
    let gateway = w.gateway(Some(&w.pool), Duration::from_secs(5));
    let task = w.spawn_call(gateway, Arc::new(NoFurtherCheck)).await;
    tokio::time::timeout(BOUND, reached.notified())
        .await
        .expect("the repair boundary");
    w.consent(ConsentAction::Withdrawn, None).await;
    w.store.refuse_settlement.store(true, Ordering::SeqCst);
    proceed.notify_one();

    let result = finished(task).await;
    let Err(CandidateCallError::AttemptRefused {
        reason: RefusalReason::Consent,
        sent,
    }) = result
    else {
        panic!("expected the original consent refusal: {result:?}");
    };
    assert_eq!(w.fake.requests().len(), 1);
    let rows = w.store.inner.records();
    assert_eq!(rows.len(), 1);
    assert_eq!(sent, [rows[0].id]);
}

#[tokio::test]
async fn a_failed_usage_write_ends_the_call_with_only_committed_ids() {
    let w = world().await;
    w.fake.script(FakeStep::Respond("not json".to_owned()));
    w.fake.script(FakeStep::Fail(LlmError::ProviderUnavailable));
    w.fake.script(FakeStep::Respond(valid()));
    let (reached, proceed) = w.store.stop_at(2);
    let gateway = w.gateway(Some(&w.pool), Duration::from_secs(5));
    let task = w.spawn_call(gateway, Arc::new(NoFurtherCheck)).await;
    tokio::time::timeout(BOUND, reached.notified())
        .await
        .expect("the repair boundary");
    let first = &w.store.inner.records()[0];
    w.store.refuse_usage_write.store(true, Ordering::SeqCst);
    proceed.notify_one();

    let Err(CandidateCallError::AccountingUnavailable { sent }) = finished(task).await else {
        panic!("dispatch accounting fails the call");
    };
    assert_eq!(sent, vec![first.id]);
    assert_eq!(w.fake.requests().len(), 2);
    assert_eq!(w.store.inner.records().len(), 1);
    assert_eq!(w.reserved_tokens().await, 0);
}

#[tokio::test]
async fn a_feature_check_refuses_with_its_own_reason_and_names_what_was_sent() {
    let w = world().await;
    w.fake.script(FakeStep::Fail(LlmError::ProviderUnavailable));
    w.fake.script(FakeStep::Respond(valid()));
    let (reached, proceed) = w.store.stop_at(2);
    let check = Arc::new(ToggleCheck {
        refuse: AtomicBool::new(false),
    });
    let gateway = w.gateway(Some(&w.pool), Duration::from_secs(5));
    let task = w.spawn_call(gateway, check.clone()).await;
    tokio::time::timeout(BOUND, reached.notified())
        .await
        .expect("the retry's boundary");
    check.refuse.store(true, Ordering::SeqCst);
    proceed.notify_one();
    let Err(CandidateCallError::AttemptRefused { reason, sent }) = finished(task).await else {
        panic!("the check refuses")
    };
    assert_eq!(reason, RefusalReason::Feature("calibration_changed"));
    assert_eq!(sent.len(), 1);
    assert_eq!(w.fake.requests().len(), 1);
}

#[tokio::test]
async fn a_grant_that_expires_while_the_authorization_waits_for_the_candidate_lock_refuses() {
    let w = world().await;
    let expiry = start()
        .checked_add(jiff::SignedDuration::from_secs(30))
        .unwrap();
    w.consent(ConsentAction::Granted, Some(expiry)).await;
    w.fake.script(FakeStep::Respond(valid()));
    let (reached, proceed) = w.store.stop_at(1);
    let gateway = w.gateway(Some(&w.pool), Duration::from_secs(30));
    let task = w.spawn_call(gateway, Arc::new(NoFurtherCheck)).await;
    tokio::time::timeout(BOUND, reached.notified())
        .await
        .expect("the boundary");
    // Another transaction holds the candidate row while the clock passes the expiry.
    let mut holder = testing::tenant_tx(&w.pool, w.org).await;
    repo::candidates::get_for_update(&mut holder, w.unit, w.candidate)
        .await
        .unwrap()
        .unwrap();
    proceed.notify_one();
    w.clock.advance(Duration::from_secs(31));
    holder.commit().await.unwrap();
    let result = finished(task).await;
    assert!(
        matches!(
            result,
            Err(CandidateCallError::AttemptRefused {
                reason: RefusalReason::Consent,
                ..
            })
        ),
        "{result:?}"
    );
    assert!(w.fake.requests().is_empty());
}

struct GatedCheck {
    entered: Notify,
    proceed: Notify,
}

impl AttemptCheck for GatedCheck {
    fn check<'a>(
        &'a self,
        _tx: &'a mut TenantTx,
        _proof: &'a ConsentProof,
    ) -> BoxFuture<'a, Result<(), AttemptRefusal>> {
        Box::pin(async move {
            self.entered.notify_one();
            self.proceed.notified().await;
            Ok(())
        })
    }
}

#[tokio::test]
async fn a_grant_that_expires_during_a_passing_feature_check_refuses() {
    let w = world().await;
    let expiry = start()
        .checked_add(jiff::SignedDuration::from_secs(30))
        .unwrap();
    w.consent(ConsentAction::Granted, Some(expiry)).await;
    w.fake.script(FakeStep::Respond(valid()));
    let check = Arc::new(GatedCheck {
        entered: Notify::new(),
        proceed: Notify::new(),
    });
    let gateway = w.gateway(Some(&w.pool), Duration::from_secs(5));
    let task = w.spawn_call(gateway, check.clone()).await;
    tokio::time::timeout(BOUND, check.entered.notified())
        .await
        .expect("the feature check runs after the first proof succeeds");
    assert!(w.reserved_tokens().await > 0);
    w.clock.advance(Duration::from_secs(31));
    check.proceed.notify_one();

    let result = finished(task).await;
    assert!(
        matches!(result, Err(CandidateCallError::AttemptRefused {
            reason: RefusalReason::Consent,
            ref sent,
        }) if sent.is_empty()),
        "{result:?}"
    );
    assert!(w.fake.requests().is_empty());
    assert_eq!(w.reserved_tokens().await, 0);
}

struct OtherCandidateCheck {
    ticket: ConsentTicket,
    now: Timestamp,
    passed: AtomicUsize,
}

impl AttemptCheck for OtherCandidateCheck {
    fn check<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        _proof: &'a ConsentProof,
    ) -> BoxFuture<'a, Result<(), AttemptRefusal>> {
        Box::pin(async move {
            let proof = require_active_consent(
                tx,
                self.ticket.business_unit_id(),
                self.ticket.candidate_id(),
                self.ticket.purpose(),
                self.now,
            )
            .await
            .expect("the other candidate still has consent");
            assert!(proof.matches(&self.ticket));
            self.passed.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })
    }
}

#[tokio::test]
async fn a_feature_check_for_another_candidate_cannot_authorize_a_retry() {
    let w = world().await;
    let user = testing::insert_user(&w.pool, w.org, "second@acme.test", OrgRole::Owner, None).await;
    let other = testing::insert_candidate(
        &w.pool,
        w.org,
        w.unit,
        user,
        "Second Candidate",
        "second-candidate@acme.test",
        start(),
    )
    .await;
    append_consent(
        &w.pool,
        w.org,
        w.unit,
        other,
        Purpose::AiScoring,
        ConsentAction::Granted,
        1,
        None,
        w.clock.now(),
    )
    .await;
    let mut tx = testing::tenant_tx(&w.pool, w.org).await;
    let ticket = require_active_consent(&mut tx, w.unit, other, Purpose::AiScoring, w.clock.now())
        .await
        .unwrap()
        .ticket();
    tx.commit().await.unwrap();
    let check = Arc::new(OtherCandidateCheck {
        ticket,
        now: w.clock.now(),
        passed: AtomicUsize::new(0),
    });
    w.fake.script(FakeStep::Fail(LlmError::ProviderUnavailable));
    w.fake.script(FakeStep::Respond(valid()));
    let (reached, proceed) = w.store.stop_at(2);
    let gateway = w.gateway(Some(&w.pool), Duration::from_secs(5));
    let task = w.spawn_call(gateway, check.clone()).await;
    tokio::time::timeout(BOUND, reached.notified())
        .await
        .expect("the retry boundary");
    assert_eq!(check.passed.load(Ordering::SeqCst), 1);
    assert_eq!(w.fake.requests().len(), 1);
    w.consent(ConsentAction::Withdrawn, None).await;
    proceed.notify_one();

    let result = finished(task).await;
    assert!(
        matches!(result, Err(CandidateCallError::AttemptRefused {
            reason: RefusalReason::Consent, ref sent,
        }) if sent.as_slice() == [w.store.inner.records()[0].id]),
        "{result:?}"
    );
    assert_eq!(check.passed.load(Ordering::SeqCst), 1);
    assert_eq!(w.fake.requests().len(), 1);
    assert_eq!(w.reserved_tokens().await, 0);
}

#[tokio::test]
async fn an_authorization_that_times_out_on_a_lock_sends_nothing() {
    // Before any attempt was sent: a retryable storage error.
    let w = world().await;
    w.fake.script(FakeStep::Respond(valid()));
    let (reached, proceed) = w.store.stop_at(1);
    let gateway = w.gateway(Some(&w.pool), Duration::from_millis(200));
    let task = w.spawn_call(gateway, Arc::new(NoFurtherCheck)).await;
    tokio::time::timeout(BOUND, reached.notified())
        .await
        .expect("the boundary");
    let mut holder = testing::tenant_tx(&w.pool, w.org).await;
    repo::candidates::get_for_update(&mut holder, w.unit, w.candidate)
        .await
        .unwrap()
        .unwrap();
    proceed.notify_one();
    let result = finished(task).await;
    assert!(
        matches!(result, Err(CandidateCallError::Llm(LlmError::Storage(_)))),
        "{result:?}"
    );
    assert!(w.fake.requests().is_empty());
    assert_eq!(w.reserved_tokens().await, 0);
    holder.commit().await.unwrap();

    // After an attempt was sent: the call ends and makes no further attempt.
    let w = world().await;
    w.fake.script(FakeStep::Respond("not json".to_owned()));
    w.fake.script(FakeStep::Respond(valid()));
    let (reached, proceed) = w.store.stop_at(2);
    let gateway = w.gateway(Some(&w.pool), Duration::from_millis(200));
    let task = w.spawn_call(gateway, Arc::new(NoFurtherCheck)).await;
    tokio::time::timeout(BOUND, reached.notified())
        .await
        .expect("the repair's boundary");
    let mut holder = testing::tenant_tx(&w.pool, w.org).await;
    repo::candidates::get_for_update(&mut holder, w.unit, w.candidate)
        .await
        .unwrap()
        .unwrap();
    proceed.notify_one();
    let Err(CandidateCallError::AuthorizationUnavailable { sent }) = finished(task).await else {
        panic!("the authorization of the repair times out")
    };
    assert_eq!(sent.len(), 1);
    assert_eq!(w.fake.requests().len(), 1);
    assert_eq!(w.reserved_tokens().await, 0);
    holder.commit().await.unwrap();
}

#[tokio::test]
async fn a_gateway_without_an_authorization_pool_sends_nothing() {
    let w = world().await;
    let (ticket, request) = w.read().await;
    let result = w
        .gateway(None, Duration::from_secs(5))
        .complete_for_candidate::<Value>(&w.ctx(), &ticket, request, &NoFurtherCheck)
        .await;
    assert!(
        matches!(
            result,
            Err(CandidateCallError::Llm(LlmError::NotConfigured))
        ),
        "{result:?}"
    );
    assert!(w.fake.requests().is_empty());
}

#[tokio::test]
async fn nothing_is_held_across_the_provider_call_on_a_pool_of_one_connection() {
    let w = world().await;
    let single = PgPoolOptions::new()
        .max_connections(1)
        .connect_with((*w.pool.connect_options()).clone())
        .await
        .expect("a pool of one connection");
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    w.fake.script(FakeStep::Gated {
        output: valid(),
        started: started.clone(),
        release: release.clone(),
    });
    let gateway = w.gateway(Some(&single), Duration::from_secs(5));
    let task = w.spawn_call(gateway, Arc::new(NoFurtherCheck)).await;
    tokio::time::timeout(BOUND, started.notified())
        .await
        .expect("the request is held at the provider");
    // The one connection is free and the candidate row is not locked: a withdrawal commits on
    // it while the request is held.
    tokio::time::timeout(BOUND, w.consent_on(&single, ConsentAction::Withdrawn, None))
        .await
        .expect("the withdrawal commits while the request is held");
    release.notify_one();
    assert!(
        finished(task).await.is_ok(),
        "the authorized attempt completes"
    );
    assert_eq!(w.fake.requests().len(), 1);
}

impl World {
    /// Stores a succeeded parse with `skills` for the candidate, under the active grant.
    async fn parse(&self, skills: &[&str]) -> uuid::Uuid {
        let (document, parse) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        let profile = json!({
            "version": 1,
            "positions": [],
            "languages": [],
            "skills": skills.iter().map(|name| json!({ "name": name })).collect::<Vec<_>>(),
        });
        let mut tx = self.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
            .bind(self.org.to_string())
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO candidate_documents (id, organization_id, business_unit_id, candidate_id,
                 kind, object_key, content_kind, size_bytes, sha256, created_at)
             VALUES ($1, $2, $3, $4, 'resume', 'key/' || $1, 'pdf', 10, repeat('a', 64), now())",
        )
        .bind(document)
        .bind(self.org.as_uuid())
        .bind(self.unit.as_uuid())
        .bind(self.candidate.as_uuid())
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO resume_parses (id, organization_id, business_unit_id, candidate_id,
                 document_id, status, extractor, parser_version, received_on, created_at,
                 source_text, source_text_sha256, parsed_profile_json, consent_grant_id,
                 completed_at)
             SELECT $1, $2, $3, $4, $5, 'succeeded', 'pdf_text', 'rp1', '2026-01-01', now(),
                 'text', sha256('text'), $6::jsonb, id, now()
             FROM privacy_consents WHERE candidate_id = $4 ORDER BY occurred_at DESC LIMIT 1",
        )
        .bind(parse)
        .bind(self.org.as_uuid())
        .bind(self.unit.as_uuid())
        .bind(self.candidate.as_uuid())
        .bind(document)
        .bind(profile.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        parse
    }

    async fn skills(&self, parse: uuid::Uuid) -> Result<Vec<SkillInput>, ConsentError> {
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        let proof = require_active_consent(
            &mut tx,
            self.unit,
            self.candidate,
            Purpose::AiScoring,
            self.clock.now(),
        )
        .await?;
        let skills = ai_inputs::skill_names(&mut tx, &proof, parse).await;
        tx.commit().await.unwrap();
        skills
    }

    async fn resume_pages(&self, parse: uuid::Uuid) -> Result<CandidateAiInput, ConsentError> {
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        let proof = require_active_consent(
            &mut tx,
            self.unit,
            self.candidate,
            Purpose::AiScoring,
            self.clock.now(),
        )
        .await?;
        let pages = ai_inputs::resume_pages(&mut tx, &proof, parse).await;
        tx.commit().await.unwrap();
        pages
    }

    /// The ticket and the skill inputs of a new parse.
    async fn embed_inputs(&self, skills: &[&str]) -> (ConsentTicket, Vec<CandidateAiInput>) {
        let parse = self.parse(skills).await;
        let (ticket, _) = self.read().await;
        let inputs = self.skills(parse).await.unwrap();
        (
            ticket,
            inputs.into_iter().map(|skill| skill.input).collect(),
        )
    }

    fn embed_ctx(&self) -> AiCallContext {
        AiCallContext {
            purpose: "fit.embed",
            ..self.ctx()
        }
    }
}

fn batches_of_two() -> FakeProvider {
    FakeProvider::new().with_embed_batch_limit(2)
}

#[tokio::test]
async fn skill_names_are_normalized_and_read_only_under_the_grant_that_stored_them() {
    let w = world().await;
    let parse = w.parse(&["  Ｒｕｓｔ  Lang ", "   ", "SQL"]).await;
    let skills = w.skills(parse).await.unwrap();
    let read: Vec<_> = skills.iter().map(|s| (s.index, s.text_digest)).collect();
    let digest = |text: &str| -> [u8; 32] { Sha256::digest(text).into() };
    assert_eq!(read, [(0, digest("rust lang")), (2, digest("sql"))]);

    w.consent(ConsentAction::Withdrawn, None).await;
    w.consent(ConsentAction::Granted, None).await;
    assert!(matches!(w.skills(parse).await, Err(ConsentError::NotFound)));
}

#[tokio::test]
async fn ocr_text_is_read_only_under_the_grant_that_stored_it() {
    let w = world().await;
    let parse = w.parse(&["Rust"]).await;
    let mut tx = w.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(w.org.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("UPDATE resume_parses SET extractor = 'vision_ocr' WHERE id = $1")
        .bind(parse)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    w.resume_pages(parse).await.unwrap();

    w.consent(ConsentAction::Withdrawn, None).await;
    w.consent(ConsentAction::Granted, None).await;
    assert!(matches!(
        w.resume_pages(parse).await,
        Err(ConsentError::NotFound)
    ));
}

#[tokio::test]
async fn a_split_embedding_call_records_one_usage_per_request() {
    let w = world_with(batches_of_two()).await;
    let (ticket, inputs) = w.embed_inputs(&["a", "b", "c", "d", "e"]).await;
    let gateway = w.gateway(Some(&w.pool), Duration::from_secs(5));
    let answer = gateway
        .embed_for_candidate(&w.embed_ctx(), &ticket, inputs, &NoFurtherCheck)
        .await
        .unwrap();

    let requests = w.fake.embed_requests();
    let sizes: Vec<_> = requests.iter().map(|r| r.inputs.len()).collect();
    assert_eq!(sizes, [2, 2, 1]);
    let records = w.store.inner.records();
    let ids: Vec<_> = records.iter().map(|r| r.id).collect();
    assert_eq!(answer.sent, ids);
    assert_eq!(answer.usage_record_id, ids[2]);
    assert_eq!(answer.embeddings.vectors.len(), 5);
    assert_eq!(answer.embeddings.model, "fake-embed");
    assert!(
        records
            .iter()
            .all(|r| r.model.as_deref() == Some("fake-embed"))
    );
    let configuration = EmbeddingConfiguration {
        provider: ProviderKind::Fake,
        model: "fake-embed".to_owned(),
        endpoint: None,
        account_generation: None,
    };
    assert_eq!(
        answer.embeddings.config_digest,
        configuration.digest(answer.embeddings.dimensions)
    );
}

#[tokio::test]
async fn a_change_between_batches_stops_the_call_and_names_what_was_sent() {
    for withdraw in [true, false] {
        let w = world_with(batches_of_two()).await;
        let (ticket, inputs) = w.embed_inputs(&["a", "b", "c"]).await;
        let (reached, proceed) = w.store.stop_at(2);
        let check = Arc::new(ToggleCheck {
            refuse: AtomicBool::new(false),
        });
        let gateway = w.gateway(Some(&w.pool), Duration::from_secs(5));
        let ctx = w.embed_ctx();
        let task = tokio::spawn({
            let check = check.clone();
            async move {
                gateway
                    .embed_for_candidate(&ctx, &ticket, inputs, check.as_ref())
                    .await
            }
        });
        tokio::time::timeout(BOUND, reached.notified())
            .await
            .expect("the second batch's boundary");
        if withdraw {
            // A new grant is not the ticket's grant.
            w.consent(ConsentAction::Withdrawn, None).await;
            w.consent(ConsentAction::Granted, None).await;
        } else {
            check.refuse.store(true, Ordering::SeqCst);
        }
        proceed.notify_one();

        let result = tokio::time::timeout(BOUND, task).await.unwrap().unwrap();
        let Err(CandidateCallError::AttemptRefused { reason, sent }) = result else {
            panic!("{result:?}")
        };
        let expected = if withdraw {
            RefusalReason::Consent
        } else {
            RefusalReason::Feature("calibration_changed")
        };
        assert_eq!(reason, expected);
        assert_eq!(sent, [w.store.inner.records()[0].id]);
        assert_eq!(w.fake.embed_requests().len(), 1);
        assert_eq!(w.reserved_tokens().await, 0);
    }
}

#[tokio::test]
async fn an_embedding_call_the_ticket_does_not_cover_sends_nothing() {
    let w = world().await;
    let other = world().await;
    let (ticket, inputs) = w.embed_inputs(&["rust"]).await;
    let (foreign_ticket, foreign_inputs) = other.embed_inputs(&["sql"]).await;
    let gateway = w.gateway(Some(&w.pool), Duration::from_secs(5));
    let mixed: Vec<_> = inputs.iter().chain(&foreign_inputs).cloned().collect();
    let cases = [
        // Another organization's ticket, and another organization's input.
        (w.embed_ctx(), &foreign_ticket, foreign_inputs.clone()),
        (w.embed_ctx(), &ticket, mixed),
        (other.embed_ctx(), &ticket, inputs.clone()),
    ];
    for (ctx, ticket, inputs) in cases {
        let result = gateway
            .embed_for_candidate(&ctx, ticket, inputs, &NoFurtherCheck)
            .await;
        assert!(
            matches!(result, Err(CandidateCallError::TicketMismatch)),
            "{result:?}"
        );
    }
    let none = gateway
        .embed_for_candidate(&w.embed_ctx(), &ticket, Vec::new(), &NoFurtherCheck)
        .await;
    assert!(
        matches!(none, Err(CandidateCallError::NoInputs)),
        "{none:?}"
    );
    let many = vec![inputs[0].clone(); 101];
    let many = gateway
        .embed_for_candidate(&w.embed_ctx(), &ticket, many, &NoFurtherCheck)
        .await;
    assert!(
        matches!(
            many,
            Err(CandidateCallError::Llm(LlmError::InputTooLarge { .. }))
        ),
        "{many:?}"
    );
    assert!(w.fake.embed_requests().is_empty());
    assert!(w.store.inner.records().is_empty());
}

#[tokio::test]
async fn a_malformed_embedding_answer_is_a_recorded_failure() {
    let w = world_with(FakeProvider::new().with_dimensions(0)).await;
    let (ticket, inputs) = w.embed_inputs(&["rust"]).await;
    let gateway = w.gateway(Some(&w.pool), Duration::from_secs(5));
    let result = gateway
        .embed_for_candidate(&w.embed_ctx(), &ticket, inputs, &NoFurtherCheck)
        .await;
    let Err(CandidateCallError::AfterDispatch { cause, sent }) = result else {
        panic!("{result:?}")
    };
    assert!(matches!(cause, LlmError::SchemaViolation), "{cause:?}");
    let records = w.store.inner.records();
    assert_eq!(sent, [records[0].id]);
    assert_eq!(records[0].outcome, UsageOutcome::SchemaViolation);
}

/// A score of this evaluation's own call records that call, and only under its grant.
#[tokio::test]
async fn a_score_of_a_dispatched_call_records_its_usage_under_the_same_grant() {
    let w = world().await;
    let (ticket, inputs) = w.embed_inputs(&["rust"]).await;
    let gateway = w.gateway(Some(&w.pool), Duration::from_secs(5));
    let sent = gateway
        .embed_for_candidate(&w.embed_ctx(), &ticket, inputs, &NoFurtherCheck)
        .await
        .unwrap();
    let append = async || {
        let mut tx = testing::tenant_tx(&w.pool, w.org).await;
        let proof = require_active_consent(
            &mut tx,
            w.unit,
            w.candidate,
            Purpose::AiScoring,
            w.clock.now(),
        )
        .await
        .unwrap();
        let result = ai_audit::append_score(
            &mut tx,
            &proof,
            NewScoreEntry {
                embeddings: ScoreEmbeddings::Sent(&sent),
                prompt_version: "1",
                weights: &Weights::default(),
                resume_parse_id: uuid::Uuid::from_u128(1),
                outcome: &json!({}),
            },
            w.clock.now(),
        )
        .await;
        let entries = ai_audit::list(&mut tx, AiAuditFilter::default(), None, 10)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        (result, entries)
    };
    let (result, entries) = append().await;
    result.unwrap();
    assert_eq!(entries[0].usage_record_id, Some(sent.usage_record_id));
    assert_eq!(entries[0].llm_purpose, "fit.embed");

    w.consent(ConsentAction::Withdrawn, None).await;
    w.consent(ConsentAction::Granted, None).await;
    let (result, entries) = append().await;
    assert!(
        matches!(result, Err(AppendError::NotThisConsent)),
        "{result:?}"
    );
    assert_eq!(entries.len(), 1);
}
