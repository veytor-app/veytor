//! ATS-002 S7 AC 3, the property "erasure is idempotent", on a real PostgreSQL 17 database
//! (consent and privacy spec §7.6, §7.8; ADR 0004 §1, §7).
//!
//! Each case is an arbitrary sequence of portal erasures, staff erasures, sweeper runs, and clock
//! moves on one candidate of an EU unit (erased at once) or a US unit (scheduled until the end of
//! a one-year hold), some of them two at a time on separate connections. The case ends with a
//! sweeper run after the hold. The property: one anonymization (its time never changes once
//! set), one erasure request, every receipt naming that request and equal to every other receipt
//! of the same status (a completed one carrying the anonymization's time), one
//! `erasure.scheduled` for a US candidate whose first request came before the hold ended and none
//! otherwise, and one `erasure.completed`.
//!
//! A second property runs the same sequences on an EU candidate whose retention already ended,
//! so the sweeper's retention path races the erasures: still one anonymization, by exactly one of
//! the two paths.

mod erasure_support;

use std::sync::Arc;

use ats_core::db;
use ats_core::privacy::erasure::{ErasureReceipt, ErasureStatus, Requester};
use ats_core::privacy::registry::CandidateRef;
use ats_core::privacy::sweep;
use ats_core::repo;
use ats_core::testing::{self, TestDatabase};
use erasure_support::{Seeded, World, audit_count, system_execute};
use jiff::{SignedDuration, Timestamp};
use proptest::prelude::*;
use proptest::test_runner::{Config, TestRunner};
use sqlx::PgPool;

/// The US Country Pack's legal hold. It runs from the candidate's last activity, which is the
/// moment the case seeds the candidate.
const US_LEGAL_HOLD_DAYS: i64 = 365;

#[derive(Debug, Clone, Copy)]
enum Op {
    Portal,
    Staff,
    Sweep,
    /// Moves the clock forward by this many days.
    Advance(u16),
}

#[derive(Debug, Clone, Copy)]
enum Step {
    One(Op),
    /// Two operations at the same moment, each in its own transaction.
    Both(Op, Op),
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        Just(Op::Portal),
        Just(Op::Staff),
        Just(Op::Sweep),
        (1u16..400).prop_map(Op::Advance),
    ]
}

fn steps() -> impl Strategy<Value = Vec<Step>> {
    let step = prop_oneof![
        op().prop_map(Step::One),
        (op(), op()).prop_map(|(a, b)| Step::Both(a, b)),
    ];
    prop::collection::vec(step, 1..8)
}

/// Where the candidate's retention stands for the whole case.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Retention {
    /// Retention never ends: every anonymization comes from an erasure request.
    Running,
    /// Retention already ended: the first sweep anonymizes the candidate, recording its own
    /// erasure request, unless an erasure came first.
    Ended,
}

