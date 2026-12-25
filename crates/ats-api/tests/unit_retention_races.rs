//! Races between a change of a business unit's `retention_days` and the writes that hold one of
//! its candidates and then insert rows referencing the unit: a candidate `PATCH`, a staff
//! erasure, and the two sweeper transactions (spec §4 lock order: organization, then unit, then
//! candidates; ADR 0004 §7).
//!
//! The unit change holds the unit row while it locks the candidates, and a candidate write takes
//! `FOR KEY SHARE` on the unit row through its foreign keys while it holds the candidate. Each
//! write runs in both orders, forced by a held table lock and observed through
//! `pg_blocking_pids`, never a sleep. Neither may end in `40P01`.

mod common;

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use ats_core::country_packs::Purpose;
use ats_core::ids::CandidateId;
use ats_core::privacy::consents::ConsentAction;
use ats_core::privacy::erasure::Erasure;
use ats_core::privacy::sweep::{SweepReport, sweep_organization};
use ats_core::testing;
use ats_core::testing::ai_feature::append_consent;
use common::portal::create_candidate;
use common::team::{self, Org};
use common::{AuthApp, TestResponse};
use jiff::{SignedDuration, Timestamp};
use serde_json::json;
use sqlx::{Postgres, Transaction};

/// A bound for work that must finish once nothing it needs is held.
const FINISH: Duration = Duration::from_secs(10);

/// The write that races the unit change.
#[derive(Clone, Copy)]
enum Write {
    Patch,
    Erasure,
    /// The sweeper's batch: one transaction that holds every candidate with an expired grant.
    SweepGrantBatch,
    /// The sweeper's anonymization of a candidate whose retention ended.
    SweepRetention,
}

/// An organization whose unit holds two candidates, prepared for one [`Write`].
struct Race {
    app: AuthApp,
    org: Org,
    candidates: [CandidateId; 2],
    write: Write,
    /// The time the sweeper runs at.
    sweep_at: Timestamp,
}

type Running<'a> = Pin<Box<dyn Future<Output = u64> + 'a>>;

impl Race {
    async fn new(write: Write) -> Self {
        let app = AuthApp::new().await;
        let org = team::org(&app, "acme").await;
        let mut candidates = Vec::new();
        for email in ["first@example.com", "second@example.com"] {
            let body = json!({ "full_name": "Ana Souza", "email": email });
            let created = create_candidate(&app, &org.owner_token, org.unit, body).await;
            assert_eq!(created.status, 201, "{}", created.text);
            let id = created.json()["id"].as_str().unwrap().parse().unwrap();
            candidates.push(CandidateId::from_uuid(id));
        }
        let candidates = [candidates[0], candidates[1]];
        let now = ats_core::ai::Clock::now(app.clock.as_ref());
        let sweep_at = match write {
            Write::SweepGrantBatch => {
                let expiry = now + SignedDuration::from_hours(24);
                for candidate in candidates {
                    append_consent(
                        &app.pool,
                        org.id,
                        org.unit,
                        candidate,
                        Purpose::TalentPool,
                        ConsentAction::Granted,
                        1,
                        Some(expiry),
                        now,
                    )
                    .await;
                }
                expiry + SignedDuration::from_hours(1)
            }
            // Far past every retention period.
            _ => now + SignedDuration::from_hours(20 * 365 * 24),
        };
        Self {
            app,
            org,
            candidates,
            write,
            sweep_at,
        }
    }

