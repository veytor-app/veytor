//! The migration importer (migration importer spec, ADR 0024): the file reader ([`reader`],
//! §6.1), the mapping suggestions ([`suggest`], §6.2), the mapping rules ([`check_mapping`]),
//! the row validation ([`validate_row`], §6.3), the planner ([`plan`], §6.4), the types of a batch and its rows
//! ([`model`]), the one function that ends a batch ([`finish`]) and the candidate data of the
//! rows ([`privacy`], §7.9). The stored rows are read and written by [`crate::repo::imports`].

pub mod commit;
mod end;
pub mod error_csv;
pub mod intake;
pub mod jobs;
mod mapping;
pub mod model;
mod plan;
pub(crate) mod privacy;
pub mod reader;
mod row;
mod rules;
mod suggest;
#[cfg(test)]
mod test_support;
mod values;

pub use end::finish;
pub use mapping::{
    Defaults, JobTarget, MappingContext, MappingIssue, StageTarget, check_mapping,
    effective_defaults,
};
pub use plan::{
    EarlierLine, Existing, ExistingCandidate, PlanRules, last_activity, plan, summarize,
};
pub use row::{CheckedRow, RowInput, validate_row};
pub use rules::{UnitRules, load_unit_rules};
pub use suggest::{Target, suggest};
pub use values::{ColumnValue, ColumnValues, MAX_VALUES, column_values};
