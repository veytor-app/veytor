//! Row validation and normalization (migration importer spec §6.3), with the normalizers of
//! [`crate::candidates::identity`] and no other.

use super::model::{RowError, RowValues};
use super::plan::PlanRules;
use super::reader::Cell;

/// One record of the file.
#[derive(Clone, Copy)]
pub struct RowInput<'a> {
    /// The line the preview and the commit name the row by (spec §5.2).
    pub line: u64,
    pub cells: &'a [Cell],
    pub cell_count_mismatch: bool,
}

/// A validated row, ready to plan.
#[derive(Clone)]
pub struct CheckedRow {
    pub line: u64,
    /// The normalized values; a value with an error is left out.
    pub values: RowValues,
    /// The errors that refuse the row before its retention is read (§6.4 rule 2).
    pub errors: Vec<RowError>,
    /// The `job.*` and `stage.*` errors (§6.4 rule 4).
    pub destination_errors: Vec<RowError>,
    /// Whether the row itself named a locale: only then can it differ from a stored one.
    pub locale_given: bool,
}

pub fn validate_row(input: RowInput<'_>, rules: &PlanRules<'_>) -> CheckedRow {
    let _ = (input, rules);
    todo!()
}
