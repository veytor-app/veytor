//! What the planner reads from the database (migration importer spec §6.4, ADR 0024 A1): the
//! holders of the rows' keys and the lines of earlier imports of the same file.

use std::collections::BTreeMap;

use ats_core::auth::OrgRole;
use ats_core::db;
use ats_core::ids::{
    BusinessUnitId, CandidateId, ImportBatchId, JobId, OrganizationId, PipelineStageId, UserId,
};
use ats_core::imports::model::{
    BatchStatus, CommittedAction, Mapping, PreviewSummary, RowAction, RowError, RowErrorCode,
    RowOutcome, RowPlan, RowTaxId, RowValues,
};
use ats_core::imports::{CheckedRow, EarlierLine, Existing, finish};
use ats_core::privacy::erasure::{Erasure, Requester};
use ats_core::privacy::notice::NoticeStatus;
use ats_core::privacy::registry::CandidateRef;
use ats_core::repo::imports::{self, RowFilter};
use ats_core::testing::{self, TestDatabase};
use jiff::Timestamp;
use sqlx::PgPool;

const FILE: [u8; 32] = [1; 32];
const MAPPING: [u8; 32] = [2; 32];
const LINKEDIN: &str = "https://www.linkedin.com/in/cy-example";

struct World {
    _database: TestDatabase,
    pool: PgPool,
    org: OrganizationId,
    unit: BusinessUnitId,
    user: UserId,
    now: Timestamp,
}

impl World {
    async fn new() -> Self {
        let database = TestDatabase::create().await;
        let pool = db::connect(&database.settings()).await.unwrap();
        db::migrate(&pool).await.unwrap();
        let (org, _) = testing::create_organization(&pool, "importer").await;
        let unit = testing::create_business_unit(&pool, org, "EU unit").await;
        let user =
            testing::insert_user(&pool, org, "owner@importer.example", OrgRole::Owner, None).await;
        Self {
            _database: database,
            pool,
            org,
            unit,
            user,
            now: "2026-03-01T09:00:00Z".parse().unwrap(),
        }
    }

    async fn candidate(&self, unit: BusinessUnitId, name: &str, email: &str) -> CandidateId {
        testing::insert_candidate(&self.pool, self.org, unit, self.user, name, email, self.now)
            .await
    }

    async fn set(&self, candidate: CandidateId, assignments: &str) {
        let sql = format!(
            "UPDATE candidates SET {assignments} WHERE id = '{}'",
            candidate.as_uuid()
        );
        testing::system_execute(&self.pool, &sql).await;
    }

    async fn load(&self, batch: ImportBatchId, rows: &[CheckedRow]) -> Existing {
        self.load_with(batch, &MAPPING, rows).await
    }

    async fn load_with(
        &self,
        batch: ImportBatchId,
        mapping: &[u8],
        rows: &[CheckedRow],
    ) -> Existing {
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        imports::load_existing(&mut tx, self.unit, batch, &FILE, mapping, rows)
            .await
            .unwrap()
    }

    /// A committing batch whose preview has one row for each line.
    async fn committing(&self, lines: &[u64]) -> ImportBatchId {
        let id = ImportBatchId::new();
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        let key = format!("orgs/{}/imports/{id}", self.org.as_uuid());
        imports::insert(
            &mut tx,
            &imports::NewBatch {
                id,
                business_unit_id: self.unit,
                object_key: &key,
                size_bytes: 10,
                file_digest: &FILE,
                created_by: self.user,
                created_at: self.now,
                expires_at: self.now + jiff::SignedDuration::from_hours(14 * 24),
            },
        )
        .await
        .unwrap();
        let found = imports::Inspection {
            format: ats_core::imports::reader::Format::Csv,
            encoding: None,
            delimiter: None,
            row_count: lines.len() as u64,
            columns: &[],
            suggested_mapping: &BTreeMap::new(),
        };
        assert!(
            imports::save_inspection(&mut tx, self.unit, id, 0, &found, self.now)
                .await
                .unwrap()
        );
        let mapping = Mapping::default();
        assert!(
            imports::save_mapping(
                &mut tx, self.unit, id, 0, &mapping, &MAPPING, false, self.now
            )
            .await
            .unwrap()
        );
        let plan: Vec<RowPlan> = lines
            .iter()
            .map(|&line| RowPlan {
                line,
                values: RowValues::default(),
                action: RowAction::Create,
                skip_reason: None,
                errors: Vec::new(),
                warnings: Vec::new(),
                matched_on: Vec::new(),
                target_candidate_id: None,
                target_line: None,
            })
            .collect();
        let summary = PreviewSummary::default();
        assert!(
            imports::publish_preview(&mut tx, self.unit, id, 1, &plan, &summary, self.now)
                .await
                .unwrap()
        );
        imports::start_commit(&mut tx, self.unit, id, 1, self.user, 1, self.now)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        id
    }

