//! ATS-002 S7 AC 2, the property "no PII canary after anonymization", on a real PostgreSQL 17
//! database and a local object store (consent and privacy spec §5.8, §7.6).
//!
//! Each case seeds two to four candidates of an EU unit (no legal hold) and a US unit (a one-year
//! hold). Every piece of each candidate's personal data carries the candidate's own canary: the
//! name, the email, the phone, a review request's message and staff response, an AI evaluation's
//! outcome, and a stored file. Some candidates are erased, by the candidate through the portal
//! or by staff; a US erasure is scheduled and the sweeper runs it after the hold. Then the object
//! deletion job runs. The property:
//!
//! - no erased candidate's canary is in any table, read in system scope, job payloads included;
//! - no stored object holds it, and no captured log line does;
//! - no export of another candidate holds it;
//! - every row about a candidate who was not erased is unchanged.
//!
//! This test is alone in its binary: it installs a process-wide log subscriber, and `tracing`
//! caches each callsite's interest process-wide.

mod erasure_support;

use std::io::Write;
use std::sync::{Arc, Mutex};

use ats_core::db;
use ats_core::privacy::audit::Actor;
use ats_core::privacy::erasure::{ErasureStatus, Requester};
use ats_core::privacy::registry::{self, CandidateRef};
use ats_core::privacy::sweep;
use ats_core::testing::{self, TestDatabase};
use erasure_support::{Seeded, World, dump_database, system_execute};
use jiff::{SignedDuration, Timestamp};
use proptest::prelude::*;
use proptest::test_runner::{Config, TestRunner};
use sqlx::PgPool;
use uuid::Uuid;

#[derive(Clone, Default)]
struct CapturedLogs(Arc<Mutex<Vec<u8>>>);