/// Runs `op` at `now`. Returns the receipt of an erasure.
async fn run(world: &World, candidate: &Seeded, op: Op, now: Timestamp) -> Option<ErasureReceipt> {
    let requester = match op {
        Op::Portal => Requester::Candidate {
            session_id: candidate.session,
            evidence_message_id: "sign-in@ats.veytor.test".to_owned(),
        },
        Op::Staff => Requester::Staff(world.owner),
        Op::Sweep => {
            sweep::sweep_organization(&world.erasure, world.org, now)
                .await
                .unwrap();
            return None;
        }
        Op::Advance(_) => return None,
    };
    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    let receipt = world
        .erasure
        .erase(
            &mut tx,
            &CandidateRef {
                business_unit_id: candidate.unit,
                candidate_id: candidate.id,
                at: now,
            },
            requester,
            None,
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    Some(receipt)
}

async fn run_case(
    pool: &PgPool,
    root: Arc<tempfile::TempDir>,
    us: bool,
    retention: Retention,
    steps: Vec<Step>,
    case: usize,
) {
    let start: Timestamp = "2026-12-01T10:00:00Z".parse().unwrap();
    let prefix = match retention {
        Retention::Running => "idempotent",
        Retention::Ended => "idempotent-retention",
    };
    let world = World::new(pool, &format!("{prefix}-{case}"), root).await;
    let unit = if us { world.us } else { world.eu };
    let candidate = world
        .seed(
            unit,
            &format!("{prefix}{case}"),
            3_000_000_000 + case as u64,
            start,
        )
        .await;
    system_execute(
        pool,
        match retention {
            Retention::Running => {
                "UPDATE candidates SET retention_until = now() + interval '100 years'
                 WHERE organization_id = $1"
            }
            Retention::Ended => {
                "UPDATE candidates SET retention_until = '2026-11-01T00:00:00Z'
                 WHERE organization_id = $1"
            }
        },
        world.org.as_uuid(),
    )
    .await;

    let mut now = start;
    let mut receipts = Vec::new();
    let mut anonymized_at = None;
    let mut first_request_at = None;
    let steps = steps
        .into_iter()
        .chain([Step::One(Op::Advance(400)), Step::One(Op::Sweep)]);
    for step in steps {
        if let Step::One(Op::Portal | Op::Staff)
        | Step::Both(Op::Portal | Op::Staff, _)
        | Step::Both(_, Op::Portal | Op::Staff) = step
        {
            first_request_at.get_or_insert(now);
        }
        match step {
            Step::One(Op::Advance(days)) => now += SignedDuration::from_hours(i64::from(days) * 24),
            Step::One(op) => receipts.extend(run(&world, &candidate, op, now).await),
            Step::Both(a, b) => {
                let (a, b) = tokio::join!(
                    run(&world, &candidate, a, now),
                    run(&world, &candidate, b, now)
                );
                receipts.extend(a);
                receipts.extend(b);
            }
        }
        let mut tx = testing::tenant_tx(pool, world.org).await;
        let row = repo::candidates::get(&mut tx, unit, candidate.id)
            .await
            .unwrap()
            .unwrap();
        tx.commit().await.unwrap();
        if anonymized_at.is_some() {
            assert_eq!(row.anonymized_at, anonymized_at, "anonymized twice");
        }
        anonymized_at = row.anonymized_at;
    }

    let requests: Vec<String> = testing::snapshot(pool, "privacy_requests")
        .await
        .into_iter()
        .filter(|row| {
            row.contains(&candidate.id.to_string()) && row.contains("\"kind\":\"erasure\"")
        })
        .collect();
    if retention == Retention::Ended {
        // The final sweep runs after every step, so the candidate ends anonymized either way.
        assert!(
            anonymized_at.is_some(),
            "retention or an erasure anonymized"
        );
        let by_erasure = audit_count(pool, "erasure.completed", candidate.id).await;
        let by_retention = audit_count(pool, "retention.anonymized", candidate.id).await;
        assert_eq!(by_erasure + by_retention, 1, "exactly one path anonymized");
        // The sweeper records its own request, so either path leaves exactly one.
        assert_eq!(requests.len(), 1, "one erasure request");
        if receipts.is_empty() {
            return;
        }
    }
    if receipts.is_empty() {
        assert!(requests.is_empty());
        assert!(anonymized_at.is_none());
        return;
    }
    assert_eq!(requests.len(), 1, "one erasure request");
    let request_id = receipts[0].request_id;
    assert!(
        receipts
            .iter()
            .all(|receipt| receipt.request_id == request_id)
    );
    // A repeated erasure returns the original receipt: every receipt of a status is the same,
    // and a completed one carries the anonymization's time.
    for status in [ErasureStatus::Scheduled, ErasureStatus::Completed] {
        let mut same = receipts.iter().filter(|receipt| receipt.status == status);
        if let Some(first) = same.next() {
            assert!(same.all(|receipt| receipt == first), "{receipts:?}");
        }
    }
    assert!(
        receipts
            .iter()
            .filter(|receipt| receipt.status == ErasureStatus::Completed)
            .all(|receipt| receipt.erased_at == anonymized_at),
        "{receipts:?}"
    );
    assert!(requests[0].contains(&request_id.to_string()));
    assert!(
        anonymized_at.is_some(),
        "the final sweep ran the scheduled erasure"
    );
    if retention == Retention::Running {
        assert_eq!(
            audit_count(pool, "erasure.completed", candidate.id).await,
            1
        );
        assert_eq!(
            audit_count(pool, "retention.anonymized", candidate.id).await,
            0
        );
    }
    let hold_end = start + SignedDuration::from_hours(US_LEGAL_HOLD_DAYS * 24);
    let scheduled = us && first_request_at.is_some_and(|at| at < hold_end);
    assert_eq!(
        audit_count(pool, "erasure.scheduled", candidate.id).await,
        usize::from(scheduled),
        "a US erasure waits only while the hold runs"
    );
}

#[test]
fn any_mix_of_erasures_and_sweeps_erases_once() {
    run_property(&any::<bool>().prop_map(|us| (us, Retention::Running)));
}

/// Retention already ended on an EU candidate: the sweeper's retention path races portal and
/// staff erasures, and the candidate is anonymized once, by one of them.
#[test]
fn erasures_racing_a_due_retention_anonymize_once() {
    run_property(&Just((false, Retention::Ended)));
}

fn run_property(mode: &(impl Strategy<Value = (bool, Retention)> + Clone)) {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let test_db = runtime.block_on(TestDatabase::create());
    let pool = runtime.block_on(async {
        let pool = db::connect(&test_db.settings()).await.unwrap();
        db::migrate(&pool).await.unwrap();
        pool
    });
    let root = Arc::new(tempfile::tempdir().unwrap());
    let mut runner = TestRunner::new(Config {
        cases: 24,
        failure_persistence: None,
        ..Config::default()
    });
    let case = std::sync::atomic::AtomicUsize::new(0);
    runner
        .run(&(mode.clone(), steps()), |((us, retention), steps)| {
            let case = case.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            runtime.block_on(run_case(&pool, root.clone(), us, retention, steps, case));
            Ok(())
        })
        .unwrap();
}

/// The boundary proptest found: a US request on the day the hold ends erases at once, and a
/// request the day before is scheduled.
#[test]
fn a_us_request_on_the_last_hold_day_is_scheduled_and_the_next_day_erases_at_once() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let test_db = runtime.block_on(TestDatabase::create());
    runtime.block_on(async {
        let pool = db::connect(&test_db.settings()).await.unwrap();
        db::migrate(&pool).await.unwrap();
        let root = Arc::new(tempfile::tempdir().unwrap());
        for (case, days) in [(0, 364), (1, 365)] {
            let steps = vec![
                Step::One(Op::Advance(days)),
                Step::Both(Op::Portal, Op::Portal),
            ];
            run_case(&pool, root.clone(), true, Retention::Running, steps, case).await;
        }
    });
}
