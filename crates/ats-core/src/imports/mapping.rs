//! The rules a mapping must keep before it is saved or previewed, and the defaults it leaves to
//! the unit (migration importer spec §6.2). Pure: the caller loads the unit's jobs.

use super::model::{DateFormat, Mapping, MappingDefaults};
use super::suggest::Target;
use crate::country_packs::{CountryCode, NoticeLocale};
use crate::ids::{JobId, PipelineStageId};

/// A job of the unit that the mapping or a row may name.
#[derive(Debug, Clone)]
pub struct JobTarget {
    pub id: JobId,
    /// Whether the job's status is `open`.
    pub open: bool,
    /// Its stages in pipeline order.
    pub stages: Vec<StageTarget>,
}

#[derive(Debug, Clone, Copy)]
pub struct StageTarget {
    pub id: PipelineStageId,
    /// Whether the category is `active`, not `hired` or `rejected`.
    pub active: bool,
    pub archived: bool,
}

/// What the mapping check reads besides the mapping.
#[derive(Debug, Clone, Copy)]
pub struct MappingContext<'a> {
    pub unit_country: CountryCode,
    /// The number of columns of the file.
    pub column_count: usize,
    /// Every job of the unit that `values` names, in any status.
    pub jobs: &'a [JobTarget],
}

/// One broken rule: its code and the member of the mapping that breaks it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MappingIssue {
    pub code: &'static str,
    pub pointer: String,
}

/// The mapping's defaults, with what it leaves out filled from the unit and its Country Pack.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Defaults {
    pub country: CountryCode,
    pub locale: NoticeLocale,
    pub date_format: DateFormat,
}

/// Every broken rule of `mapping`; empty when it may be saved.
pub fn check_mapping(mapping: &Mapping, context: &MappingContext<'_>) -> Vec<MappingIssue> {
    let _ = (mapping, context);
    todo!()
}

pub fn effective_defaults(defaults: &MappingDefaults, unit_country: CountryCode) -> Defaults {
    let _ = (defaults, unit_country, None::<Target>);
    todo!()
}
