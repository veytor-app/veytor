//! The commit of an import (migration importer spec §§7.6 and 7.7, ADR 0024 A1): what each row
//! writes, what changed since the preview, redelivery, stop, permissions, and the races of a row
//! against an erasure.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use ats_core::ai::ManualClock;
use ats_core::auth::OrgRole;
use ats_core::db;
use ats_core::identity::channel::RecordingCodeChannel;
use ats_core::identity::notice::NoticeLane;
use ats_core::ids::{
    BusinessUnitId, CandidateId, ImportBatchId, JobId, OrganizationId, PipelineStageId, UserId,
};
use ats_core::imports::commit::{self, CommitJob, CommitSettings, Confirmation, Requested};
use ats_core::imports::model::{
    BatchStatus, DateFormat, KeyName, Mapping, MappingDefaults, RowAction, RowErrorCode,
    ValueMappings,
};
use ats_core::imports::reader::{Cell, Delimiter, Encoding, Format};
use ats_core::imports::{
    CheckedRow, RowInput, Target, load_unit_rules, plan, summarize, validate_row,
};
use ats_core::jobs::{self, JobStatus};
use ats_core::privacy::audit::Actor;
use ats_core::privacy::erasure::{Erasure, Requester};
use ats_core::privacy::notice::{self, AuditContext, PhoneChannel};
use ats_core::privacy::registry::CandidateRef;
use ats_core::repo::imports::{self as store, RowFilter};
use ats_core::tenancy::TenantTx;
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
        let unit_rules =
            load_unit_rules(&mut tx, self.unit, &mapping, self.settings.phone.is_some())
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

    async fn candidate(&self, email: &str) -> CandidateId {
        let id = self
            .text(&format!(
                "SELECT id::text FROM candidates WHERE email = '{email}'"
            ))
            .await;
        CandidateId::from_uuid(id.parse().unwrap())
    }

    async fn holder(&self, name: &str, email: &str) -> CandidateId {
        testing::insert_candidate(
            &self.pool, self.org, self.unit, self.owner, name, email, self.now,
        )
        .await
    }

    /// The keys and holders that the committed errors of `line` name.
    async fn conflicts(&self, id: ImportBatchId, line: u64) -> Vec<(KeyName, Option<CandidateId>)> {
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        store::rows(&mut tx, self.unit, id, RowFilter::default(), line - 1, 1)
            .await
            .unwrap()
            .remove(0)
            .committed_errors
            .into_iter()
            .flat_map(|error| error.conflicts)
            .map(|conflict| (conflict.key, conflict.candidate_id))
            .collect()
    }

    /// A transaction that holds the candidate's row, and its backend.
    async fn hold(&self, candidate: CandidateId) -> (TenantTx, i32) {
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        let pid = testing::backend_pid(&mut tx).await;
        testing::execute_plain(
            &mut tx,
            &format!(
                "SELECT 1 FROM candidates WHERE id = '{}' FOR UPDATE",
                candidate.as_uuid()
            ),
        )
        .await;
        (tx, pid)
    }

    async fn stop(&self, id: ImportBatchId) {
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        assert!(
            store::request_stop(&mut tx, self.unit, id, self.now)
                .await
                .unwrap()
        );
        tx.commit().await.unwrap();
    }

    /// Every candidate and application row, as text.
    async fn records(&self) -> String {
        self.text(
            "SELECT concat_ws('|',
                 (SELECT string_agg(c::text, ';' ORDER BY c.id) FROM candidates c),
                 (SELECT string_agg(a::text, ';' ORDER BY a.id) FROM applications a))",
        )
        .await
    }

    /// The batch ended: no row keeps a value, and its file is queued for deletion.
    async fn assert_purged(&self, id: ImportBatchId) {
        assert_eq!(
            self.count(&format!(
                "import_rows WHERE batch_id = '{}' AND \"values\" IS NOT NULL",
                id.as_uuid()
            ))
            .await,
            0
        );
        assert_eq!(
            self.count(&format!(
                "object_deletions WHERE object_key LIKE '%/imports/{id}'"
            ))
            .await,
            1
        );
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
async fn only_a_row_that_created_a_candidate_or_added_a_phone_gives_the_notice_a_turn() {
    let mut world = World::new().await;
    let channel = Arc::new(RecordingCodeChannel::new());
    world.settings.phone = Some(NoticeLane {
        channel: channel.clone(),
        clock: world.settings.clock.clone(),
        origin: "https://jobs.example.test".to_owned(),
    });
    // A phone notice still open for Ada, who has an email: any turn would end it.
    testing::system_execute(
        &world.pool,
        &format!(
            "UPDATE candidates SET phone = '+4915100000001', phone_digest = sha256('ada'::bytea)
             WHERE id = '{}'",
            world.ada.as_uuid()
        ),
    )
    .await;
    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    let context = AuditContext {
        actor: Actor::User(world.owner),
        trace_id: None,
    };
    notice::on_created(
        &mut tx,
        &testing::digest_keys(),
        world.unit,
        world.ada,
        None,
        PhoneChannel::Configured,
        Some("https://jobs.example.test"),
        &context,
        world.now,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let id = world
        .committing(
            1,
            &[
                line("Ada Example", "ada@example.test"),
                ["Pia Phone", "", "+4915112345678", "", "", ""],
            ],
        )
        .await;
    world.run(id).await;

    assert_eq!(world.outcomes(id).await, ["skipped", "created"]);
    let of_ada = format!(
        "SELECT outcome FROM privacy_notices WHERE candidate_id = '{}'",
        world.ada.as_uuid()
    );
    assert_eq!(world.text(&of_ada).await, "pending", "the skipped row");
    assert_eq!(channel.sent().len(), 1, "the created row");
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
    // The refused row names the holder it was refused for, so that an erasure finds the batch.
    let dee = world.candidate("dee@example.test").await;
    assert_eq!(world.conflicts(id, 2).await, [(KeyName::Email, Some(dee))]);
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
    let mut lines: Vec<Line<'_>> = emails.iter().map(|email| line("Pat New", email)).collect();
    lines[0][JOB as usize] = "eng";
    let id = world.committing(1, &lines).await;
    let queued = "underway.task WHERE task_queue_name = 'imports.commit'";
    assert_eq!(world.count(queued).await, 1);

    world.run(id).await;
    assert_eq!(world.count(queued).await, 2);
    assert_eq!(world.status(id).await, BatchStatus::Committing);
    // The board reads the imported application's event while the import still runs.
    assert_eq!(
        world
            .count(
                "pipeline_events e JOIN applications a ON a.id = ANY(e.application_ids)
                 JOIN candidates c ON c.id = a.candidate_id
                 WHERE e.kind = 'application_created' AND c.email = 'p0@example.test'"
            )
            .await,
        1
    );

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
    let records = world.records().await;

    let again = world.previewed(1, &lines).await;

    assert_eq!(
        world.confirm(again, Some(1)).await,
        Requested::NothingToCommit
    );
    assert_eq!(world.records().await, records);
}

/// A refusal repeats after its holder is erased, without naming the erased candidate.
#[tokio::test]
async fn the_same_file_again_repeats_a_refusal_whose_holder_was_erased() {
    let world = World::new().await;
    let holder = [["Bia New", "bia@example.test", "+4915112345678", "", "", ""]];
    let first = world.committing(1, &holder).await;
    world.run(first).await;
    let bia = world.candidate("bia@example.test").await;
    let lines = [
        [
            "Dee Other",
            "dee@example.test",
            "+4915112345678",
            "",
            "",
            "",
        ],
        line("Cal New", "cal@example.test"),
    ];
    let second = world.committing(2, &lines).await;
    world.run(second).await;
    assert_eq!(
        world.outcomes(second).await,
        ["error candidate.phone_match_unconfirmed", "created"]
    );
    world.erase(bia).await;
    let records = world.records().await;

    let again = world.previewed(2, &lines).await;

    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    let rows = store::rows(&mut tx, world.unit, again, RowFilter::default(), 0, 10)
        .await
        .unwrap();
    drop(tx);
    let errors = &rows[0].preview_errors;
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].code, RowErrorCode::PhoneMatchUnconfirmed);
    assert_eq!(errors[0].candidate_id, None);
    assert_eq!(rows[1].preview_action, RowAction::Skip);
    assert_eq!(world.records().await, records);
}

