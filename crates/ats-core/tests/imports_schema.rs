//! The importer's tables (migration importer spec §5, §7.8, §7.9, ADR 0024 A1): the races of a
//! status change and of a commit, the one way a batch ends, and the erasure and export of the
//! rows, in both orders against a row of the commit.

use std::collections::BTreeMap;

use ats_core::auth::OrgRole;
use ats_core::db;
use ats_core::ids::{
    BusinessUnitId, CandidateId, ImportBatchId, ImportRowId, OrganizationId, UserId,
};
use ats_core::imports::finish;
use ats_core::imports::model::{
    BatchStatus, CommittedAction, KeyConflict, KeyName, Mapping, PreviewSummary, RowAction,
    RowError, RowErrorCode, RowOutcome, RowPlan, RowTaxId, RowValues,
};
use ats_core::imports::reader::Delimiter;
use ats_core::portal::PortalAccess;
use ats_core::privacy::ExportAudience;
use ats_core::privacy::erasure::{Erasure, Requester};
use ats_core::privacy::registry::{CandidateRef, PROVIDERS};
use ats_core::repo::imports::{self, CommitStart, RowFilter};
use ats_core::testing::{self, TestDatabase};
use jiff::Timestamp;
use sqlx::PgPool;

struct World {
    _database: TestDatabase,
    pool: PgPool,
    org: OrganizationId,
    unit: BusinessUnitId,
    user: UserId,
    candidate: CandidateId,
    now: Timestamp,
}

impl World {
    async fn new() -> Self {
        let database = TestDatabase::create().await;
        let pool = db::connect(&database.settings()).await.unwrap();
        db::migrate(&pool).await.unwrap();
        let (org, _) = testing::create_organization(&pool, "importer").await;
        // A unit in DE, without a legal hold, so an erasure runs at once.
        let unit = testing::create_business_unit(&pool, org, "EU unit").await;
        let user =
            testing::insert_user(&pool, org, "owner@importer.example", OrgRole::Owner, None).await;
        let now: Timestamp = "2026-03-01T09:00:00Z".parse().unwrap();
        let candidate = testing::insert_candidate(
            &pool,
            org,
            unit,
            user,
            "Ada Example",
            "ada@example.test",
            now,
        )
        .await;
        Self {
            _database: database,
            pool,
            org,
            unit,
            user,
            candidate,
            now,
        }
    }

