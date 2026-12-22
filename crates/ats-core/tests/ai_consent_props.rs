//! ATS-002 S5 AC 3, the property "no scoring without active consent", on a real PostgreSQL 17
//! database with the gateway's fake provider and a manual clock.
//!
//! Each case is an arbitrary history of grants (with or without an expiry, at notice versions 1
//! to 3), withdrawals, expiries, raises of the minimum notice version, and clock moves,
//! interleaved with scorings by the test feature, some of them with a change committed while
//! their call is in flight (on the fake's gate, never a timer). A model of the ledger says, at
//! each step, which consent is active. The property:
//!
//! - the fake provider receives the candidate's canary exactly when an active consent covered
//!   it at the start of the call;
//! - every stored result and audit row references the grant that was still the active consent
//!   when it was committed, and a result whose consent changed during the call is discarded with
//!   one `ai.discarded_consent_changed`;
//! - the organization's chain verifies after every case.
//!
//! A raised minimum notice version is one global row: each case raises it and restores it when
//! it ends, and this binary runs in the `consent-minimums` nextest group with every other test
//! that raises one.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use ats_core::ai::{Clock, FakeProvider, FakeStep, GatewaySettings, ManualClock};
use ats_core::auth::OrgRole;
use ats_core::country_packs::{CountryCode, Purpose};
use ats_core::db;
use ats_core::ids::{BusinessUnitId, CandidateId, ConsentId, OrganizationId};
use ats_core::privacy::ai_audit::{self, AiAuditFilter};
use ats_core::privacy::audit::{Actor, AuditAction, AuditFilter};
use ats_core::privacy::consents::ConsentAction;
use ats_core::repo;
use ats_core::testing::ai_feature::{
    self, ScoreOutcome, ScoringFeature, append_consent, fake_gateway,
};
use ats_core::testing::notice_minimums::{RaisedMinimum, raised_min_notice_version};
use ats_core::testing::{self, TestDatabase};
use jiff::{SignedDuration, Timestamp};
use proptest::prelude::*;
use proptest::test_runner::{Config, TestRunner};
use serde_json::json;
use sqlx::PgPool;
use tokio::sync::Notify;

const BOUND: Duration = Duration::from_secs(60);

/// A change to the ledger, the pack, or the clock.
#[derive(Debug, Clone, Copy)]
enum Change {
    Grant {
        version: u32,
        expires_in: Option<i64>,
    },
    Withdraw,
    Expire,
    RaiseMin(u32),
    Advance(i64),
}

#[derive(Debug, Clone, Copy)]
enum Step {
    Change(Change),
    Score,
    /// A scoring with `Change` committed while its call is in flight.
    ScoreDuring(Change),
}

fn change() -> impl Strategy<Value = Change> {
    prop_oneof![
        3 => (1u32..=3, prop::option::of(1i64..120))
            .prop_map(|(version, expires_in)| Change::Grant { version, expires_in }),
        2 => Just(Change::Withdraw),
        1 => Just(Change::Expire),
        1 => (1u32..=3).prop_map(Change::RaiseMin),
        2 => (1i64..90).prop_map(Change::Advance),
    ]
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        3 => change().prop_map(Step::Change),
        3 => Just(Step::Score),
        2 => change().prop_map(Step::ScoreDuring),
    ]
}

/// The ledger's latest row and the pack's minimum, as the spec defines an active consent.
#[derive(Debug, Default)]
struct Model {
    latest: Option<(ConsentId, ConsentAction, u32, Option<Timestamp>)>,
    min_version: u32,
}

impl Model {
    /// The active consent at `now`, if any.
    fn active(&self, now: Timestamp) -> Option<ConsentId> {
        match self.latest {
            Some((id, ConsentAction::Granted, version, expires_at))
                if version >= self.min_version.max(1) && expires_at.is_none_or(|e| e > now) =>
            {
                Some(id)
            }
            _ => None,
        }
    }
}

struct Harness {
    pool: PgPool,
    clock: Arc<ManualClock>,
    fake: Arc<FakeProvider>,
    feature: ScoringFeature,
}

struct Subject {
    org: OrganizationId,
    unit: BusinessUnitId,
    candidate: CandidateId,
    canary: String,
}