/// A merge row against the erasure of its target, in both orders. A later row waits, so the batch
/// is still committing when the erasure that follows the row reaches it.
#[tokio::test]
async fn an_erasure_and_a_merge_into_the_candidate_end_in_both_orders() {
    for erasure_first in [true, false] {
        let world = World::new().await;
        let bo = world.holder("Bo Holder", "bo@example.test").await;
        let id = world
            .committing(
                1,
                &[
                    [
                        "Ada Example",
                        "ada@example.test",
                        "+4915112345678",
                        "",
                        "",
                        "",
                    ],
                    ["Bo Holder", "bo@example.test", "+4915112345679", "", "", ""],
                ],
            )
            .await;
        let (first, pid) = world.hold(world.ada).await;
        let (later, _) = world.hold(bo).await;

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
            later.commit().await.unwrap();
        };
        let release = async {
            testing::until_waiters_on(&world.pool, pid, 2).await;
            first.commit().await.unwrap();
        };
        tokio::join!(row, erasure, release);

        assert_eq!(world.status(id).await, BatchStatus::Cancelled);
        let merged = if erasure_first { "pending" } else { "merged" };
        assert_eq!(world.outcomes(id).await, [merged, "pending"]);
        world.assert_purged(id).await;
    }
}

/// A holder that appeared after the preview, against its erasure. The preview does not name it:
/// only the row's outcome leads the erasure to the batch.
#[tokio::test]
async fn an_erasure_of_a_holder_that_appeared_after_the_preview_ends_in_both_orders() {
    for erasure_first in [true, false] {
        let world = World::new().await;
        let bo = world.holder("Bo Holder", "bo@example.test").await;
        let id = world
            .committing(
                1,
                &[
                    ["Dee New", "dee@example.test", "", "", "eng", ""],
                    ["Bo Holder", "bo@example.test", "+4915112345679", "", "", ""],
                ],
            )
            .await;
        let dee = world.holder("Somebody Else", "dee@example.test").await;
        let (first, pid) = world.hold(dee).await;
        let (later, _) = world.hold(bo).await;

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
            world.erase(dee).await;
            later.commit().await.unwrap();
        };
        let release = async {
            testing::until_waiters_on(&world.pool, pid, 2).await;
            first.commit().await.unwrap();
        };
        tokio::join!(row, erasure, release);

        if erasure_first {
            // Nothing named the holder yet, and the row is again the one the preview showed.
            assert_eq!(world.status(id).await, BatchStatus::Completed);
            assert_eq!(world.outcomes(id).await, ["created", "merged"]);
        } else {
            assert_eq!(world.status(id).await, BatchStatus::Cancelled);
            assert_eq!(
                world.outcomes(id).await,
                ["error row.preview_changed", "pending"]
            );
        }
        world.assert_purged(id).await;
    }
}