    /// A batch in `validating` at mapping revision 1.
    async fn validating(&self) -> ImportBatchId {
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
                file_digest: &[1; 32],
                created_by: self.user,
                created_at: self.now,
                expires_at: self.now + jiff::SignedDuration::from_hours(14 * 24),
            },
        )
        .await
        .unwrap();
        let found = imports::Inspection {
            format: ats_core::imports::reader::Format::Csv,
            encoding: Some(ats_core::imports::reader::Encoding::Utf8),
            delimiter: Some(Delimiter::Semicolon),
            row_count: 2,
            columns: &[],
            suggested_mapping: &BTreeMap::new(),
        };
        assert!(
            imports::save_inspection(&mut tx, self.unit, id, 0, &found, self.now)
                .await
                .unwrap()
        );
        assert!(
            imports::save_mapping(
                &mut tx,
                self.unit,
                id,
                0,
                &Mapping::default(),
                &[2; 32],
                false,
                self.now
            )
            .await
            .unwrap()
        );
        tx.commit().await.unwrap();
        id
    }

    fn plan(&self) -> Vec<RowPlan> {
        let row = |line, action, target| RowPlan {
            line,
            values: RowValues {
                full_name: Some(format!("Row {line}")),
                tax_id: Some(RowTaxId {
                    kind: "cpf".into(),
                    digest: "abcd".into(),
                }),
                ..RowValues::default()
            },
            action,
            skip_reason: None,
            errors: Vec::new(),
            warnings: Vec::new(),
            matched_on: Vec::new(),
            target_candidate_id: target,
            target_line: None,
        };
        vec![
            row(2, RowAction::Merge, Some(self.candidate)),
            row(3, RowAction::Create, None),
        ]
    }

    async fn publish(&self, id: ImportBatchId) -> bool {
        self.publish_plan(id, &self.plan()).await
    }

    async fn publish_plan(&self, id: ImportBatchId, plan: &[RowPlan]) -> bool {
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        let published = imports::publish_preview(
            &mut tx,
            self.unit,
            id,
            1,
            plan,
            &PreviewSummary::default(),
            self.now,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        published
    }

    async fn committing(&self) -> ImportBatchId {
        let id = self.validating().await;
        assert!(self.publish(id).await);
        assert_eq!(self.start(id).await, CommitStart::Started);
        id
    }

    async fn start(&self, id: ImportBatchId) -> CommitStart {
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        let started = imports::start_commit(&mut tx, self.unit, id, 1, self.user, 1, self.now)
            .await
            .unwrap();
        if started == CommitStart::Started {
            tx.commit().await.unwrap();
        }
        started
    }

    async fn row_ids(&self, id: ImportBatchId) -> Vec<ImportRowId> {
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        let rows = imports::rows(&mut tx, self.unit, id, RowFilter::default(), 0, 10)
            .await
            .unwrap();
        rows.iter().map(|row| row.id).collect()
    }

    /// A second candidate of the unit, whom no row targets.
    async fn holder(&self) -> CandidateId {
        testing::insert_candidate(
            &self.pool,
            self.org,
            self.unit,
            self.user,
            "Bob Example",
            "bob@example.test",
            self.now,
        )
        .await
    }

    fn reference(&self) -> CandidateRef {
        self.reference_to(self.candidate)
    }

    fn reference_to(&self, candidate_id: CandidateId) -> CandidateRef {
        CandidateRef {
            business_unit_id: self.unit,
            candidate_id,
            at: self.now,
        }
    }

    /// The write of one row as the commit worker orders it: the candidate, then the batch, then
    /// the claim. `false` when the batch no longer commits.
    async fn import_row(&self, batch: ImportBatchId, row: ImportRowId) -> bool {
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        ats_core::repo::candidates::get_for_update(&mut tx, self.unit, self.candidate)
            .await
            .unwrap();
        let locked = imports::lock(&mut tx, self.unit, batch)
            .await
            .unwrap()
            .unwrap();
        if locked.status != BatchStatus::Committing {
            return false;
        }
        let outcome = RowOutcome {
            action: CommittedAction::Merged,
            errors: Vec::new(),
            warnings: Vec::new(),
            candidate_id: Some(self.candidate),
            application_id: None,
            applications_added: 1,
            keys_added: 2,
        };
        let claimed = imports::record_outcome(&mut tx, self.unit, batch, row, &outcome)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        claimed
    }

    async fn erase(&self) {
        self.erase_candidate(self.candidate).await;
    }

    async fn erase_candidate(&self, candidate: CandidateId) {
        let erasure = Erasure::new(self.pool.clone(), testing::digest_keys());
        let mut tx = testing::tenant_tx(&self.pool, self.org).await;
        erasure
            .erase(
                &mut tx,
                &self.reference_to(candidate),
                Requester::Staff(self.user),
                None,
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }

    async fn text(&self, sql: &str) -> String {
        testing::system_scalar(&self.pool, sql).await.unwrap()
    }

    /// Nothing of the file is left, and the file is queued for deletion.
    async fn assert_purged(&self) {
        assert_eq!(
            self.text("SELECT count(*)::text FROM import_rows WHERE \"values\" IS NOT NULL",)
                .await,
            "0"
        );
        assert_eq!(
            self.text(
                "SELECT (purged_at IS NOT NULL AND object_key IS NULL AND format IS NULL
                     AND mapping IS NULL AND columns IS NULL)::text FROM import_batches",
            )
            .await,
            "true"
        );
        assert_eq!(
            self.text(
                "SELECT count(*)::text FROM object_deletions WHERE object_key LIKE '%/imports/%'",
            )
            .await,
            "1"
        );
    }
}