impl Harness {
    async fn apply(
        &self,
        s: &Subject,
        model: &mut Model,
        raised: &mut Option<RaisedMinimum>,
        change: Change,
    ) {
        let now = self.clock.now();
        let append = |action, version, expires_at| {
            append_consent(
                &self.pool,
                s.org,
                s.unit,
                s.candidate,
                Purpose::AiScoring,
                action,
                version,
                expires_at,
                now,
            )
        };
        match change {
            Change::Grant {
                version,
                expires_in,
            } => {
                let expires_at = expires_in
                    .map(|secs| now.checked_add(SignedDuration::from_secs(secs)).unwrap());
                let row = append(ConsentAction::Granted, version, expires_at).await;
                model.latest = Some((row.id, row.action, row.notice.version, row.expires_at));
            }
            Change::Withdraw | Change::Expire => {
                let action = if matches!(change, Change::Withdraw) {
                    ConsentAction::Withdrawn
                } else {
                    ConsentAction::Expired
                };
                let row = append(action, 1, None).await;
                model.latest = Some((row.id, row.action, row.notice.version, None));
            }
            Change::RaiseMin(version) => {
                model.min_version = model.min_version.max(version);
                // The unit's country (create_organization makes a US unit): a minimum is one
                // global row, restored when the case ends.
                let country = CountryCode::parse("US").expect("US is a country");
                match raised {
                    Some(guard) => guard.raise(&self.pool, model.min_version).await,
                    None => {
                        *raised = Some(
                            raised_min_notice_version(
                                &self.pool,
                                country,
                                Purpose::AiScoring,
                                model.min_version,
                            )
                            .await,
                        );
                    }
                }
            }
            Change::Advance(secs) => {
                self.clock
                    .advance(Duration::from_secs(u64::try_from(secs).unwrap()));
            }
        }
    }

    fn canary_requests(&self, s: &Subject) -> usize {
        self.fake
            .requests()
            .iter()
            .filter(|r| r.content.contains(&s.canary))
            .count()
    }

    async fn score(&self, s: &Subject) -> ScoreOutcome {
        self.feature
            .score(s.org, s.unit, s.candidate, Actor::System)
            .await
            .expect("score")
    }
}

/// What the model expects of the case's stored rows.
#[derive(Default)]
struct Expected {
    calls: usize,
    stored: Vec<ConsentId>,
    discarded: usize,
    skipped: usize,
}

