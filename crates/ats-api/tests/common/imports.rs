//! An import batch in `previewed`, as the dry run leaves it, from rows of text cells.

use std::collections::BTreeMap;

use ats_core::ids::{BusinessUnitId, ImportBatchId, OrganizationId, UserId};
use ats_core::imports::model::{Mapping, RowPlan};
use ats_core::imports::reader::{Cell, Delimiter, Encoding, Format};
use ats_core::imports::{CheckedRow, RowInput, load_unit_rules, plan, summarize, validate_row};
use ats_core::repo::imports as store;
use ats_core::testing;
use jiff::Timestamp;
use sqlx::PgPool;

pub struct Preview<'a> {
    pub org: OrganizationId,
    pub unit: BusinessUnitId,
    pub by: UserId,
    pub at: Timestamp,
    pub mapping: &'a Mapping,
    /// Tells two files of a unit apart.
    pub file: u8,
}

/// Stores the batch and its plan at preview revision 1, and returns both.
pub async fn previewed(
    pool: &PgPool,
    input: Preview<'_>,
    rows: &[Vec<String>],
) -> (ImportBatchId, Vec<RowPlan>) {
    let Preview {
        org,
        unit,
        by,
        at,
        mapping,
        file,
    } = input;
    let id = ImportBatchId::new();
    let mut tx = testing::tenant_tx(pool, org).await;
    let key = format!("orgs/{}/imports/{id}", org.as_uuid());
    let batch = store::NewBatch {
        id,
        business_unit_id: unit,
        object_key: &key,
        size_bytes: 10,
        file_digest: &[file; 32],
        created_by: by,
        created_at: at,
        expires_at: at + jiff::SignedDuration::from_hours(14 * 24),
    };
    store::insert(&mut tx, &batch).await.unwrap();
    let found = store::Inspection {
        format: Format::Csv,
        encoding: Some(Encoding::Utf8),
        delimiter: Some(Delimiter::Semicolon),
        row_count: rows.len() as u64,
        columns: &[],
        suggested_mapping: &BTreeMap::new(),
    };
    store::save_inspection(&mut tx, unit, id, 0, &found, at)
        .await
        .unwrap();
    store::save_mapping(&mut tx, unit, id, 0, mapping, &[2; 32], false, at)
        .await
        .unwrap();
    let unit_rules = load_unit_rules(&mut tx, unit, mapping, false)
        .await
        .unwrap()
        .unwrap();
    let digests = testing::digest_keys();
    let digest = |kind: &str, value: &str| digests.tax_id_digest(org, kind, value);
    let rules = unit_rules.plan_rules(mapping, at, &digest);
    let checked: Vec<CheckedRow> = rows
        .iter()
        .enumerate()
        .map(|(index, values)| {
            let cells: Vec<Cell> = values
                .iter()
                .map(|value| {
                    if value.is_empty() {
                        Cell::Empty
                    } else {
                        Cell::Text(value.clone())
                    }
                })
                .collect();
            let input = RowInput {
                line: index as u64 + 2,
                cells: &cells,
                cell_count_mismatch: false,
            };
            validate_row(input, &rules)
        })
        .collect();
    let existing = store::load_existing(&mut tx, unit, id, &[file; 32], &[2; 32], &checked)
        .await
        .unwrap();
    let planned = plan(&checked, &existing, &rules);
    let summary = summarize(&planned, &existing, &rules);
    assert!(
        store::publish_preview(&mut tx, unit, id, 1, &planned, &summary, at)
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
    (id, planned)
}