    /// The write, which asserts its own success and returns how many candidates it anonymized
    /// for retention.
    fn write(&self) -> Running<'_> {
        Box::pin(async move {
            let path = format!(
                "/v1/business-units/{}/candidates/{}",
                self.org.unit, self.candidates[0]
            );
            match self.write {
                Write::Patch => {
                    let patched = self
                        .call("PATCH", &path, json!({ "full_name": "Ana Lima" }))
                        .await;
                    assert_eq!(patched.status, 200, "{}", patched.text);
                    0
                }
                Write::Erasure => {
                    let erased = self
                        .call(
                            "POST",
                            &format!("{path}/erasure"),
                            json!({ "confirm": true }),
                        )
                        .await;
                    assert_eq!(erased.status, 200, "{}", erased.text);
                    0
                }
                Write::SweepGrantBatch => {
                    let report = self.sweep().await;
                    assert_eq!(report.expired_grants, 2, "{report:?}");
                    0
                }
                Write::SweepRetention => {
                    let report = self.sweep().await;
                    // A deadlock would show as a skipped candidate.
                    assert_eq!(report.skipped_candidates, 0, "{report:?}");
                    report.retention_anonymized
                }
            }
        })
    }

    async fn sweep(&self) -> SweepReport {
        let erasure = Erasure::new(self.app.pool.clone(), testing::digest_keys());
        sweep_organization(&erasure, self.org.id, self.sweep_at)
            .await
            .expect("sweep the organization")
    }

    async fn call(&self, method: &str, path: &str, body: serde_json::Value) -> TestResponse {
        common::call(
            &self.app.router,
            method,
            path,
            &self.org.owner_token,
            Some(body),
        )
        .await
    }

    async fn change_retention(&self) -> TestResponse {
        let path = format!("/v1/business-units/{}", self.org.unit);
        self.call("PATCH", &path, json!({ "retention_days": 400 }))
            .await
    }

    /// Runs `lock`, a table lock against writes, and holds it: the first transaction to write that
    /// table waits.
    async fn hold(&self, lock: &'static str) -> (Transaction<'static, Postgres>, i32) {
        let mut holder = self.app.pool.begin().await.expect("begin");
        sqlx::query(lock)
            .execute(&mut *holder)
            .await
            .expect("lock the table");
        let pid = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *holder)
            .await
            .expect("read the holder's pid");
        (holder, pid)
    }

    /// The backend that waits for a lock of `pid`.
    async fn waiter_on(&self, pid: i32) -> i32 {
        sqlx::query_scalar(
            "SELECT pid FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid)) LIMIT 1",
        )
        .bind(pid)
        .fetch_one(&self.app.pool)
        .await
        .expect("read the waiter")
    }

    /// The write holds its candidate and waits to insert its audit row; the unit change then
    /// waits for the candidate. The write's foreign key on the unit row must not wait for the
    /// unit change.
    async fn the_write_locks_the_candidate_first(self) {
        let (holder, holder_pid) = self.hold("LOCK TABLE audit_logs IN SHARE MODE").await;
        let mut writing = self.write();
        tokio::select! {
            _ = &mut writing => panic!("the write finished before waiting"),
            () = testing::until_someone_waits_on(&self.app.pool, holder_pid) => {}
        }
        let write_pid = self.waiter_on(holder_pid).await;

        let changing = self.change_retention();
        tokio::pin!(changing);
        tokio::select! {
            response = &mut changing => panic!("the unit change answered before waiting: {}", response.status),
            () = testing::until_someone_waits_on(&self.app.pool, write_pid) => {}
        }

        holder.commit().await.expect("release the audit log");
        let (anonymized, changed) =
            tokio::time::timeout(FINISH, async { tokio::join!(writing, changing) })
                .await
                .expect("both finish once the holder commits");
        assert_eq!(changed.status, 200, "{}", changed.text);

        // The unit change may hold the second candidate when the sweeper selects it, which
        // `SKIP LOCKED` leaves to the next sweep.
        if let Write::SweepRetention = self.write {
            assert!(anonymized >= 1, "the sweep anonymized no candidate");
            let next = self.sweep().await;
            assert_eq!(anonymized + next.retention_anonymized, 2, "{next:?}");
        }
    }

    /// The unit change holds the unit row and has not reached the candidates. The whole write
    /// runs meanwhile: it must not wait for the unit row.
    async fn the_unit_change_locks_the_unit_first(self) {
        let (holder, holder_pid) = self.hold("LOCK TABLE business_units IN SHARE MODE").await;
        let changing = self.change_retention();
        tokio::pin!(changing);
        tokio::select! {
            response = &mut changing => panic!("the unit change answered before waiting: {}", response.status),
            () = testing::until_someone_waits_on(&self.app.pool, holder_pid) => {}
        }

        let anonymized = tokio::time::timeout(FINISH, self.write())
            .await
            .expect("the write finishes while the unit change holds the unit row");
        if let Write::SweepRetention = self.write {
            assert_eq!(anonymized, 2);
        }

        holder.commit().await.expect("release the units");
        let changed = tokio::time::timeout(FINISH, changing)
            .await
            .expect("the unit change finishes once the holder commits");
        assert_eq!(changed.status, 200, "{}", changed.text);
    }
}

#[tokio::test]
async fn a_unit_change_waits_for_a_candidate_patch_without_deadlock() {
    Race::new(Write::Patch)
        .await
        .the_write_locks_the_candidate_first()
        .await;
}

#[tokio::test]
async fn a_candidate_patch_passes_a_unit_change_that_holds_the_unit() {
    Race::new(Write::Patch)
        .await
        .the_unit_change_locks_the_unit_first()
        .await;
}

#[tokio::test]
async fn a_unit_change_waits_for_an_erasure_without_deadlock() {
    Race::new(Write::Erasure)
        .await
        .the_write_locks_the_candidate_first()
        .await;
}

#[tokio::test]
async fn an_erasure_passes_a_unit_change_that_holds_the_unit() {
    Race::new(Write::Erasure)
        .await
        .the_unit_change_locks_the_unit_first()
        .await;
}

#[tokio::test]
async fn a_unit_change_waits_for_a_sweep_batch_without_deadlock() {
    Race::new(Write::SweepGrantBatch)
        .await
        .the_write_locks_the_candidate_first()
        .await;
}

#[tokio::test]
async fn a_sweep_batch_passes_a_unit_change_that_holds_the_unit() {
    Race::new(Write::SweepGrantBatch)
        .await
        .the_unit_change_locks_the_unit_first()
        .await;
}

#[tokio::test]
async fn a_unit_change_waits_for_a_retention_anonymization_without_deadlock() {
    Race::new(Write::SweepRetention)
        .await
        .the_write_locks_the_candidate_first()
        .await;
}

#[tokio::test]
async fn a_retention_anonymization_passes_a_unit_change_that_holds_the_unit() {
    Race::new(Write::SweepRetention)
        .await
        .the_unit_change_locks_the_unit_first()
        .await;
}