async fn run_case(h: &Harness, steps: Vec<Step>, n: u32) {
    let (org, unit) = testing::create_organization(&h.pool, &format!("props-{n}")).await;
    let user = testing::insert_user(
        &h.pool,
        org,
        &format!("owner-{n}@props.test"),
        OrgRole::Owner,
        None,
    )
    .await;
    let canary = format!("cnry{}", uuid::Uuid::new_v4().simple());
    let candidate = testing::insert_candidate(
        &h.pool,
        org,
        unit,
        user,
        &format!("Ana {canary}"),
        &format!("ana-{n}@props.test"),
        h.clock.now(),
    )
    .await;
    let s = Subject {
        org,
        unit,
        candidate,
        canary,
    };
    let mut model = Model::default();
    let mut raised: Option<RaisedMinimum> = None;
    let mut expected = Expected::default();

    for step in steps {
        match step {
            Step::Change(change) => h.apply(&s, &mut model, &mut raised, change).await,
            Step::Score => {
                let active = model.active(h.clock.now());
                let outcome = h.score(&s).await;
                match active {
                    Some(consent) => {
                        assert!(
                            matches!(outcome, ScoreOutcome::Stored(_)),
                            "{outcome:?} under {consent}"
                        );
                        expected.calls += 1;
                        expected.stored.push(consent);
                    }
                    None => {
                        assert_eq!(outcome, ScoreOutcome::Skipped);
                        expected.skipped += 1;
                    }
                }
            }
            Step::ScoreDuring(change) => {
                let Some(consent) = model.active(h.clock.now()) else {
                    assert_eq!(h.score(&s).await, ScoreOutcome::Skipped);
                    expected.skipped += 1;
                    h.apply(&s, &mut model, &mut raised, change).await;
                    continue;
                };
                let started = Arc::new(Notify::new());
                let release = Arc::new(Notify::new());
                h.fake.script(FakeStep::Gated {
                    output: json!({ "score": 50, "citations": [s.canary] }).to_string(),
                    started: started.clone(),
                    release: release.clone(),
                });
                let feature = h.feature.clone();
                let (o, u, c) = (s.org, s.unit, s.candidate);
                let task = tokio::spawn(async move { feature.score(o, u, c, Actor::System).await });
                tokio::time::timeout(BOUND, started.notified())
                    .await
                    .expect("call started");
                h.apply(&s, &mut model, &mut raised, change).await;
                release.notify_one();
                let outcome = tokio::time::timeout(BOUND, task)
                    .await
                    .unwrap()
                    .unwrap()
                    .expect("score");
                expected.calls += 1;
                if model.active(h.clock.now()) == Some(consent) {
                    assert!(
                        matches!(outcome, ScoreOutcome::Stored(_)),
                        "{outcome:?} after {change:?}"
                    );
                    expected.stored.push(consent);
                } else {
                    assert_eq!(outcome, ScoreOutcome::Discarded, "after {change:?}");
                    expected.discarded += 1;
                }
            }
        }
        assert_eq!(
            h.canary_requests(&s),
            expected.calls,
            "the canary reached the provider only under an active consent"
        );
    }

    let mut tx = testing::tenant_tx(&h.pool, s.org).await;
    let mut entries = ai_audit::list(&mut tx, AiAuditFilter::default(), None, 100)
        .await
        .unwrap();
    entries.reverse();
    let stored: Vec<ConsentId> = entries.iter().map(|e| e.consent_id).collect();
    assert_eq!(
        stored, expected.stored,
        "each stored row names the consent active at its commit"
    );
    let filter = |action| AuditFilter {
        action: Some(action),
        ..AuditFilter::default()
    };
    let discarded = repo::audit_logs::list(
        &mut tx,
        &filter(AuditAction::AiDiscardedConsentChanged),
        None,
        100,
    )
    .await
    .unwrap();
    assert_eq!(discarded.len(), expected.discarded);
    let skipped =
        repo::audit_logs::list(&mut tx, &filter(AuditAction::AiSkippedNoConsent), None, 100)
            .await
            .unwrap();
    assert_eq!(skipped.len(), expected.skipped);
    let report = ai_audit::verify(&mut tx).await.unwrap();
    assert!(report.verified, "{report:?}");
    assert_eq!(report.entries, expected.stored.len() as u64);
    tx.commit().await.unwrap();
    // The canary is in the payloads only: never in a chained row.
    for row in testing::snapshot(&h.pool, "ai_scoring_audit_logs").await {
        assert!(!row.contains(&s.canary), "{row}");
    }
}

#[test]
fn no_scoring_without_an_active_consent() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let test_db = runtime.block_on(TestDatabase::create());
    let pool = runtime.block_on(async {
        let pool = db::connect(&test_db.settings()).await.expect("connect");
        db::migrate(&pool).await.expect("migrate");
        pool
    });
    let clock = Arc::new(
        ManualClock::new("2026-12-07T09:00:00Z".parse().unwrap())
            .holding(GatewaySettings::default().request_timeout),
    );
    let fake = Arc::new(FakeProvider::new());
    fake.respond_for(
        ai_feature::LLM_PURPOSE,
        json!({ "score": 60, "citations": [] }),
    );
    let harness = Harness {
        feature: ScoringFeature::new(
            pool.clone(),
            fake_gateway(fake.clone(), clock.clone()),
            clock.clone(),
        ),
        pool,
        clock,
        fake,
    };
    let mut runner = TestRunner::new(Config {
        cases: 32,
        failure_persistence: None,
        ..Config::default()
    });
    let counter = AtomicU32::new(0);
    let result = runner.run(&prop::collection::vec(step(), 1..24), |steps| {
        let n = counter.fetch_add(1, Ordering::SeqCst);
        runtime.block_on(run_case(&harness, steps, n));
        Ok(())
    });
    if let Err(err) = result {
        panic!("{err}");
    }
}
