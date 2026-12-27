//! The commit of an import (migration importer spec §§7.6 and 7.7, ADR 0024 A1): what each row
//! writes, what changed since the preview, redelivery, stop, permissions, and the races of a row
//! against an erasure.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use ats_core::ai::ManualClock;
use ats_core::auth::OrgRole;
use ats_core::db;
use ats_core::ids::{
    BusinessUnitId, CandidateId, ImportBatchId, JobId, OrganizationId, PipelineStageId, UserId,
};
use ats_core::imports::commit::{self, CommitJob, CommitSettings, Confirmation, Requested};
use ats_core::imports::model::{BatchStatus, DateFormat, Mapping, MappingDefaults, ValueMappings};
use ats_core::imports::reader::{Cell, Delimiter, Encoding, Format};
use ats_core::imports::{
    CheckedRow, RowInput, Target, load_unit_rules, plan, summarize, validate_row,
};
use ats_core::jobs::{self, JobStatus};
use ats_core::privacy::erasure::{Erasure, Requester};
use ats_core::privacy::registry::CandidateRef;
use ats_core::repo::imports::{self as store, RowFilter};
use ats_core::testing::resumes::RecordingResumeQueue;
use ats_core::testing::{self, TestDatabase, pipeline::PipelineApplicationFixture};
use jiff::Timestamp;
use sqlx::PgPool;

const NAME: u32 = 0;
const EMAIL: u32 = 1;
const PHONE: u32 = 2;
const DATE: u32 = 3;
const JOB: u32 = 4;
const STAGE: u32 = 5;

struct World {
    _database: TestDatabase,
    pool: PgPool,
    org: OrganizationId,
    unit: BusinessUnitId,
    owner: UserId,
    fixture: PipelineApplicationFixture,
    /// The candidate that was there before any import, with an application in the job.
    ada: CandidateId,
    now: Timestamp,
    settings: CommitSettings,
}

fn at(text: &str) -> Timestamp {
    text.parse().unwrap()
}

/// `name, email, phone, last activity, job, stage`.
type Line<'a> = [&'a str; 6];

fn line<'a>(name: &'a str, email: &'a str) -> Line<'a> {
    [name, email, "", "", "", ""]
}

impl World {
    async fn new() -> Self {
        let database = TestDatabase::create().await;
        let pool = db::connect(&database.settings()).await.unwrap();
        db::migrate(&pool).await.unwrap();
        let (org, _) = testing::create_organization(&pool, "importer").await;
        // A unit in DE, without a legal hold, so an erasure runs at once.
        let unit = testing::create_business_unit(&pool, org, "EU unit").await;
        let owner =
            testing::insert_user(&pool, org, "owner@importer.example", OrgRole::Owner, None).await;
        let ada = testing::insert_candidate(
            &pool,
            org,
            unit,
            owner,
            "Ada Example",
            "ada@example.test",
            at("2026-01-10T00:00:00Z"),
        )
        .await;
        let fixture = testing::pipeline::insert_application(
            &pool,
            org,
            unit,
            ada,
            owner,
            at("2026-01-10T00:00:00Z"),
        )
        .await;
        jobs::testing::set_job_status(
            &pool,
            JobId::from_uuid(fixture.job_id),
            JobStatus::Open,
            at("2026-01-10T00:00:00Z"),
        )
        .await;
        let now = at("2026-03-01T09:00:00Z");
        let settings = CommitSettings {
            keys: testing::digest_keys(),
            clock: Arc::new(ManualClock::new(now)),
            lock_timeout: Duration::from_secs(20),
            public_origin: Some("https://jobs.example.test".to_owned()),
            email: None,
            deliver_notice: None,
            phone: None,
            resumes: Arc::new(RecordingResumeQueue::default()),
        };
        Self {
            _database: database,
            pool,
            org,
            unit,
            owner,
            fixture,
            ada,
            now,
            settings,
        }
    }

    fn mapping(&self) -> Mapping {
        let job = JobId::from_uuid(self.fixture.job_id);
        let fields = [
            (Target::FullName, NAME),
            (Target::Email, EMAIL),
            (Target::Phone, PHONE),
            (Target::LastActivityOn, DATE),
            (Target::Job, JOB),
            (Target::Stage, STAGE),
        ];
        let stages = [(
            "Interview".to_owned(),
            PipelineStageId::from_uuid(self.fixture.interview_stage_id),
        )];
        Mapping {
            fields: fields.into_iter().collect(),
            defaults: MappingDefaults {
                date_format: Some(DateFormat::YearMonthDay),
                ..MappingDefaults::default()
            },
            values: ValueMappings {
                job: [("eng".to_owned(), Some(job))].into_iter().collect(),
                stage: [(job, stages.into_iter().collect())].into_iter().collect(),
            },
            ..Mapping::default()
        }
    }

