//! The distinct values of a column, which the mapping page maps to jobs and stages (§7.3).

use std::collections::HashMap;
use std::fmt;

use super::reader::{self, Cell, Dialect, ReadError, Record};

/// The most values one answer holds.
pub const MAX_VALUES: usize = 500;

#[derive(Clone, PartialEq, Eq)]
pub struct ColumnValue {
    /// Trimmed.
    pub value: String,
    pub within_value: Option<String>,
    pub rows: u64,
    pub first_line: u64,
}

// The values are file content, so no log shows them.
impl fmt::Debug for ColumnValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ColumnValue").finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnValues {
    /// Most frequent first, then by first line.
    pub items: Vec<ColumnValue>,
    pub truncated: bool,
}

fn text(record: &Record, column: usize) -> Option<&str> {
    match record.cells.get(column) {
        Some(Cell::Text(text)) => Some(text.trim()).filter(|text| !text.is_empty()),
        _ => None,
    }
}

/// The distinct non-empty values of `column`, grouped by the value of `within` when it is named.
pub fn column_values(
    bytes: &[u8],
    dialect: Dialect,
    column: usize,
    within: Option<usize>,
) -> Result<ColumnValues, ReadError> {
    let mut seen: HashMap<(Option<String>, String), (u64, u64)> = HashMap::new();
    reader::read(bytes, dialect, |record| {
        // The cells are shifted, so a value could be one of another column.
        if record.cell_count_mismatch {
            return;
        }
        let Some(value) = text(&record, column) else {
            return;
        };
        let within = match within {
            Some(within) => match text(&record, within) {
                Some(within) => Some(within.to_owned()),
                None => return,
            },
            None => None,
        };
        let entry = seen
            .entry((within, value.to_owned()))
            .or_insert((0, record.line));
        entry.0 += 1;
    })?;
    let mut items: Vec<ColumnValue> = seen
        .into_iter()
        .map(|((within_value, value), (rows, first_line))| ColumnValue {
            value,
            within_value,
            rows,
            first_line,
        })
        .collect();
    items.sort_unstable_by(|a, b| b.rows.cmp(&a.rows).then(a.first_line.cmp(&b.first_line)));
    // Two groups of one row cannot share a first line, so the order is total.
    let truncated = items.len() > MAX_VALUES;
    items.truncate(MAX_VALUES);
    Ok(ColumnValues { items, truncated })
}

#[cfg(test)]
mod tests {
    use super::super::reader::{Overrides, detect};
    use super::*;

    fn values(file: &str, column: usize, within: Option<usize>) -> ColumnValues {
        let dialect = detect(file.as_bytes(), Overrides::default()).unwrap();
        column_values(file.as_bytes(), dialect, column, within).unwrap()
    }

    #[test]
    fn values_are_trimmed_counted_and_most_frequent_first() {
        let found = values("job,stage\nDev,New\n Ops ,New\nOps,\n,Old\n", 0, None);
        let shown: Vec<_> = found
            .items
            .iter()
            .map(|item| (item.value.as_str(), item.rows, item.first_line))
            .collect();
        assert_eq!(shown, [("Ops", 2, 3), ("Dev", 1, 2)]);
        assert!(!found.truncated);
    }

    #[test]
    fn a_row_with_a_wrong_cell_count_adds_no_value() {
        // The rows are one cell short and one cell long, so their cells are shifted.
        let found = values("name,job\nAda,Dev\nOps\nBo,QA,extra\n", 0, None);
        let shown: Vec<_> = found.items.iter().map(|item| item.value.as_str()).collect();
        assert_eq!(shown, ["Ada"]);
    }

    #[test]
    fn values_can_be_grouped_within_another_column() {
        let found = values("job,stage\nDev,New\nOps,New\nOps,New\n,New\n", 1, Some(0));
        let shown: Vec<_> = found
            .items
            .iter()
            .map(|item| (item.within_value.as_deref(), item.value.as_str(), item.rows))
            .collect();
        assert_eq!(shown, [(Some("Ops"), "New", 2), (Some("Dev"), "New", 1)]);
    }

    #[test]
    fn a_long_list_is_cut_and_says_so() {
        let mut file = String::from("job,x\n");
        for n in 0..=MAX_VALUES {
            file.push_str(&format!("j{n},1\n"));
        }
        let found = values(&file, 0, None);
        assert_eq!(found.items.len(), MAX_VALUES);
        assert!(found.truncated);
    }
}