    /// Commits `outcomes` to the batch's rows, then stops it.
    async fn stopped(&self, lines: &[u64], outcomes: &[(u64, RowOutcome)]) -> ImportBatchId {
        let id = self.committing(lines).await;
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        let rows = imports::rows(&mut tx, self.unit, id, RowFilter::default(), 0, 100)
            .await
            .unwrap();
        for (line, outcome) in outcomes {
            let row = rows.iter().find(|row| row.line == *line).unwrap();
            assert!(
                imports::record_outcome(&mut tx, self.unit, id, row, outcome)
                    .await
                    .unwrap()
            );
        }
        let batch = imports::get(&mut tx, self.unit, id).await.unwrap().unwrap();
        assert!(
            finish(&mut tx, &batch, BatchStatus::Cancelled, None, self.now)
                .await
                .unwrap()
        );
        tx.commit().await.unwrap();
        id
    }
}

fn row(line: u64, values: RowValues) -> CheckedRow {
    CheckedRow {
        line,
        values,
        errors: Vec::new(),
        destination_errors: Vec::new(),
        locale_given: false,
    }
}

fn email(line: u64, address: &str) -> CheckedRow {
    row(
        line,
        RowValues {
            email: Some(address.to_owned()),
            ..RowValues::default()
        },
    )
}

fn ids(existing: &Existing) -> Vec<CandidateId> {
    let mut ids: Vec<CandidateId> = existing.candidates.iter().map(|c| c.id).collect();
    ids.sort_unstable();
    ids
}

fn sorted(mut ids: Vec<CandidateId>) -> Vec<CandidateId> {
    ids.sort_unstable();
    ids
}

fn outcome(action: CommittedAction, errors: Vec<RowError>) -> RowOutcome {
    RowOutcome {
        action,
        errors,
        warnings: Vec::new(),
        candidate_id: None,
        application_id: None,
        applications_added: 0,
        keys_added: 0,
    }
}

fn phone_refusal(candidate_id: Option<CandidateId>, holder_line: Option<u64>) -> RowOutcome {
    outcome(
        CommittedAction::Error,
        vec![RowError {
            code: RowErrorCode::PhoneMatchUnconfirmed,
            field: None,
            conflicts: Vec::new(),
            candidate_id,
            holder_line,
        }],
    )
}

#[tokio::test]
async fn each_key_finds_its_holder_with_every_field() {
    let world = World::new().await;
    let by_email = world
        .candidate(world.unit, "Ada Example", "ada@example.test")
        .await;
    let by_phone = world
        .candidate(world.unit, "Bob Example", "bob@example.test")
        .await;
    let by_linkedin = world
        .candidate(world.unit, "Cy Example", "cy@example.test")
        .await;
    let by_tax_id = world
        .candidate(world.unit, "Di Example", "di@example.test")
        .await;
    world
        .candidate(world.unit, "No One", "other@example.test")
        .await;
    let zeros = "00".repeat(32);
    world
        .set(
            by_phone,
            &format!("phone = '+4915112345678', phone_digest = decode('{zeros}', 'hex')"),
        )
        .await;
    world
        .set(by_linkedin, &format!("linkedin_url = '{LINKEDIN}'"))
        .await;
    let digest = "ab".repeat(32);
    world
        .set(
            by_tax_id,
            &format!(
                "tax_id_kind = 'cpf', tax_id_digest = decode('{digest}', 'hex'),
                 country_code = 'BR', locale = 'pt-BR', privacy_notice_status = 'undelivered'"
            ),
        )
        .await;
    let tax_id = RowTaxId {
        kind: "cpf".to_owned(),
        digest,
    };
    let rows = [
        email(2, "ada@example.test"),
        row(
            3,
            RowValues {
                phone: Some("+4915112345678".to_owned()),
                ..RowValues::default()
            },
        ),
        row(
            4,
            RowValues {
                linkedin_url: Some(LINKEDIN.to_owned()),
                ..RowValues::default()
            },
        ),
        row(
            5,
            RowValues {
                tax_id: Some(tax_id.clone()),
                ..RowValues::default()
            },
        ),
    ];

    let existing = world.load(ImportBatchId::new(), &rows).await;

    assert_eq!(
        ids(&existing),
        sorted(vec![by_email, by_phone, by_linkedin, by_tax_id])
    );
    let find = |id| existing.candidates.iter().find(|c| c.id == id).unwrap();
    let ada = find(by_email);
    assert_eq!(ada.full_name, "Ada Example");
    assert_eq!(ada.email.as_deref(), Some("ada@example.test"));
    assert!(ada.phone.is_none() && ada.linkedin_url.is_none() && ada.tax_id.is_none());
    assert!(ada.applications.is_empty());
    assert_eq!(find(by_phone).phone.as_deref(), Some("+4915112345678"));
    assert_eq!(find(by_linkedin).linkedin_url.as_deref(), Some(LINKEDIN));
    let di = find(by_tax_id);
    assert!(di.tax_id.as_ref() == Some(&tax_id));
    assert_eq!(di.country.map(|c| c.as_str()), Some("BR"));
    assert_eq!(di.locale.as_str(), "pt-BR");
    assert_eq!(di.notice, Some(NoticeStatus::Undelivered));
    assert_eq!(di.deferred_notice_due_at, None);
    assert!(existing.applied.is_empty());
}

