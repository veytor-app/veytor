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
    AiCallContext, AttemptCheck, AttemptRefusal, BoxFuture, CandidateCallError, CandidateRequest,
    Clock, FakeProvider, FakeStep, GatewaySettings, InMemoryUsageStore, LlmError, LlmGateway,
    ManualClock, NoFurtherCheck, ProviderConfig, ProviderKind, RefusalReason,
    StaticCredentialResolver, UsageRecord, UsageStore,
};
use ats_core::auth::OrgRole;
use ats_core::country_packs::Purpose;
use ats_core::db;
use ats_core::ids::{BusinessUnitId, CandidateId, OrganizationId};
use ats_core::privacy::ai_inputs;
use ats_core::privacy::consents::ConsentAction;
use ats_core::privacy::guard::{ConsentProof, ConsentTicket, require_active_consent};
use ats_core::repo;
use ats_core::tenancy::TenantTx;
use ats_core::testing::ai_feature::{self, append_consent};
use ats_core::testing::{self, TestDatabase};
use jiff::Timestamp;
use serde_json::{Value, json};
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
    stop: Mutex<Option<Stop>>,
}

impl StoppingStore {
    fn new() -> Self {
        Self {
            inner: InMemoryUsageStore::new(),
            reservations: AtomicUsize::new(0),
            refuse_usage_write: AtomicBool::new(false),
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
        fake: Arc::new(FakeProvider::new()),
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
            embedding_model: None,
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
    ) -> tokio::task::JoinHandle<Result<Value, CandidateCallError>> {
        let (ticket, request) = self.read().await;
        let ctx = self.ctx();
        tokio::spawn(async move {
            gateway
                .complete_for_candidate::<Value>(&ctx, &ticket, request, check.as_ref())
                .await
                .map(|completion| completion.value)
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
    task: tokio::task::JoinHandle<Result<Value, CandidateCallError>>,
) -> Result<Value, CandidateCallError> {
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