    /// A batch of `lines` in `previewed`, as the dry run leaves it.
    async fn previewed(&self, file: u8, lines: &[Line<'_>]) -> ImportBatchId {
        let id = ImportBatchId::new();
        let mapping = self.mapping();
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        let key = format!("orgs/{}/imports/{id}", self.org.as_uuid());
        store::insert(
            &mut tx,
            &store::NewBatch {
                id,
                business_unit_id: self.unit,
                object_key: &key,
                size_bytes: 10,
                file_digest: &[file; 32],
                created_by: self.owner,
                created_at: self.now,
                expires_at: self.now + jiff::SignedDuration::from_hours(14 * 24),
            },
        )
        .await
        .unwrap();
        let found = store::Inspection {
            format: Format::Csv,
            encoding: Some(Encoding::Utf8),
            delimiter: Some(Delimiter::Semicolon),
            row_count: lines.len() as u64,
            columns: &[],
            suggested_mapping: &BTreeMap::new(),
        };
        store::save_inspection(&mut tx, self.unit, id, 0, &found, self.now)
            .await
            .unwrap();
        store::save_mapping(
            &mut tx, self.unit, id, 0, &mapping, &[2; 32], false, self.now,
        )
        .await
        .unwrap();
        let unit_rules = load_unit_rules(&mut tx, self.unit, &mapping, false)
            .await
            .unwrap()
            .unwrap();
        let keys = testing::digest_keys();
        let digest = |kind: &str, value: &str| keys.tax_id_digest(self.org, kind, value);
        let rules = unit_rules.plan_rules(&mapping, self.now, &digest);
        let rows: Vec<CheckedRow> = lines
            .iter()
            .enumerate()
            .map(|(index, values)| {
                let cells: Vec<Cell> = values
                    .iter()
                    .map(|value| {
                        if value.is_empty() {
                            Cell::Empty
                        } else {
                            Cell::Text((*value).to_owned())
                        }
                    })
                    .collect();
                validate_row(
                    RowInput {
                        line: index as u64 + 2,
                        cells: &cells,
                        cell_count_mismatch: false,
                    },
                    &rules,
                )
            })
            .collect();
        let existing = store::load_existing(&mut tx, self.unit, id, &[file; 32], &[2; 32], &rows)
            .await
            .unwrap();
        let planned = plan(&rows, &existing, &rules);
        let summary = summarize(&planned, &existing, &rules);
        assert!(
            store::publish_preview(&mut tx, self.unit, id, 1, &planned, &summary, self.now)
                .await
                .unwrap()
        );
        tx.commit().await.unwrap();
        id
    }

    async fn confirm(&self, id: ImportBatchId, version: Option<i32>) -> Requested {
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        let done = commit::request(
            &mut tx,
            self.unit,
            Confirmation {
                batch: id,
                expected_preview_revision: 1,
                confirmation_version: version,
                by: self.owner,
                trace_id: None,
                at: self.now,
            },
        )
        .await
        .unwrap();
        if done == Requested::Started {
            tx.commit().await.unwrap();
        }
        done
    }

    async fn committing(&self, file: u8, lines: &[Line<'_>]) -> ImportBatchId {
        let id = self.previewed(file, lines).await;
        assert_eq!(
            self.confirm(id, Some(commit::CONFIRMATION_VERSION)).await,
            Requested::Started
        );
        id
    }

    fn job(&self, id: ImportBatchId) -> CommitJob {
        CommitJob {
            organization_id: self.org.as_uuid(),
            batch_id: id.as_uuid(),
            revision: 1,
        }
    }

    async fn run(&self, id: ImportBatchId) {
        commit::run(&self.pool, &self.settings, self.job(id))
            .await
            .unwrap();
    }

    async fn text(&self, sql: &str) -> String {
        testing::system_scalar(&self.pool, sql).await.unwrap()
    }

    async fn count(&self, from: &str) -> i64 {
        self.text(&format!("SELECT count(*)::text FROM {from}"))
            .await
            .parse()
            .unwrap()
    }

    async fn status(&self, id: ImportBatchId) -> BatchStatus {
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        store::get(&mut tx, self.unit, id)
            .await
            .unwrap()
            .unwrap()
            .status
    }

    /// `line: action error_codes` for every row, by line.
    async fn outcomes(&self, id: ImportBatchId) -> Vec<String> {
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        store::rows(&mut tx, self.unit, id, RowFilter::default(), 0, 1_000)
            .await
            .unwrap()
            .into_iter()
            .map(|row| {
                let mut text = row
                    .committed_action
                    .map_or("pending", |action| action.as_str())
                    .to_owned();
                for error in row.committed_errors {
                    text.push(' ');
                    text.push_str(error.code.as_str());
                }
                text
            })
            .collect()
    }

    async fn retention(&self, email: &str) -> String {
        self.text(&format!(
            "SELECT last_activity_at::text || ' ' || retention_until::text FROM candidates
             WHERE email = '{email}'"
        ))
        .await
    }

    async fn erase(&self, candidate: CandidateId) {
        let erasure = Erasure::new(self.pool.clone(), testing::digest_keys());
        let reference = CandidateRef {
            candidate_id: candidate,
            business_unit_id: self.unit,
            at: self.now,
        };
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        erasure
            .erase(&mut tx, &reference, Requester::Staff(self.owner), None)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
}

#[tokio::test]
async fn each_row_writes_what_the_preview_showed() {
    let world = World::new().await;
    let kept = world.retention("ada@example.test").await;
    let id = world
        .committing(
            1,
            &[
                [
                    "Bia New",
                    "bia@example.test",
                    "",
                    "2026-02-01",
                    "eng",
                    "Interview",
                ],
                [
                    "Ada Example",
                    "ada@example.test",
                    "+4915112345678",
                    "",
                    "",
                    "",
                ],
                line("Ada Example", "ada@example.test"),
                line("", "nameless@example.test"),
                line("Cal New", "cal@example.test"),
                ["Cal New", "cal@example.test", "", "", "eng", ""],
            ],
        )
        .await;

    world.run(id).await;

    assert_eq!(
        world.outcomes(id).await,
        [
            "created",
            "merged",
            "skipped",
            "error full_name.invalid_length",
            "created",
            "merged",
        ]
    );
    assert_eq!(world.status(id).await, BatchStatus::Completed);
    let batch = {
        let mut tx = testing::tenant_tx(&world.pool, world.org).await;
        store::get(&mut tx, world.unit, id).await.unwrap().unwrap()
    };
    let summary = batch.summary.commit.unwrap();
    assert_eq!(
        (
            summary.created,
            summary.merged,
            summary.skipped,
            summary.error,
            summary.applications,
            summary.keys_added
        ),
        (2, 2, 1, 1, 2, 1)
    );
    assert_eq!(batch.processed_rows, 6);
    assert!(batch.purged_at.is_some());
    // A dated row keeps its date; a merge keeps what was stored.
    assert!(
        world
            .retention("bia@example.test")
            .await
            .starts_with("2026-02-01 00:00:00")
    );
    assert_eq!(world.retention("ada@example.test").await, kept);
    assert_eq!(
        world
            .text(
                "SELECT s.default_key FROM applications a
                 JOIN candidates c ON c.id = a.candidate_id
                 JOIN pipeline_stages s ON s.id = a.current_stage_id
                 WHERE c.email = 'bia@example.test'"
            )
            .await,
        "interview"
    );
    assert_eq!(world.count("stage_automation_runs").await, 0);
    assert_eq!(world.count("privacy_consents").await, 0);
    assert_eq!(
        world
            .count("underway.task WHERE task_queue_name = 'pipeline.stage_entry'")
            .await,
        0
    );
    // Each new candidate owes its privacy notice.
    assert_eq!(
        world
            .count(
                "candidates WHERE email IN ('bia@example.test', 'cal@example.test')
                 AND privacy_notice_status IS NOT NULL"
            )
            .await,
        2
    );
    // One creation event for each application, and one move for the mapped stage.
    assert_eq!(
        world
            .count("pipeline_events WHERE kind = 'application_created'")
            .await,
        2
    );
    assert_eq!(
        world
            .count("audit_logs WHERE action IN ('import.confirmed', 'import.finished')")
            .await,
        2
    );
}

#[tokio::test]
async fn a_commit_needs_the_current_confirmation_and_something_to_write() {
    let world = World::new().await;
    let id = world
        .previewed(1, &[line("Bia New", "bia@example.test")])
        .await;
    assert_eq!(
        world.confirm(id, None).await,
        Requested::ConfirmationRequired
    );
    assert_eq!(
        world.confirm(id, Some(0)).await,
        Requested::ConfirmationRequired
    );
    assert_eq!(world.confirm(id, Some(1)).await, Requested::Started);
    assert_eq!(
        world.confirm(id, Some(1)).await,
        Requested::Stale(BatchStatus::Committing)
    );
    assert_eq!(
        world
            .count("underway.task WHERE task_queue_name = 'imports.commit'")
            .await,
        1
    );
    let other = world
        .previewed(2, &[line("Cal New", "cal@example.test")])
        .await;
    assert_eq!(world.confirm(other, Some(1)).await, Requested::InProgress);

    let nothing = world
        .previewed(3, &[line("Ada Example", "ada@example.test")])
        .await;
    assert_eq!(
        world.confirm(nothing, Some(1)).await,
        Requested::NothingToCommit
    );
}

#[tokio::test]
async fn two_deliveries_at_once_write_each_row_once() {
    let world = World::new().await;
    let id = world
        .committing(
            1,
            &[
                ["Bia New", "bia@example.test", "", "", "eng", ""],
                ["Cal New", "cal@example.test", "", "", "eng", ""],
                ["Dee New", "dee@example.test", "", "", "eng", ""],
            ],
        )
        .await;

    let (first, second) = tokio::join!(
        commit::run(&world.pool, &world.settings, world.job(id)),
        commit::run(&world.pool, &world.settings, world.job(id)),
    );
    // The delivery that loses a row decides it again, or leaves it to the job's retry.
    assert!(first.is_ok() || second.is_ok());
    world.run(id).await;

    assert_eq!(world.outcomes(id).await, ["created"; 3]);
    assert_eq!(world.count("candidates").await, 4);
    assert_eq!(world.count("applications").await, 4);
    assert_eq!(world.status(id).await, BatchStatus::Completed);
}

#[tokio::test]
async fn a_change_since_the_preview_is_never_written_to_another_candidate() {
    let world = World::new().await;
    let id = world
        .committing(
            1,
            &[
                line("Bia New", "bia@example.test"),
                [
                    "Ada Example",
                    "ada@example.test",
                    "+4915112345678",
                    "",
                    "",
                    "",
                ],
                line("Cal New", "cal@example.test"),
            ],
        )
        .await;
    world.erase(world.ada).await;
    // The erasure of a candidate the preview names ends the batch.
    assert_eq!(world.status(id).await, BatchStatus::Cancelled);

    let id = world
        .committing(
            2,
            &[
                // Would join the new holder and add an application: not what the preview showed.
                ["Dee New", "dee@example.test", "", "", "eng", ""],
                // Would join the new holder and write nothing.
                line("Eve New", "eve@example.test"),
                line("Cal New", "cal@example.test"),
            ],
        )
        .await;
    testing::insert_candidate(
        &world.pool,
        world.org,
        world.unit,
        world.owner,
        "Somebody Else",
        "eve@example.test",
        world.now,
    )
    .await;
    testing::insert_candidate(
        &world.pool,
        world.org,
        world.unit,
        world.owner,
        "Somebody Else",
        "dee@example.test",
        world.now,
    )
    .await;
    world.run(id).await;
    assert_eq!(
        world.outcomes(id).await,
        ["error row.preview_changed", "skipped", "created"]
    );
    assert_eq!(
        world
            .count("candidates WHERE email IN ('dee@example.test', 'eve@example.test')")
            .await,
        2
    );
    assert_eq!(world.count("applications").await, 1);
}

#[tokio::test]
async fn a_stop_ends_the_batch_and_a_revoked_user_stops_it() {
    let world = World::new().await;
    let id = world
        .committing(1, &[line("Bia New", "bia@example.test")])
        .await;
    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    assert!(
        store::request_stop(&mut tx, world.unit, id, world.now)
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
    world.run(id).await;
    assert_eq!(world.status(id).await, BatchStatus::Cancelled);
    assert_eq!(world.outcomes(id).await, ["pending"]);

    let id = world
        .committing(2, &[line("Cal New", "cal@example.test")])
        .await;
    testing::system_execute(
        &world.pool,
        &format!(
            "UPDATE users SET org_role = 'member' WHERE id = '{}'",
            world.owner.as_uuid()
        ),
    )
    .await;
    world.run(id).await;
    assert_eq!(world.status(id).await, BatchStatus::Failed);
    assert_eq!(
        world
            .text(&format!(
                "SELECT failure_code FROM import_batches WHERE id = '{}'",
                id.as_uuid()
            ))
            .await,
        "permission_revoked"
    );
    assert_eq!(world.count("candidates").await, 1);
}

#[tokio::test]
async fn a_long_file_continues_in_a_new_job() {
    let world = World::new().await;
    let emails: Vec<String> = (0..=commit::ROWS_PER_RUN)
        .map(|n| format!("p{n}@example.test"))
        .collect();
    let lines: Vec<Line<'_>> = emails.iter().map(|email| line("Pat New", email)).collect();
    let id = world.committing(1, &lines).await;
    let queued = "underway.task WHERE task_queue_name = 'imports.commit'";
    assert_eq!(world.count(queued).await, 1);

    world.run(id).await;
    assert_eq!(world.count(queued).await, 2);
    assert_eq!(world.status(id).await, BatchStatus::Committing);

    world.run(id).await;
    assert_eq!(world.count(queued).await, 2);
    assert_eq!(world.status(id).await, BatchStatus::Completed);
}

/// An erasure of the candidate a row names, against the row's transaction, in both orders: both
/// end, the batch is cancelled and keeps no value.
#[tokio::test]
async fn an_erasure_and_a_row_that_names_the_candidate_end_in_both_orders() {
    for erasure_first in [true, false] {
        let world = World::new().await;
        // Ada holds the address; the row is refused for the phone another candidate holds, so
        // both are conflict holders.
        testing::system_execute(
            &world.pool,
            &format!(
                "UPDATE candidates SET phone = '+4915100000000', phone_digest = sha256('ada'::bytea)
                 WHERE id = '{}'",
                world.ada.as_uuid()
            ),
        )
        .await;
        testing::insert_candidate(
            &world.pool,
            world.org,
            world.unit,
            world.owner,
            "Bo Holder",
            "bo@example.test",
            world.now,
        )
        .await;
        let id = world
            .committing(
                1,
                &[
                    [
                        "Ada Example",
                        "bo@example.test",
                        "+4915100000000",
                        "",
                        "",
                        "",
                    ],
                    line("Cal New", "cal@example.test"),
                ],
            )
            .await;

        let mut blocker = testing::tenant_tx(&world.pool, world.org).await;
        let pid = testing::backend_pid(&mut blocker).await;
        testing::execute_plain(
            &mut blocker,
            &format!(
                "SELECT 1 FROM candidates WHERE id = '{}' FOR UPDATE",
                world.ada.as_uuid()
            ),
        )
        .await;
        // Both wait for the lock on Ada; the one that asked first gets it first.
        let row = async {
            if erasure_first {
                testing::until_waiters_on(&world.pool, pid, 1).await;
            }
            world.run(id).await;
        };
        let erasure = async {
            if !erasure_first {
                testing::until_waiters_on(&world.pool, pid, 1).await;
            }
            world.erase(world.ada).await;
        };
        let release = async {
            testing::until_waiters_on(&world.pool, pid, 2).await;
            blocker.commit().await.unwrap();
        };
        tokio::join!(row, erasure, release);

        // After the row, the run may finish the rest of the file before the erasure gets
        // Ada's lock: then the commit already deleted the values.
        let status = world.status(id).await;
        assert!(
            status == BatchStatus::Cancelled
                || (!erasure_first && status == BatchStatus::Completed),
            "{status:?}"
        );
        assert_eq!(
            world
                .count("import_rows WHERE \"values\" IS NOT NULL")
                .await,
            0
        );
    }
}

/// Spec §10: the same bytes with the same mapping create and merge nothing, also after one
/// created candidate was erased.
#[tokio::test]
async fn the_same_file_again_writes_nothing_and_recreates_no_erased_line() {
    let world = World::new().await;
    let lines = [
        ["Bia New", "bia@example.test", "", "", "eng", ""],
        line("Cal New", "cal@example.test"),
    ];
    let first = world.committing(1, &lines).await;
    world.run(first).await;
    let bia: uuid::Uuid = world
        .text("SELECT id::text FROM candidates WHERE email = 'bia@example.test'")
        .await
        .parse()
        .unwrap();
    world.erase(CandidateId::from_uuid(bia)).await;

    let again = world.previewed(1, &lines).await;

    assert_eq!(
        world.confirm(again, Some(1)).await,
        Requested::NothingToCommit
    );
}