#[tokio::test]
async fn a_candidate_found_by_two_keys_comes_once_and_only_live_ones_of_the_unit() {
    let world = World::new().await;
    let ada = world
        .candidate(world.unit, "Ada Example", "ada@example.test")
        .await;
    world
        .set(ada, &format!("linkedin_url = '{LINKEDIN}'"))
        .await;
    let other_unit = testing::create_business_unit(&world.pool, world.org, "Other").await;
    world
        .candidate(other_unit, "Bob Example", "bob@example.test")
        .await;
    let gone = world
        .candidate(world.unit, "Cy Example", "cy@example.test")
        .await;
    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    let reference = CandidateRef {
        business_unit_id: world.unit,
        candidate_id: gone,
        at: world.now,
    };
    Erasure::new(world.pool.clone(), testing::digest_keys())
        .erase(&mut tx, &reference, Requester::Staff(world.user), None)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let mut first = email(2, "ada@example.test");
    first.values.linkedin_url = Some(LINKEDIN.to_owned());
    let rows = [
        first,
        email(3, "ada@example.test"),
        email(4, "bob@example.test"),
        email(5, "cy@example.test"),
    ];

    let existing = world.load(ImportBatchId::new(), &rows).await;

    assert_eq!(ids(&existing), [ada]);
}

#[tokio::test]
async fn applications_to_the_jobs_of_the_rows_carry_their_current_stage() {
    let world = World::new().await;
    let ada = world
        .candidate(world.unit, "Ada Example", "ada@example.test")
        .await;
    let applied = testing::pipeline::insert_application(
        &world.pool,
        world.org,
        world.unit,
        ada,
        world.user,
        world.now,
    )
    .await;
    let job = JobId::from_uuid(applied.job_id);
    let moved = format!(
        "UPDATE applications SET current_stage_id = '{}' WHERE id = '{}'",
        applied.interview_stage_id, applied.application_id
    );
    testing::system_execute(&world.pool, &moved).await;
    let mut with_job = email(2, "ada@example.test");
    with_job.values.job_id = Some(job);

    let existing = world.load(ImportBatchId::new(), &[with_job]).await;

    let stage = PipelineStageId::from_uuid(applied.interview_stage_id);
    assert_eq!(
        existing.candidates[0].applications,
        BTreeMap::from([(job, stage)])
    );
}

#[tokio::test]
async fn earlier_lines_come_from_other_batches_of_the_same_file_and_mapping() {
    let world = World::new().await;
    let holder = world
        .candidate(world.unit, "Ada Example", "ada@example.test")
        .await;
    let refused = || vec![phone_refusal(Some(holder), None)];
    // Lines 2 to 6: created, refused for the phone, another error, not reached, and not asked.
    world
        .stopped(
            &[2, 3, 4, 5, 6],
            &[
                (2, outcome(CommittedAction::Created, Vec::new())),
                (3, refused().remove(0)),
                (
                    4,
                    outcome(
                        CommittedAction::Error,
                        vec![RowError {
                            code: RowErrorCode::CellCount,
                            field: None,
                            conflicts: Vec::new(),
                            candidate_id: None,
                            holder_line: None,
                        }],
                    ),
                ),
                (6, outcome(CommittedAction::Skipped, Vec::new())),
            ],
        )
        .await;
    // A later batch refuses line 2, which stays applied, and line 7 for a holder in the file.
    world
        .stopped(
            &[2, 7],
            &[(2, refused().remove(0)), (7, phone_refusal(None, Some(2)))],
        )
        .await;
    let current = world
        .stopped(&[8], &[(8, outcome(CommittedAction::Merged, Vec::new()))])
        .await;
    let rows: Vec<CheckedRow> = [2, 3, 4, 5, 7, 8]
        .into_iter()
        .map(|line| row(line, RowValues::default()))
        .collect();

    let existing = world.load(current, &rows).await;

    assert_eq!(
        existing.applied,
        BTreeMap::from([
            (2, EarlierLine::Applied),
            (
                3,
                EarlierLine::PhoneUnconfirmed {
                    candidate_id: Some(holder),
                    holder_line: None,
                }
            ),
            (
                7,
                EarlierLine::PhoneUnconfirmed {
                    candidate_id: None,
                    holder_line: Some(2),
                }
            ),
        ])
    );
    let other_mapping = world.load_with(current, &[9; 32], &rows).await;
    assert!(other_mapping.applied.is_empty());
}

