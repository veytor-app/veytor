//! Row validation and normalization (migration importer spec §6.3), with the normalizers of
//! [`crate::candidates::identity`] and no other.

use jiff::civil::Date;
use jiff::tz::{TimeZone, offset};

use super::mapping::{Defaults, JobTarget, effective_defaults, parse_locale, person_tax_id_kinds};
use super::model::{DateFormat, RowError, RowErrorCode, RowTaxId, RowValues};
use super::plan::PlanRules;
use super::reader::Cell;
use super::suggest::Target;
use crate::candidates::identity::{
    normalize_email, normalize_linkedin_url, normalize_person_tax_id, normalize_phone,
};
use crate::candidates::valid_full_name;
use crate::country_packs::CountryCode;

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
    let mut row = Row {
        input,
        rules,
        defaults: effective_defaults(&rules.mapping.defaults, rules.unit_country),
        errors: Vec::new(),
    };
    // The cells are shifted, so none is read: a value could land under another column, a raw
    // tax ID under the name.
    if input.cell_count_mismatch {
        return CheckedRow {
            line: input.line,
            values: RowValues::default(),
            errors: vec![error(RowErrorCode::CellCount, None)],
            destination_errors: Vec::new(),
            locale_given: false,
        };
    }
    for target in rules.mapping.fields.keys() {
        if matches!(row.cell(*target), Some(Cell::Array)) {
            row.refuse(RowErrorCode::ArrayNotSupported, Some(*target));
        }
    }
    let mut values = RowValues {
        full_name: row.full_name(),
        ..RowValues::default()
    };
    let country = row.country();
    values.country_code = country.map(|code| code.as_str().to_owned());
    values.email = row.normalized(Target::Email, |value| {
        normalize_email(value).ok_or(RowErrorCode::EmailInvalid)
    });
    let phone_country = country.unwrap_or(row.defaults.country);
    values.phone = row.normalized(Target::Phone, |value| {
        normalize_phone(value, Some(phone_country)).map_err(|_| RowErrorCode::PhoneInvalid)
    });
    values.linkedin_url = row.normalized(Target::LinkedinUrl, |value| {
        normalize_linkedin_url(value).map_err(|_| RowErrorCode::LinkedinUrlInvalid)
    });
    values.tax_id = row.normalized(Target::TaxId, |value| tax_id(phone_country, value, rules));
    if values.email.is_none()
        && values.phone.is_none()
        && values.linkedin_url.is_none()
        && values.tax_id.is_none()
    {
        row.refuse(RowErrorCode::IdentityRequired, None);
    }
    let locale_given = row.text(Target::Locale).is_some();
    let default_locale = row.defaults.locale;
    let locale = row.normalized(Target::Locale, |value| {
        parse_locale(value).ok_or(RowErrorCode::LocaleUnsupported)
    });
    values.locale = Some(locale.unwrap_or(default_locale).as_str().to_owned());
    values.last_activity_on = row.last_activity_on();
    let destination_errors = row.destination(&mut values);
    CheckedRow {
        line: input.line,
        values,
        errors: row.errors,
        destination_errors,
        locale_given,
    }
}

struct Row<'a, 'r> {
    input: RowInput<'a>,
    rules: &'a PlanRules<'r>,
    defaults: Defaults,
    errors: Vec<RowError>,
}

fn error(code: RowErrorCode, field: Option<Target>) -> RowError {
    RowError {
        code,
        field,
        conflicts: Vec::new(),
        candidate_id: None,
        holder_line: None,
    }
}

