//! The rules and rows that the tests of the mapping, the validation and the planner share.

use jiff::Timestamp;
use jiff::tz::TimeZone;

use super::mapping::{JobTarget, StageTarget};
use super::model::Mapping;
use super::plan::PlanRules;
use super::reader::Cell;
use super::row::{CheckedRow, RowInput, validate_row};
use super::suggest::Target;
use crate::candidates::identity::Digest;
use crate::country_packs::CountryCode;
use crate::ids::{JobId, PipelineStageId};

pub(crate) const COLUMNS: [Target; 10] = [
    Target::FullName,
    Target::Email,
    Target::Phone,
    Target::TaxId,
    Target::LinkedinUrl,
    Target::CountryCode,
    Target::Locale,
    Target::LastActivityOn,
    Target::Job,
    Target::Stage,
];

pub(crate) fn digest(kind: &str, value: &str) -> Digest {
    let mut bytes = [0; 32];
    for (index, byte) in kind.bytes().chain(value.bytes()).enumerate() {
        bytes[index % 32] ^= byte;
    }
    Digest::from_bytes(&bytes).unwrap()
}

pub(crate) fn country(code: &str) -> CountryCode {
    CountryCode::parse(code).unwrap()
}

pub(crate) fn stage(active: bool, archived: bool) -> StageTarget {
    StageTarget {
        id: PipelineStageId::new(),
        active,
        archived,
    }
}

pub(crate) fn job(open: bool) -> JobTarget {
    JobTarget {
        id: JobId::new(),
        open,
        stages: vec![stage(true, false), stage(true, false), stage(false, false)],
    }
}

/// Every column of [`COLUMNS`] in order.
pub(crate) fn mapping() -> Mapping {
    Mapping {
        fields: COLUMNS.into_iter().zip(0..).collect(),
        ..Mapping::default()
    }
}

pub(crate) struct Setup {
    pub mapping: Mapping,
    pub jobs: Vec<JobTarget>,
    pub unit_country: CountryCode,
    pub now: Timestamp,
    pub time_zone: TimeZone,
    pub unit_retention_days: Option<u32>,
    pub code_channel: bool,
}

impl Setup {
    pub(crate) fn new() -> Self {
        let engineer = job(true);
        let mut mapping = mapping();
        mapping
            .values
            .job
            .insert("Engineer".into(), Some(engineer.id));
        mapping.values.stage.insert(
            engineer.id,
            [
                ("Applied".into(), engineer.stages[0].id),
                ("Interview".into(), engineer.stages[1].id),
            ]
            .into(),
        );
        Self {
            mapping,
            jobs: vec![engineer],
            unit_country: country("BR"),
            now: "2027-01-10T12:00:00Z".parse().unwrap(),
            time_zone: TimeZone::UTC,
            unit_retention_days: Some(365),
            code_channel: false,
        }
    }

    pub(crate) fn rules(&self) -> PlanRules<'_> {
        PlanRules {
            mapping: &self.mapping,
            unit_country: self.unit_country,
            unit_retention_days: self.unit_retention_days,
            time_zone: self.time_zone.clone(),
            now: self.now,
            jobs: &self.jobs,
            code_channel: self.code_channel,
            tax_id_digest: &digest,
        }
    }

    /// Validates a row that gives `values` and leaves every other column empty.
    pub(crate) fn row(&self, line: u64, values: &[(Target, &str)]) -> CheckedRow {
        let cells: Vec<Cell> = COLUMNS
            .iter()
            .map(|column| {
                values
                    .iter()
                    .find(|(target, _)| target == column)
                    .map_or(Cell::Empty, |(_, value)| Cell::Text((*value).to_owned()))
            })
            .collect();
        let input = RowInput {
            line,
            cells: &cells,
            cell_count_mismatch: false,
        };
        validate_row(input, &self.rules())
    }
}
