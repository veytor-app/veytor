//! The sweeper's error line for files of erased candidates that are still there after a day
//! (consent and privacy spec §7.8). It has a test binary of its own: it captures the logs of its
//! thread, and a parallel test without a subscriber could cache the line's call site as off.

mod erasure_support;

use std::io::Write;
use std::sync::{Arc, Mutex};

use ats_core::db;
use ats_core::ids::CandidateId;
use ats_core::privacy::erasure::Requester;
use ats_core::privacy::jobs::DELETE_OBJECTS_JOB;
use ats_core::privacy::registry::CandidateRef;
use ats_core::privacy::sweep::{self, SweepReport};
use ats_core::testing::{self, TestDatabase};
use erasure_support::World;
use jiff::{SignedDuration, Timestamp};
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

async fn sweep(world: &World, now: Timestamp) -> SweepReport {
    sweep::sweep_organization(&world.erasure, world.org, now)
        .await
        .unwrap()
}

/// Erases an EU candidate, which has no legal hold, and returns the request's ID.
async fn erase(world: &World, candidate_id: CandidateId, at: Timestamp) -> Uuid {
    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    let receipt = world
        .erasure
        .erase(
            &mut tx,
            &CandidateRef {
                business_unit_id: world.eu,
                candidate_id,
                at,
            },
            Requester::Staff(world.owner),
            None,
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    receipt.request_id
}

/// The deletion jobs enqueued for `request`.
async fn enqueued(pool: &PgPool, request: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM underway.task
         WHERE task_queue_name = $1 AND input -> 'step_input' ->> 'erasure_request_id' = $2",
    )
    .bind(DELETE_OBJECTS_JOB)
    .bind(request.to_string())
    .fetch_one(pool)
    .await
    .unwrap()
}

#[derive(Clone, Default)]
struct CapturedLogs(Arc<Mutex<Vec<u8>>>);

impl CapturedLogs {
    /// Every error-level line logged since the last call.
    fn take_errors(&self) -> Vec<String> {
        let bytes = std::mem::take(&mut *self.0.lock().unwrap());
        String::from_utf8(bytes)
            .unwrap()
            .lines()
            .filter(|line| line.contains(" ERROR "))
            .map(str::to_owned)
            .collect()
    }
}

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

/// Files of an erasure that are still there after a day are one error line per organization and
/// sweep, with IDs, the count and the age of the oldest row, and no object key.
#[tokio::test]
async fn stale_deletions_are_logged_as_one_error_without_object_keys() {
    const STALE: usize = 21;
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.unwrap();
    db::migrate(&pool).await.unwrap();
    let root = Arc::new(tempfile::tempdir().unwrap());
    let world = World::new(&pool, "stale-log", root.clone()).await;
    let quiet = World::new(&pool, "nothing-stale", root).await;
    let t0: Timestamp = "2026-12-01T10:00:00Z".parse().unwrap();
    let mut requests = Vec::new();
    let logs = CapturedLogs::default();
    let _guard = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_writer(logs.clone())
            .with_ansi(false)
            .finish(),
    );

    // One erasure a day and a half old; the others are an hour younger than a day.
    for index in 0..STALE {
        let at = if index == 0 {
            t0
        } else {
            t0 + SignedDuration::from_hours(13)
        };
        let candidate = world
            .seed(
                world.eu,
                &format!("stalelog{index}"),
                4_000_000_100 + index as u64,
                at,
            )
            .await;
        requests.push(erase(&world, candidate.id, at).await);
    }
    let keys: Vec<String> = testing::snapshot(&pool, "object_deletions")
        .await
        .iter()
        .map(|row| {
            let row: Value = serde_json::from_str(row).unwrap();
            row["object_key"].as_str().unwrap().to_owned()
        })
        .collect();
    assert_eq!(keys.len(), STALE);
    logs.take_errors();

    let fresh = sweep(&world, t0 + SignedDuration::from_hours(23)).await;
    assert_eq!(fresh.deletions_enqueued, 0);
    assert_eq!(logs.take_errors(), Vec::<String>::new());

    let report = sweep(&world, t0 + SignedDuration::from_hours(36)).await;
    assert_eq!(report.deletions_enqueued, 1);
    let errors = logs.take_errors();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains(&format!("organization_id={}", world.org)));
    assert!(errors[0].contains("requests=1 "), "{errors:?}");
    assert!(errors[0].contains(&requests[0].to_string()));
    assert!(errors[0].contains("oldest_age_hours=36"), "{errors:?}");

    let report = sweep(&world, t0 + SignedDuration::from_hours(40)).await;
    assert_eq!(report.deletions_enqueued, STALE as u64);
    for request in &requests {
        assert!(enqueued(&pool, *request).await >= 1, "{request}");
    }
    let errors = logs.take_errors();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("requests=21 "), "{errors:?}");
    assert!(errors[0].contains("oldest_age_hours=40"), "{errors:?}");
    let named = requests
        .iter()
        .filter(|request| errors[0].contains(&request.to_string()))
        .count();
    assert_eq!(named, 20, "{errors:?}");
    for key in &keys {
        assert!(!errors[0].contains(key.as_str()), "{errors:?}");
    }

    sweep(&quiet, t0 + SignedDuration::from_hours(40)).await;
    assert_eq!(logs.take_errors(), Vec::<String>::new());
}