impl Write for CapturedLogs {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CapturedLogs {
    type Writer = Self;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

impl CapturedLogs {
    fn contents(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

/// One seeded candidate: in which unit, and how (or whether) it is erased.
#[derive(Debug, Clone, Copy)]
struct Plan {
    us: bool,
    erase: Option<Requested>,
}

#[derive(Debug, Clone, Copy)]
enum Requested {
    Portal,
    Staff,
}

fn plans() -> impl Strategy<Value = Vec<Plan>> {
    let plan = (
        any::<bool>(),
        prop::option::of(prop_oneof![Just(Requested::Portal), Just(Requested::Staff)]),
    )
        .prop_map(|(us, erase)| Plan { us, erase });
    prop::collection::vec(plan, 2..=4).prop_filter(
        "at least one candidate is erased and one is kept",
        |plans| plans.iter().any(|p| p.erase.is_some()) && plans.iter().any(|p| p.erase.is_none()),
    )
}

struct Harness {
    pool: PgPool,
    root: Arc<tempfile::TempDir>,
    logs: CapturedLogs,
}

async fn run_case(harness: &Harness, plans: Vec<Plan>, case: usize) {
    let pool = &harness.pool;
    let start: Timestamp = "2026-12-01T10:00:00Z".parse().unwrap();
    let world = World::new(pool, &format!("canary-{case}"), harness.root.clone()).await;
    let mut seeded: Vec<(Seeded, Plan)> = Vec::new();
    for (index, plan) in plans.iter().enumerate() {
        let canary = format!("canary{}", Uuid::new_v4().simple());
        let phone = 2_000_000_000 + (case as u64) * 10 + index as u64;
        let unit = if plan.us { world.us } else { world.eu };
        seeded.push((world.seed(unit, &canary, phone, start).await, *plan));
    }
    // Nobody's retention ends during the case: only erasure removes data here.
    system_execute(
        pool,
        "UPDATE candidates SET retention_until = now() + interval '20 years'
         WHERE organization_id = $1",
        world.org.as_uuid(),
    )
    .await;

    let kept_before = kept_rows(pool, &seeded).await;
    let mut requests = Vec::new();
    for (candidate, plan) in &seeded {
        let Some(requested) = plan.erase else {
            continue;
        };
        let requester = match requested {
            Requested::Portal => Requester::Candidate {
                session_id: candidate.session,
                evidence_message_id: "sign-in@ats.veytor.test".to_owned(),
            },
            Requested::Staff => Requester::Staff(world.owner),
        };
        let mut tx = testing::tenant_tx(pool, world.org).await;
        let receipt = world
            .erasure
            .erase(
                &mut tx,
                &CandidateRef {
                    business_unit_id: candidate.unit,
                    candidate_id: candidate.id,
                    at: start,
                },
                requester,
                None,
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let expected = if plan.us {
            ErasureStatus::Scheduled
        } else {
            ErasureStatus::Completed
        };
        assert_eq!(receipt.status, expected);
        requests.push(receipt.request_id);
    }
    // The sweeper runs the scheduled erasures once the hold has ended.
    let after_hold = start + SignedDuration::from_hours(366 * 24);
    sweep::sweep_organization(&world.erasure, world.org, after_hold)
        .await
        .unwrap();
    for request in requests {
        world.delete_objects(request).await.unwrap();
    }

    assert_eq!(
        kept_rows(pool, &seeded).await,
        kept_before,
        "rows about the candidates who were not erased changed"
    );
    let dump = dump_database(pool).await;
    let logs = harness.logs.contents();
    let mut exports = String::new();
    let token = testing::insert_session(pool, world.org, world.owner, after_hold).await;
    let (_, staff) = ats_core::auth::sessions::resolve(pool, &token, after_hold)
        .await
        .unwrap()
        .unwrap();
    let audience = ats_core::privacy::ExportAudience::Staff(staff.unwrap());
    for (candidate, plan) in &seeded {
        if plan.erase.is_some() {
            continue;
        }
        let mut tx = testing::tenant_tx(pool, world.org).await;
        let document = testing::export_document(
            &mut tx,
            &CandidateRef {
                business_unit_id: candidate.unit,
                candidate_id: candidate.id,
                at: after_hold,
            },
            &ats_core::privacy::export::Caller {
                audience: &audience,
                actor: Actor::User(world.owner),
                trace_id: None,
            },
            ats_core::privacy::export::ExportFor::NewRequest,
            &registry::ExportContext {
                screening_hash_key: None,
                keys: &ats_core::testing::digest_keys(),
                store: None,
                clock: &ats_core::ai::SystemClock,
                white_label_rpo: false,
                share_grant: None,
            },
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        exports.push_str(&document.to_string());
        assert!(exports.contains(&candidate.canary), "the export works");
    }
    for (candidate, plan) in &seeded {
        let phone = format!("+1{}", candidate.phone_canary);
        if plan.erase.is_none() {
            assert!(
                dump.contains(&candidate.canary),
                "a kept candidate keeps their data"
            );
            assert!(
                dump.contains(&candidate.tax_id_digest_hex),
                "a kept candidate keeps their tax ID digest (the dump shows it as hex)"
            );
            assert!(world.stored_bytes_contain(&candidate.canary));
            continue;
        }
        for needle in [
            candidate.canary.as_str(),
            phone.as_str(),
            candidate.tax_id_digest_hex.as_str(),
        ] {
            assert!(!dump.contains(needle), "a table holds an erased canary");
            assert!(!logs.contains(needle), "a log line holds an erased canary");
            assert!(
                !exports.contains(needle),
                "another export holds an erased canary"
            );
        }
        assert!(
            !world.stored_bytes_contain(&candidate.canary),
            "a stored object holds an erased canary"
        );
    }
    assert!(
        testing::snapshot(pool, "object_deletions").await.is_empty(),
        "the deletion job emptied the outbox"
    );
}

/// Every row about the candidates who are not erased, in every table, read in system scope.
async fn kept_rows(pool: &PgPool, seeded: &[(Seeded, Plan)]) -> Vec<String> {
    let dump = dump_database(pool).await;
    let kept: Vec<String> = seeded
        .iter()
        .filter(|(_, plan)| plan.erase.is_none())
        .map(|(candidate, _)| candidate.id.to_string())
        .collect();
    let mut rows: Vec<String> = dump
        .lines()
        .filter(|line| !line.starts_with("task") && !line.starts_with("task_attempt"))
        .filter(|line| kept.iter().any(|id| line.contains(id.as_str())))
        .map(str::to_owned)
        .collect();
    rows.sort();
    rows
}

#[test]
fn no_canary_survives_erasure() {
    let logs = CapturedLogs::default();
    tracing::subscriber::set_global_default(
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_writer(logs.clone())
            .with_ansi(false)
            .finish(),
    )
    .expect("the only subscriber of this binary");
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let test_db = runtime.block_on(TestDatabase::create());
    let pool = runtime.block_on(async {
        let pool = db::connect(&test_db.settings()).await.unwrap();
        db::migrate(&pool).await.unwrap();
        pool
    });
    let harness = Harness {
        pool,
        root: Arc::new(tempfile::tempdir().unwrap()),
        logs,
    };
    let mut runner = TestRunner::new(Config {
        cases: 8,
        failure_persistence: None,
        ..Config::default()
    });
    let case = std::sync::atomic::AtomicUsize::new(0);
    runner
        .run(&plans(), |plans| {
            let case = case.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            runtime.block_on(run_case(&harness, plans, case));
            Ok(())
        })
        .unwrap();
}
