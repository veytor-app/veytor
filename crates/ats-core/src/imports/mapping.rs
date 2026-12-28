//! The rules a mapping must keep before it is saved or previewed, and the defaults it leaves to
//! the unit (migration importer spec §6.2). Pure: the caller loads the unit's jobs.

use std::collections::BTreeSet;

use super::model::{DateFormat, Mapping, MappingCode, MappingDefaults, RowErrorCode};
use super::suggest::Target;
use crate::country_packs::{
    CountryCode, CountryPackRegistry, NoticeLocale, TaxIdKind, TaxIdSubject,
};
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
    let mut issues = Vec::new();
    check_columns(mapping, context.column_count, &mut issues);
    check_targets(mapping, context.unit_country, &mut issues);
    check_defaults(&mapping.defaults, &mut issues);
    check_values(mapping, context.jobs, &mut issues);
    issues
}

fn issue(issues: &mut Vec<MappingIssue>, code: &'static str, pointer: impl Into<String>) {
    let issue = MappingIssue {
        code,
        pointer: pointer.into(),
    };
    if !issues.contains(&issue) {
        issues.push(issue);
    }
}

fn check_columns(mapping: &Mapping, column_count: usize, issues: &mut Vec<MappingIssue>) {
    let mut used = BTreeSet::new();
    for (target, column) in &mapping.fields {
        let pointer = format!("/fields/{}", target.as_str());
        if usize::try_from(*column).map_or(true, |column| column >= column_count) {
            issue(issues, MappingCode::UnknownColumn.as_str(), pointer);
        } else if !used.insert(*column) {
            issue(issues, MappingCode::ColumnReused.as_str(), pointer);
        }
    }
}

fn check_targets(mapping: &Mapping, unit_country: CountryCode, issues: &mut Vec<MappingIssue>) {
    let mapped = |target| mapping.fields.contains_key(&target);
    let mut broken = |code: MappingCode| issue(issues, code.as_str(), "/fields");
    if ![
        Target::Email,
        Target::Phone,
        Target::TaxId,
        Target::LinkedinUrl,
    ]
    .into_iter()
    .any(mapped)
    {
        broken(MappingCode::IdentityKeyRequired);
    }
    let parts = mapped(Target::FirstName) || mapped(Target::LastName);
    match (mapped(Target::FullName), parts) {
        (false, false) => broken(MappingCode::NameRequired),
        (true, true) => broken(MappingCode::NameConflict),
        _ => {}
    }
    if mapped(Target::Stage) && !mapped(Target::Job) {
        broken(MappingCode::StageWithoutJob);
    }
    let country = effective_defaults(&mapping.defaults, unit_country).country;
    if mapped(Target::TaxId)
        && !mapped(Target::CountryCode)
        && person_tax_id_kinds(country).next().is_none()
    {
        broken(MappingCode::TaxIdUnsupported);
    }
}

fn check_defaults(defaults: &MappingDefaults, issues: &mut Vec<MappingIssue>) {
    if let Some(country) = &defaults.country_code
        && CountryCode::parse_any_form(country).is_none()
    {
        let code = RowErrorCode::CountryCodeUnknown.as_str();
        issue(issues, code, "/defaults/country_code");
    }
    if let Some(locale) = &defaults.locale
        && parse_locale(locale).is_none()
    {
        let code = RowErrorCode::LocaleUnsupported.as_str();
        issue(issues, code, "/defaults/locale");
    }
}

fn check_values(mapping: &Mapping, jobs: &[JobTarget], issues: &mut Vec<MappingIssue>) {
    let job = |id: &JobId| jobs.iter().find(|job| job.id == *id);
    let mut broken = |code: MappingCode, pointer: String| issue(issues, code.as_str(), pointer);
    for id in mapping.values.job.values().flatten() {
        if job(id).is_none() {
            broken(MappingCode::UnknownJob, "/values/job".into());
        }
    }
    for (id, stages) in &mapping.values.stage {
        let pointer = format!("/values/stage/{id}");
        let Some(job) = job(id) else {
            broken(MappingCode::UnknownJob, pointer);
            continue;
        };
        for stage in stages.values() {
            match job.stages.iter().find(|known| known.id == *stage) {
                None => broken(MappingCode::UnknownStage, pointer.clone()),
                Some(known) if !known.active => {
                    broken(MappingCode::StageNotActive, pointer.clone());
                }
                Some(_) => {}
            }
        }
    }
}

/// The person tax ID kinds of `country`'s pack.
pub(crate) fn person_tax_id_kinds(country: CountryCode) -> impl Iterator<Item = TaxIdKind> {
    CountryPackRegistry::for_country(country)
        .tax_id_kinds(country)
        .iter()
        .copied()
        .filter(|kind| kind.subject() == TaxIdSubject::Person)
}

/// `en-US` or `pt-BR` in any case, with `_` accepted for `-`.
pub(crate) fn parse_locale(value: &str) -> Option<NoticeLocale> {
    let tag = value.replace('_', "-");
    NoticeLocale::ALL
        .into_iter()
        .find(|locale| locale.as_str().eq_ignore_ascii_case(&tag))
}

/// What `defaults` leaves out, or names wrongly, comes from the unit and its Country Pack.
pub fn effective_defaults(defaults: &MappingDefaults, unit_country: CountryCode) -> Defaults {
    let (locale, date_format) = CountryPackRegistry::for_country(unit_country).import_defaults();
    Defaults {
        country: defaults
            .country_code
            .as_deref()
            .and_then(CountryCode::parse_any_form)
            .unwrap_or(unit_country),
        locale: defaults
            .locale
            .as_deref()
            .and_then(parse_locale)
            .unwrap_or(locale),
        date_format: defaults.date_format.unwrap_or(date_format),
    }
}

#[cfg(test)]
mod tests;