/// S2.7: another request takes the row's email while the row is written.
#[tokio::test]
async fn a_key_taken_while_the_row_is_written_is_decided_again() {
    let world = World::new().await;
    let id = world
        .committing(1, &[["Bia New", "bia@example.test", "", "", "eng", ""]])
        .await;
    let mut other = testing::tenant_tx(&world.pool, world.org).await;
    let pid = testing::backend_pid(&mut other).await;
    testing::execute_plain(
        &mut other,
        &format!(
            "INSERT INTO candidates (id, organization_id, business_unit_id, full_name, email,
                 created_by, last_activity_at, retention_until, created_at)
             VALUES (gen_random_uuid(), '{}', '{}', 'Somebody Else', 'bia@example.test',
                 jsonb_build_object('kind', 'user', 'id', '{}'), now(), now(), now())",
            world.org.as_uuid(),
            world.unit.as_uuid(),
            world.owner.as_uuid()
        ),
    )
    .await;

    let release = async {
        testing::until_waiters_on(&world.pool, pid, 1).await;
        other.commit().await.unwrap();
    };
    tokio::join!(world.run(id), release);

    assert_eq!(world.outcomes(id).await, ["error row.preview_changed"]);
    assert_eq!(
        world
            .count("candidates WHERE email = 'bia@example.test'")
            .await,
        1
    );
    assert_eq!(world.count("applications").await, 1);
}

/// S2.8: a stop that arrives while the row waits for the batch rolls back every write of the row.
#[tokio::test]
async fn a_row_that_fails_after_its_writes_leaves_nothing() {
    let world = World::new().await;
    let id = world
        .committing(
            1,
            &[["Bia New", "bia@example.test", "", "", "eng", "Interview"]],
        )
        .await;
    let written = [
        "candidates",
        "applications",
        "pipeline_events",
        "audit_logs WHERE action <> 'import.finished'",
        "underway.task",
    ];
    let mut before = Vec::new();
    for from in written {
        before.push(world.count(from).await);
    }
    let mut stop = testing::tenant_tx(&world.pool, world.org).await;
    let pid = testing::backend_pid(&mut stop).await;
    assert!(
        store::request_stop(&mut stop, world.unit, id, world.now)
            .await
            .unwrap()
    );

    let release = async {
        testing::until_waiters_on(&world.pool, pid, 1).await;
        stop.commit().await.unwrap();
    };
    tokio::join!(world.run(id), release);

    assert_eq!(world.status(id).await, BatchStatus::Cancelled);
    assert_eq!(world.outcomes(id).await, ["pending"]);
    for (from, count) in written.into_iter().zip(before) {
        assert_eq!(world.count(from).await, count, "{from}");
    }
}