#[tokio::test]
async fn two_racing_mapping_writes_leave_one_winner() {
    let world = World::new().await;
    let id = world.validating().await;
    let write = || async {
        let mut tx = testing::tenant_tx(&world.pool, world.org).await;
        let mapping = Mapping::default();
        let won = imports::save_mapping(
            &mut tx, world.unit, id, 1, &mapping, &[3; 32], false, world.now,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        won
    };
    let (first, second) = tokio::join!(write(), write());
    assert_ne!(first, second);
}

#[tokio::test]
async fn a_unit_commits_one_batch_at_a_time() {
    let world = World::new().await;
    world.committing().await;
    let second = world.validating().await;
    assert!(world.publish(second).await);
    assert_eq!(world.start(second).await, CommitStart::InProgress);
}

#[tokio::test]
async fn a_row_is_claimed_once_and_the_end_counts_it_and_deletes_the_content() {
    let world = World::new().await;
    let id = world.committing().await;
    let rows = world.row_ids(id).await;
    assert!(world.import_row(id, rows[0]).await);
    assert!(!world.import_row(id, rows[0]).await);

    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    let batch = imports::get(&mut tx, world.unit, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(batch.processed_rows, 1);
    assert!(
        finish(&mut tx, &batch, BatchStatus::Completed, None, world.now)
            .await
            .unwrap()
    );
    // The copy read before the end no longer matches.
    assert!(
        !finish(&mut tx, &batch, BatchStatus::Failed, None, world.now)
            .await
            .unwrap()
    );
    let ended = imports::get(&mut tx, world.unit, id)
        .await
        .unwrap()
        .unwrap();
    tx.commit().await.unwrap();

    assert_eq!(ended.status, BatchStatus::Completed);
    let counts = ended.summary.commit.unwrap();
    assert_eq!(
        (counts.merged, counts.applications, counts.keys_added),
        (1, 1, 2)
    );
    world.assert_purged().await;
    assert_eq!(
        world
            .text("SELECT count(*)::text FROM audit_logs WHERE action = 'import.finished'")
            .await,
        "1"
    );
}

fn conflict_with(holder: CandidateId) -> Vec<RowError> {
    vec![RowError {
        code: RowErrorCode::KeyHeld,
        field: None,
        conflicts: vec![KeyConflict {
            key: KeyName::Email,
            candidate_id: Some(holder),
            holder_line: None,
        }],
        candidate_id: None,
        holder_line: None,
    }]
}

#[tokio::test]
async fn a_finished_batch_keeps_its_status() {
    let world = World::new().await;
    let id = world.committing().await;
    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    let batch = imports::get(&mut tx, world.unit, id)
        .await
        .unwrap()
        .unwrap();
    assert!(
        finish(&mut tx, &batch, BatchStatus::Completed, None, world.now)
            .await
            .unwrap()
    );
    let ended = imports::get(&mut tx, world.unit, id)
        .await
        .unwrap()
        .unwrap();
    // A fresh copy matches the stored status, and still cannot end the batch again.
    let later = world.now + jiff::SignedDuration::from_hours(1);
    assert!(
        !finish(&mut tx, &ended, BatchStatus::Cancelled, None, later)
            .await
            .unwrap()
    );
    let after = imports::get(&mut tx, world.unit, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(after, ended);
}

#[tokio::test]
async fn an_erasure_of_a_holder_named_by_the_preview_ends_the_batch() {
    let world = World::new().await;
    let holder = world.holder().await;
    let id = world.validating().await;
    let mut plan = world.plan();
    plan[1].action = RowAction::Error;
    plan[1].errors = conflict_with(holder);
    assert!(world.publish_plan(id, &plan).await);
    world.erase_candidate(holder).await;
    assert_eq!(
        world.text("SELECT status FROM import_batches").await,
        "cancelled"
    );
    world.assert_purged().await;
}

#[tokio::test]
async fn an_erasure_of_a_holder_found_at_commit_ends_the_batch() {
    let world = World::new().await;
    let holder = world.holder().await;
    let id = world.committing().await;
    let rows = world.row_ids(id).await;
    let mut tx = testing::tenant_tx(&world.pool, world.org).await;
    imports::lock(&mut tx, world.unit, id).await.unwrap();
    let outcome = RowOutcome {
        action: CommittedAction::Error,
        errors: conflict_with(holder),
        warnings: Vec::new(),
        candidate_id: None,
        application_id: None,
        applications_added: 0,
        keys_added: 0,
    };
    assert!(
        imports::record_outcome(&mut tx, world.unit, id, rows[1], &outcome)
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
    world.erase_candidate(holder).await;
    assert_eq!(
        world.text("SELECT status FROM import_batches").await,
        "cancelled"
    );
    world.assert_purged().await;
    assert_eq!(
        world
            .text("SELECT count(*)::text FROM import_batch_candidates")
            .await,
        "0"
    );
}

#[tokio::test]
async fn an_erasure_after_a_row_ends_the_committing_batch() {
    let world = World::new().await;
    let id = world.committing().await;
    let rows = world.row_ids(id).await;
    assert!(world.import_row(id, rows[0]).await);
    world.erase().await;
    assert!(!world.import_row(id, rows[1]).await);
    assert_eq!(
        world.text("SELECT status FROM import_batches").await,
        "cancelled"
    );
    world.assert_purged().await;
}

#[tokio::test]
async fn an_erasure_and_a_row_of_the_same_candidate_both_end() {
    let world = World::new().await;
    let id = world.committing().await;
    let row = world.row_ids(id).await[0];
    tokio::join!(world.erase(), world.import_row(id, row));
    assert_eq!(
        world.text("SELECT status FROM import_batches").await,
        "cancelled"
    );
    world.assert_purged().await;
}

#[tokio::test]
async fn a_preview_read_before_an_erasure_is_not_published() {
    let world = World::new().await;
    let id = world.validating().await;
    testing::anonymize_candidate(&world.pool, world.candidate, world.now).await;
    assert!(!world.publish(id).await);
    assert_eq!(
        world.text("SELECT count(*)::text FROM import_rows").await,
        "0"
    );
}

#[tokio::test]
async fn an_export_lists_the_joined_rows_without_the_tax_digest() {
    let world = World::new().await;
    let id = world.validating().await;
    assert!(world.publish(id).await);
    let (_, token) = testing::insert_portal_session(
        &world.pool,
        world.org,
        world.unit,
        world.candidate,
        "ada@example.test",
        world.now,
    )
    .await;
    let clock = ats_core::ai::ManualClock::new(world.now);
    let principal = ats_core::portal::sessions::authenticate(
        &world.pool,
        &testing::digest_keys(),
        &token,
        &clock,
    )
    .await
    .unwrap()
    .unwrap();
    let mut tx = principal
        .begin(&world.pool, PortalAccess::Write, &clock)
        .await
        .unwrap()
        .unwrap();
    let provider = PROVIDERS
        .iter()
        .find(|provider| provider.tables().contains(&"import_rows"))
        .unwrap();
    let section = provider
        .export(
            &mut tx,
            &world.reference(),
            &ExportAudience::Candidate(principal),
            &Default::default(),
        )
        .await
        .unwrap();
    let rows = section["import_rows"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["line"], 2);
    assert_eq!(
        rows[0]["values"]["tax_id"],
        serde_json::json!({ "kind": "cpf" })
    );
}

#[tokio::test]
async fn another_organization_neither_reads_nor_references() {
    let world = World::new().await;
    let id = world.validating().await;
    assert!(world.publish(id).await);
    let (other, _) = testing::create_organization(&world.pool, "other-importer").await;
    let mut tx = testing::tenant_tx(&world.pool, other).await;
    assert!(
        imports::get(&mut tx, world.unit, id)
            .await
            .unwrap()
            .is_none()
    );
    let delete = "DELETE FROM import_rows WHERE id <> $1 AND id <> $2";
    let org = world.org.as_uuid();
    assert_eq!(testing::try_execute(&mut tx, delete, org, org).await, Ok(0));
    drop(tx);
    // A row cannot name a candidate that is not of its unit.
    let foreign = "UPDATE import_rows SET target_candidate_id = $1 WHERE id <> $2";
    let other_unit = testing::create_business_unit(&world.pool, world.org, "Other unit").await;
    let (elsewhere, _) = testing::create_organization(&world.pool, "elsewhere-importer").await;
    let elsewhere_unit = testing::create_business_unit(&world.pool, elsewhere, "Unit").await;
    let elsewhere_user = testing::insert_user(
        &world.pool,
        elsewhere,
        "owner@elsewhere.example",
        OrgRole::Owner,
        None,
    )
    .await;
    let mut strangers = vec![uuid::Uuid::new_v4()];
    for (org, unit, user) in [
        (world.org, other_unit, world.user),
        (elsewhere, elsewhere_unit, elsewhere_user),
    ] {
        let candidate = testing::insert_candidate(
            &world.pool,
            org,
            unit,
            user,
            "Grace Example",
            &format!("grace-{}@example.test", unit.as_uuid()),
            world.now,
        )
        .await;
        strangers.push(candidate.as_uuid());
    }
    for stranger in strangers {
        let mut tx = testing::tenant_tx(&world.pool, world.org).await;
        let error = testing::try_execute(&mut tx, foreign, stranger, stranger)
            .await
            .unwrap_err();
        assert!(error.starts_with("23503"), "{error}");
    }
}