impl<'a> Row<'a, '_> {
    fn refuse(&mut self, code: RowErrorCode, field: Option<Target>) {
        self.errors.push(error(code, field));
    }

    fn cell(&self, target: Target) -> Option<&'a Cell> {
        let column = *self.rules.mapping.fields.get(&target)?;
        self.input.cells.get(usize::try_from(column).ok()?)
    }

    /// The trimmed, non-empty text of the column mapped to `target`.
    fn text(&self, target: Target) -> Option<&'a str> {
        match self.cell(target)? {
            Cell::Text(text) => Some(text.trim()).filter(|text| !text.is_empty()),
            Cell::Empty | Cell::Array => None,
        }
    }

    /// The value of `target` as `normalize` stores it; its refusal is the row's error.
    fn normalized<T>(
        &mut self,
        target: Target,
        normalize: impl FnOnce(&str) -> Result<T, RowErrorCode>,
    ) -> Option<T> {
        match normalize(self.text(target)?) {
            Ok(value) => Some(value),
            Err(code) => {
                self.refuse(code, Some(target));
                None
            }
        }
    }

    fn full_name(&mut self) -> Option<String> {
        let (field, name) = if self.rules.mapping.fields.contains_key(&Target::FullName) {
            let name = self.text(Target::FullName).unwrap_or_default().to_owned();
            (Target::FullName, name)
        } else {
            let parts: Vec<&str> = [Target::FirstName, Target::LastName]
                .into_iter()
                .filter_map(|target| self.text(target))
                .collect();
            (Target::FirstName, parts.join(" "))
        };
        match valid_full_name(&name) {
            Ok(name) => Some(name),
            Err(issue) => {
                let code = RowErrorCode::parse(issue.code).unwrap_or(RowErrorCode::FullNameLength);
                self.refuse(code, Some(field));
                None
            }
        }
    }

    fn country(&mut self) -> Option<CountryCode> {
        self.normalized(Target::CountryCode, |value| {
            CountryCode::parse_any_form(value).ok_or(RowErrorCode::CountryCodeUnknown)
        })
    }

    fn last_activity_on(&mut self) -> Option<String> {
        let format = self.defaults.date_format;
        // The latest "today" anywhere (UTC+14), so that nobody is refused for today's date.
        let latest = TimeZone::fixed(offset(14));
        let today = self.rules.now.to_zoned(latest).date();
        self.normalized(Target::LastActivityOn, |value| {
            let date = parse_date(value, format).ok_or(RowErrorCode::LastActivityInvalid)?;
            if date > today {
                return Err(RowErrorCode::LastActivityInFuture);
            }
            Ok(date.to_string())
        })
    }

    /// Sets the row's job and stage and answers what refuses them.
    fn destination(&self, values: &mut RowValues) -> Vec<RowError> {
        let refused = |code, target| vec![error(code, Some(target))];
        if !self.rules.mapping.fields.contains_key(&Target::Job) {
            return Vec::new();
        }
        let file_job = self.text(Target::Job);
        let id = match self
            .rules
            .mapping
            .values
            .job
            .get(file_job.unwrap_or_default())
        {
            Some(Some(id)) => *id,
            // Mapped to "without an application", or an empty cell that nothing maps.
            Some(None) => return Vec::new(),
            None if file_job.is_none() => return Vec::new(),
            None => return refused(RowErrorCode::JobUnmapped, Target::Job),
        };
        let Some(job) = self.rules.jobs.iter().find(|job| job.id == id) else {
            return refused(RowErrorCode::JobUnmapped, Target::Job);
        };
        values.job_id = Some(id);
        if !job.open {
            return refused(RowErrorCode::JobNotOpen, Target::Job);
        }
        let stage = match self.text(Target::Stage) {
            Some(value) => {
                let mapped = self.rules.mapping.values.stage.get(&id);
                let Some(stage) = mapped
                    .and_then(|stages| stages.get(value))
                    .and_then(|stage| job.stages.iter().find(|known| known.id == *stage))
                else {
                    return refused(RowErrorCode::StageUnmapped, Target::Stage);
                };
                stage
            }
            None => {
                let first = job.stages.iter().find(|s| s.active && !s.archived);
                let Some(stage) = first else {
                    return refused(RowErrorCode::StageNotActive, Target::Stage);
                };
                stage
            }
        };
        if stage.archived {
            return refused(RowErrorCode::StageArchived, Target::Stage);
        }
        if !stage.active {
            return refused(RowErrorCode::StageNotActive, Target::Stage);
        }
        values.stage_id = Some(stage.id);
        Vec::new()
    }
}

/// The `job.*` and `stage.*` errors of a stored row against the jobs as they are now, for the
/// commit, which has the row's IDs and no longer its cells.
pub(super) fn destination_now(values: &RowValues, jobs: &[JobTarget]) -> Vec<RowError> {
    let Some(id) = values.job_id else {
        return Vec::new();
    };
    let refused = |code, target| vec![error(code, Some(target))];
    let Some(job) = jobs.iter().find(|job| job.id == id) else {
        return refused(RowErrorCode::JobUnmapped, Target::Job);
    };
    if !job.open {
        return refused(RowErrorCode::JobNotOpen, Target::Job);
    }
    let stage = job.stages.iter().find(|s| Some(s.id) == values.stage_id);
    match stage {
        None => refused(RowErrorCode::StageUnmapped, Target::Stage),
        Some(stage) if stage.archived => refused(RowErrorCode::StageArchived, Target::Stage),
        Some(stage) if !stage.active => refused(RowErrorCode::StageNotActive, Target::Stage),
        Some(_) => Vec::new(),
    }
}

/// The digest of the first person tax ID kind of `country` that accepts `value`.
fn tax_id(
    country: CountryCode,
    value: &str,
    rules: &PlanRules<'_>,
) -> Result<RowTaxId, RowErrorCode> {
    let mut refusal = RowErrorCode::TaxIdUnsupportedKind;
    for (index, kind) in person_tax_id_kinds(country).enumerate() {
        match normalize_person_tax_id(country, kind.as_str(), value) {
            Ok(valid) => {
                let digest = (rules.tax_id_digest)(kind.as_str(), valid.normalized());
                return Ok(RowTaxId {
                    kind: kind.as_str().to_owned(),
                    digest: hex::encode(digest.as_bytes()),
                });
            }
            Err(err) if index == 0 => {
                refusal =
                    RowErrorCode::parse(err.code()).unwrap_or(RowErrorCode::TaxIdInvalidValue);
            }
            Err(_) => {}
        }
    }
    Err(refusal)
}

/// A date in exactly `format`: a year of four digits, a month and a day of one or two.
fn parse_date(value: &str, format: DateFormat) -> Option<Date> {
    let separator = match format {
        DateFormat::YearMonthDay => '-',
        DateFormat::DayMonthYear | DateFormat::MonthDayYear => '/',
    };
    let parts: Vec<&str> = value.split(separator).collect();
    let [a, b, c] = parts.as_slice() else {
        return None;
    };
    let (year, month, day) = match format {
        DateFormat::YearMonthDay => (a, b, c),
        DateFormat::DayMonthYear => (c, b, a),
        DateFormat::MonthDayYear => (c, a, b),
    };
    let digits = |part: &str, length: std::ops::RangeInclusive<usize>| {
        length.contains(&part.len()) && part.bytes().all(|b| b.is_ascii_digit())
    };
    if !(digits(year, 4..=4) && digits(month, 1..=2) && digits(day, 1..=2)) {
        return None;
    }
    Date::new(year.parse().ok()?, month.parse().ok()?, day.parse().ok()?).ok()
}

#[cfg(test)]
mod tests;