#[tokio::test]
async fn an_applied_line_of_another_unit_is_not_an_earlier_line() {
    let mut world = World::new().await;
    let unit = world.unit;
    let other = testing::create_business_unit(&world.pool, world.org, "Other unit").await;
    let applied = [(2, outcome(CommittedAction::Created, Vec::new()))];
    world.unit = other;
    world.stopped(&[2], &applied).await;
    let rows = [row(2, RowValues::default())];
    // The same file and mapping digests find the line in the unit that applied it.
    let there = world.committing(&[2]).await;
    assert_eq!(world.load(there, &rows).await.applied.len(), 1);

    world.unit = unit;
    let here = world.committing(&[2]).await;
    assert!(world.load(here, &rows).await.applied.is_empty());
}

#[tokio::test]
async fn another_organization_finds_no_candidate_and_no_applied_line() {
    let world = World::new().await;
    world
        .candidate(world.unit, "Ada Example", "ada@example.test")
        .await;
    world
        .stopped(&[2], &[(2, outcome(CommittedAction::Created, Vec::new()))])
        .await;
    let current = world.committing(&[2]).await;
    let rows = [email(2, "ada@example.test")];
    let existing = world.load(current, &rows).await;
    assert_eq!((existing.candidates.len(), existing.applied.len()), (1, 1));

    let (other, _) = testing::create_organization(&world.pool, "other").await;
    let other_unit = testing::create_business_unit(&world.pool, other, "Other").await;
    for unit in [other_unit, world.unit] {
        let mut tx = testing::tenant_tx(&world.pool, other).await;
        let existing = imports::load_existing(&mut tx, unit, current, &FILE, &MAPPING, &rows)
            .await
            .unwrap();
        assert!(existing.candidates.is_empty());
        assert!(existing.applied.is_empty());
    }
}

#[tokio::test]
async fn keys_beyond_one_chunk_are_all_looked_up() {
    let world = World::new().await;
    let first = world
        .candidate(world.unit, "Ada Example", "p0@example.test")
        .await;
    let last = world
        .candidate(world.unit, "Bob Example", "p2499@example.test")
        .await;
    let rows: Vec<CheckedRow> = (0..2500)
        .map(|n| email(n + 2, &format!("p{n}@example.test")))
        .collect();

    let existing = world.load(ImportBatchId::new(), &rows).await;

    assert_eq!(ids(&existing), sorted(vec![first, last]));
}

/// ATS-023 §7.4: a deferred notice keeps its deadline in the preview, before delivery and
/// after the backstop found no address.
#[tokio::test]
async fn a_deferred_outreach_notice_keeps_its_deadline_before_and_after_the_backstop() {
    use ats_core::{
        privacy::notice::{NoticeOutcome, NoticeState},
        repo::{
            candidates::CreatedBy,
            outreach::{self, Facts, ProfileWrite},
            privacy_notice,
        },
    };
    let world = World::new().await;
    let ada = world
        .candidate(world.unit, "Ada Example", "ada@example.test")
        .await;
    let due = ats_core::outreach::notice_deadline(world.now);
    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    outreach::save_profile(
        &mut tx,
        world.unit,
        ada,
        ProfileWrite {
            facts: &Facts::default(),
            basis: None,
            due_at: Some(due),
            by: CreatedBy::User(world.user),
            at: world.now,
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    for (status, outcome) in [
        (NoticeStatus::Pending, None),
        (NoticeStatus::Undelivered, Some(NoticeOutcome::NoAddress)),
    ] {
        let mut tx = testing::tenant_tx(&world.pool, world.org).await;
        privacy_notice::put(
            &mut tx,
            world.unit,
            ada,
            &NoticeState {
                status: Some(status),
                outcome,
                due_at: Some(due),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();

        let existing = world
            .load(ImportBatchId::new(), &[email(2, "ada@example.test")])
            .await;

        assert_eq!(existing.candidates[0].notice, Some(status));
        assert_eq!(existing.candidates[0].deferred_notice_due_at, Some(due));
    }
}
