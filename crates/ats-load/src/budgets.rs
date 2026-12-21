//! The budgets file of a scenario: the p95 the run fails on, per operation.

use std::collections::BTreeMap;

use serde::Deserialize;

/// `scenarios/<name>/budgets.json`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Budgets {
    pub scenario: String,
    /// The most `Heap Fetches` the count of the board may need, as a percentage of the rows it
    /// counted (spec §7.9).
    pub max_heap_fetch_percent: u32,
    /// Server-side p95 in milliseconds, keyed by operation name.
    pub p95_ms: BTreeMap<String, u64>,
}

impl Budgets {
    pub fn parse(json: &str) -> Result<Self, String> {
        serde_json::from_str(json).map_err(|error| format!("the budgets file is invalid: {error}"))
    }

    /// The budget of `operation`, in microseconds.
    pub fn p95_micros(&self, operation: &str) -> Option<u64> {
        self.p95_ms.get(operation).map(|ms| ms * 1_000)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pipeline_board_budgets_are_the_ones_of_the_spec() {
        let budgets = Budgets::parse(crate::scenario::pipeline_board::BUDGETS_JSON).unwrap();
        assert_eq!(budgets.scenario, "pipeline-board");
        assert_eq!(budgets.max_heap_fetch_percent, 5);
        let by_name = |name| budgets.p95_ms[name];
        assert_eq!(by_name("board_load"), 150);
        assert_eq!(by_name("column_page"), 50);
        assert_eq!(by_name("single_move"), 75);
        assert_eq!(by_name("bulk_move"), 500);
        assert_eq!(by_name("filtered_board"), 300);
        assert_eq!(by_name("filtered_column"), 200);
        assert_eq!(by_name("live_delivery"), 1000);
        assert_eq!(budgets.p95_micros("bulk_move"), Some(500_000));
        assert_eq!(budgets.p95_micros("unknown"), None);
    }

    #[test]
    fn an_unknown_key_is_refused() {
        assert!(
            Budgets::parse(
                r#"{"scenario":"x","max_heap_fetch_percent":5,"p95_ms":{},"p99_ms":{}}"#
            )
            .is_err()
        );
    }
}