/// A file whose second row joins Ada, so that a test can hold that row.
const HELD_SECOND: [Line<'static>; 2] = [
    ["Bia New", "bia@example.test", "", "", "", ""],
    [
        "Ada Example",
        "ada@example.test",
        "+4915112345678",
        "",
        "",
        "",
    ],
];

#[derive(Clone, Copy, PartialEq)]
enum Interruption {
    Stop,
    Revoke,
    Archive,
}

/// S2.6 and S2.9 in the middle of a file.
#[tokio::test]
async fn a_stop_a_revoked_permission_or_an_archived_unit_between_rows_keeps_what_was_written() {
    for interruption in [
        Interruption::Stop,
        Interruption::Revoke,
        Interruption::Archive,
    ] {
        let world = World::new().await;
        let id = world.committing(1, &HELD_SECOND).await;
        let (blocker, pid) = world.hold(world.ada).await;

        let interrupt = async {
            testing::until_waiters_on(&world.pool, pid, 1).await;
            match interruption {
                Interruption::Stop => world.stop(id).await,
                Interruption::Revoke => {
                    testing::system_execute(
                        &world.pool,
                        &format!(
                            "UPDATE users SET org_role = 'member' WHERE id = '{}'",
                            world.owner.as_uuid()
                        ),
                    )
                    .await;
                }
                Interruption::Archive => {
                    testing::system_execute(
                        &world.pool,
                        &format!(
                            "UPDATE business_units SET archived_at = now() WHERE id = '{}'",
                            world.unit.as_uuid()
                        ),
                    )
                    .await;
                }
            }
            blocker.commit().await.unwrap();
        };
        tokio::join!(world.run(id), interrupt);

        let ended = if interruption == Interruption::Stop {
            BatchStatus::Cancelled
        } else {
            BatchStatus::Failed
        };
        assert_eq!(world.status(id).await, ended);
        assert_eq!(world.outcomes(id).await, ["created", "pending"]);
        assert_eq!(world.count("candidates WHERE phone IS NOT NULL").await, 0);
        assert_eq!(world.count("candidates").await, 2);
        world.assert_purged(id).await;
        if interruption != Interruption::Stop {
            assert_eq!(
                world
                    .text(&format!(
                        "SELECT failure_code FROM import_batches WHERE id = '{}'",
                        id.as_uuid()
                    ))
                    .await,
                "permission_revoked"
            );
        }

        // Spec §10: the same file again plans only the rows without an outcome.
        if interruption == Interruption::Stop {
            let again = world.previewed(1, &HELD_SECOND).await;
            let mut tx = testing::tenant_tx(&world.pool, world.org).await;
            let planned: Vec<RowAction> =
                store::rows(&mut tx, world.unit, again, RowFilter::default(), 0, 10)
                    .await
                    .unwrap()
                    .into_iter()
                    .map(|row| row.preview_action)
                    .collect();
            assert_eq!(planned, [RowAction::Skip, RowAction::Merge]);
        }
    }
}

/// S2.5: a run that ends between two rows, then a new delivery.
#[tokio::test]
async fn a_new_delivery_writes_only_the_rows_left() {
    let mut world = World::new().await;
    world.settings.lock_timeout = Duration::from_millis(500);
    let id = world.committing(1, &HELD_SECOND).await;
    let (blocker, _) = world.hold(world.ada).await;

    commit::run(&world.pool, &world.settings, world.job(id))
        .await
        .unwrap_err();
    assert_eq!(world.outcomes(id).await, ["created", "pending"]);
    blocker.commit().await.unwrap();
    world.run(id).await;

    assert_eq!(world.outcomes(id).await, ["created", "merged"]);
    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    let batch = store::get(&mut tx, world.unit, id).await.unwrap().unwrap();
    let summary = batch.summary.commit.unwrap();
    assert_eq!(
        (batch.processed_rows, summary.created, summary.merged),
        (2, 1, 1)
    );
    assert_eq!(world.count("candidates").await, 2);
}
