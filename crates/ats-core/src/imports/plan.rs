//! The planner (migration importer spec §6.4) and the preview counts (§7.4). Pure and
//! deterministic: the caller loads [`Existing`] for the keys of the file.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;

use super::mapping::JobTarget;
use super::model::{
    KeyConflict, KeyName, Mapping, NoticeCounts, PreviewSummary, RowAction, RowError, RowErrorCode,
    RowPlan, RowTaxId, RowValues, RowWarning, RowWarningCode, SkipReason,
};
use super::row::CheckedRow;
use super::suggest::Target;
use crate::candidates::identity::Digest;
use crate::candidates::{retention_days_for, retention_until};
use crate::country_packs::{CountryCode, NoticeLocale};
use crate::ids::{CandidateId, JobId, PipelineStageId};
use crate::privacy::notice::NoticeStatus;

/// What validation and planning read besides the rows and the stored data.
#[derive(Clone)]
pub struct PlanRules<'a> {
    /// A mapping that passed [`super::check_mapping`].
    pub mapping: &'a Mapping,
    pub unit_country: CountryCode,
    /// The unit's own retention setting.
    pub unit_retention_days: Option<u32>,
    /// The import time.
    pub now: Timestamp,
    pub jobs: &'a [JobTarget],
    /// Whether the unit can send a phone message.
    pub code_channel: bool,
    /// The keyed digest of a normalized person tax ID, by kind and value: the organization's
    /// [`crate::candidates::identity::DigestKeys::tax_id_digest`].
    pub tax_id_digest: &'a (dyn Fn(&str, &str) -> Digest + Send + Sync),
}

/// The stored data for the normalized keys of the file.
#[derive(Clone, Default)]
pub struct Existing {
    /// The non-anonymized candidates of the unit that hold one of them, in any order.
    pub candidates: Vec<ExistingCandidate>,
    /// By line: what an earlier batch with the same file and mapping digests did (rule 1).
    pub applied: BTreeMap<u64, EarlierLine>,
}

/// A stored candidate, with its keys in their stored form. `Debug` shows only its ID (REL-08).
#[derive(Clone)]
pub struct ExistingCandidate {
    pub id: CandidateId,
    pub full_name: String,
    pub email: Option<String>,
    pub phone: Option<String>,
    pub linkedin_url: Option<String>,
    /// The kind and the hexadecimal digest.
    pub tax_id: Option<RowTaxId>,
    pub country: Option<CountryCode>,
    pub locale: NoticeLocale,
    pub notice: Option<NoticeStatus>,
    /// The original deadline of a notice that an outreach import deferred (its sourcing
    /// profile's `privacy_notice_due_at`); `None` for every other candidate.
    pub deferred_notice_due_at: Option<Timestamp>,
    /// Job to current stage.
    pub applications: BTreeMap<JobId, PipelineStageId>,
}

impl fmt::Debug for ExistingCandidate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExistingCandidate")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

/// What an earlier batch did with a line, as far as it decides the line again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EarlierLine {
    /// `created`, `merged` or `skipped`.
    Applied,
    /// Refused as `candidate.phone_match_unconfirmed`.
    PhoneUnconfirmed {
        candidate_id: Option<CandidateId>,
        holder_line: Option<u64>,
    },
}

/// One plan for each row, in line order.
pub fn plan(rows: &[CheckedRow], existing: &Existing, rules: &PlanRules<'_>) -> Vec<RowPlan> {
    let mut rows: Vec<&CheckedRow> = rows.iter().collect();
    rows.sort_by_key(|row| row.line);
    let mut book = Book::new(existing);
    rows.into_iter()
        .map(|row| {
            let plan = decide(row, &book, existing, rules);
            book.apply(&plan);
            plan
        })
        .collect()
}

/// `summary.preview` of the plans that [`plan`] made from the same `existing` and `rules`.
pub fn summarize(plans: &[RowPlan], existing: &Existing, rules: &PlanRules<'_>) -> PreviewSummary {
    let mut book = Book::new(existing);
    let mut summary = PreviewSummary::default();
    for plan in plans {
        summary.rows += 1;
        match plan.action {
            RowAction::Create => {
                summary.create += 1;
                summary.candidates_to_create += 1;
            }
            RowAction::Merge => summary.merge += 1,
            RowAction::Skip => summary.skip += 1,
            RowAction::Error => summary.error += 1,
        }
        if !plan.warnings.is_empty() {
            summary.with_warnings += 1;
        }
        if let Some(reason) = plan.skip_reason {
            *summary.by_skip_reason.entry(reason).or_default() += 1;
        }
        for error in &plan.errors {
            *summary.by_error_code.entry(error.code).or_default() += 1;
        }
        for warning in &plan.warnings {
            *summary.by_warning_code.entry(warning.code).or_default() += 1;
        }
        let added = book.apply(plan);
        if added.application {
            summary.applications_to_create += 1;
        }
        if plan.action == RowAction::Merge {
            summary.keys_to_add += added.keys.len() as u64;
            if added
                .keys
                .iter()
                .any(|key| matches!(key, KeyName::Email | KeyName::Phone))
            {
                summary.key_change_notices += 1;
            }
        }
    }
    for person in &book.people {
        count_notice(person, rules, &mut summary.notices);
    }
    summary
}

/// Counts the privacy notice the import causes for one candidate, by its final channel: email
/// first, else phone where the unit has a code channel, else undelivered.
fn count_notice(person: &Person, rules: &PlanRules<'_>, notices: &mut NoticeCounts) {
    let has = |key| person.keys.contains_key(&key);
    let gained = |key| person.added.contains(&key);
    match person.holder {
        Holder::Line(_) if has(KeyName::Email) => notices.email += 1,
        Holder::Line(_) if has(KeyName::Phone) && rules.code_channel => notices.phone += 1,
        Holder::Line(_) => notices.undelivered += 1,
        Holder::Existing(_) => {
            // A deferred notice is sent by its queued backstop; only one that already ended
            // without a channel is queued again, before its deadline (consent spec §7.12).
            let caused = person.notice.is_some_and(NoticeStatus::is_owed)
                && person.deferred_notice_due_at.is_none_or(|due| {
                    person.notice == Some(NoticeStatus::Undelivered) && due > rules.now
                });
            if !caused {
                return;
            }
            if gained(KeyName::Email) {
                notices.email += 1;
            } else if gained(KeyName::Phone) && !has(KeyName::Email) && rules.code_channel {
                notices.phone += 1;
            }
        }
    }
}

/// Who holds a key: a stored candidate, or the one the row of a line creates.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Holder {
    Existing(CandidateId),
    Line(u64),
}

impl Holder {
    /// As the `candidate_id` and `holder_line` that name it: exactly one is set.
    fn named(self) -> (Option<CandidateId>, Option<u64>) {
        match self {
            Self::Existing(id) => (Some(id), None),
            Self::Line(line) => (None, Some(line)),
        }
    }
}

/// A candidate as it stands after the rows decided so far.
struct Person {
    holder: Holder,
    full_name: String,
    keys: BTreeMap<KeyName, String>,
    /// The kinds of key that rows added.
    added: Vec<KeyName>,
    country: Option<CountryCode>,
    locale: Option<NoticeLocale>,
    notice: Option<NoticeStatus>,
    deferred_notice_due_at: Option<Timestamp>,
    applications: BTreeMap<JobId, PipelineStageId>,
}

/// What a plan changes in the [`Book`].
#[derive(Default)]
struct Added {
    keys: Vec<KeyName>,
    application: bool,
}

/// The candidates and the keys they hold. [`plan`] and [`summarize`] replay the plans through
/// it, so both see the same state at each line.
struct Book {
    people: Vec<Person>,
    holders: BTreeMap<(KeyName, String), usize>,
    lines: BTreeMap<u64, usize>,
    stored: BTreeMap<CandidateId, usize>,
}

fn keys(
    email: Option<&String>,
    phone: Option<&String>,
    tax_id: Option<&RowTaxId>,
    linkedin_url: Option<&String>,
) -> BTreeMap<KeyName, String> {
    [
        (KeyName::Email, email.cloned()),
        (KeyName::Phone, phone.cloned()),
        (
            KeyName::TaxId,
            tax_id.map(|tax| format!("{}:{}", tax.kind, tax.digest)),
        ),
        (KeyName::LinkedinUrl, linkedin_url.cloned()),
    ]
    .into_iter()
    .filter_map(|(name, value)| Some((name, value?)))
    .collect()
}

fn keys_of(values: &RowValues) -> BTreeMap<KeyName, String> {
    keys(
        values.email.as_ref(),
        values.phone.as_ref(),
        values.tax_id.as_ref(),
        values.linkedin_url.as_ref(),
    )
}

/// Each key of the row that a stored candidate holds, with that candidate.
pub(super) fn held_keys(values: &RowValues, existing: &Existing) -> Vec<KeyConflict> {
    let book = Book::new(existing);
    keys_of(values)
        .iter()
        .filter_map(|(name, value)| {
            let person = &book.people[book.holder_of(*name, value)?];
            let (candidate_id, holder_line) = person.holder.named();
            Some(KeyConflict {
                key: *name,
                candidate_id,
                holder_line,
            })
        })
        .collect()
}

impl Book {
    fn new(existing: &Existing) -> Self {
        let mut book = Self {
            people: Vec::new(),
            holders: BTreeMap::new(),
            lines: BTreeMap::new(),
            stored: BTreeMap::new(),
        };
        for candidate in &existing.candidates {
            let index = book.people.len();
            book.stored.insert(candidate.id, index);
            book.add(Person {
                holder: Holder::Existing(candidate.id),
                full_name: candidate.full_name.clone(),
                keys: keys(
                    candidate.email.as_ref(),
                    candidate.phone.as_ref(),
                    candidate.tax_id.as_ref(),
                    candidate.linkedin_url.as_ref(),
                ),
                added: Vec::new(),
                country: candidate.country,
                locale: Some(candidate.locale),
                notice: candidate.notice,
                deferred_notice_due_at: candidate.deferred_notice_due_at,
                applications: candidate.applications.clone(),
            });
        }
        book
    }

    fn add(&mut self, person: Person) {
        let index = self.people.len();
        for (name, value) in &person.keys {
            self.holders.insert((*name, value.clone()), index);
        }
        self.people.push(person);
    }

    fn holder_of(&self, name: KeyName, value: &str) -> Option<usize> {
        self.holders.get(&(name, value.to_owned())).copied()
    }

    fn apply(&mut self, plan: &RowPlan) -> Added {
        let values = &plan.values;
        let application = values.job_id.zip(values.stage_id);
        match plan.action {
            RowAction::Create => {
                self.lines.insert(plan.line, self.people.len());
                self.add(Person {
                    holder: Holder::Line(plan.line),
                    full_name: values.full_name.clone().unwrap_or_default(),
                    keys: keys_of(values),
                    added: Vec::new(),
                    country: values.country_code.as_deref().and_then(CountryCode::parse),
                    locale: values.locale.as_deref().and_then(NoticeLocale::parse),
                    notice: None,
                    deferred_notice_due_at: None,
                    applications: application.into_iter().collect(),
                });
                Added {
                    keys: Vec::new(),
                    application: application.is_some(),
                }
            }
            RowAction::Merge => {
                let index = match plan.target_candidate_id {
                    Some(id) => self.stored.get(&id),
                    None => plan.target_line.and_then(|line| self.lines.get(&line)),
                };
                let Some(&index) = index else {
                    return Added::default();
                };
                let mut added = Added::default();
                let person = &mut self.people[index];
                for (name, value) in keys_of(values) {
                    if let Entry::Vacant(vacant) = person.keys.entry(name) {
                        vacant.insert(value.clone());
                        person.added.push(name);
                        self.holders.insert((name, value), index);
                        added.keys.push(name);
                    }
                }
                if let Some((job, stage)) = application
                    && let Entry::Vacant(vacant) = person.applications.entry(job)
                {
                    vacant.insert(stage);
                    added.application = true;
                }
                added
            }
            RowAction::Skip | RowAction::Error => Added::default(),
        }
    }
}

fn row_plan(row: &CheckedRow, action: RowAction) -> RowPlan {
    RowPlan {
        line: row.line,
        values: row.values.clone(),
        action,
        skip_reason: None,
        errors: Vec::new(),
        warnings: Vec::new(),
        matched_on: Vec::new(),
        target_candidate_id: None,
        target_line: None,
    }
}

fn refused(row: &CheckedRow, errors: Vec<RowError>) -> RowPlan {
    RowPlan {
        errors,
        ..row_plan(row, RowAction::Error)
    }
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

/// The rules of §6.4, in their order.
fn decide(row: &CheckedRow, book: &Book, existing: &Existing, rules: &PlanRules<'_>) -> RowPlan {
    // 1. The same file again.
    match existing.applied.get(&row.line) {
        Some(EarlierLine::Applied) => {
            return RowPlan {
                skip_reason: Some(SkipReason::AlreadyImported),
                ..row_plan(row, RowAction::Skip)
            };
        }
        Some(&EarlierLine::PhoneUnconfirmed {
            candidate_id,
            holder_line,
        }) => {
            let repeated = RowError {
                candidate_id,
                holder_line,
                ..error(RowErrorCode::PhoneMatchUnconfirmed, Some(Target::Phone))
            };
            return refused(row, vec![repeated]);
        }
        None => {}
    }
    // 2. Row errors.
    if !row.errors.is_empty() {
        return refused(row, row.errors.clone());
    }
    let row_keys = keys_of(&row.values);
    let held: Vec<(KeyName, usize)> = row_keys
        .iter()
        .filter_map(|(name, value)| Some((*name, book.holder_of(*name, value)?)))
        .collect();
    let holders: BTreeSet<usize> = held.iter().map(|(_, index)| *index).collect();
    let joined = match (holders.first(), holders.len()) {
        (Some(&index), 1) if held.iter().any(|(name, _)| *name != KeyName::Phone) => Some(index),
        _ => None,
    };
    // 3. Retention.
    if past_retention(row, joined.map(|index| &book.people[index]), rules) {
        let past = error(
            RowErrorCode::LastActivityPastRetention,
            Some(Target::LastActivityOn),
        );
        return refused(row, vec![past]);
    }
    // 4. Destination errors.
    if !row.destination_errors.is_empty() {
        return refused(row, row.destination_errors.clone());
    }
    // 5. No holder.
    if holders.is_empty() {
        return row_plan(row, RowAction::Create);
    }
    // 6. Two or more holders.
    if holders.len() > 1 {
        let conflicts = held
            .iter()
            .map(|(name, index)| {
                let (candidate_id, holder_line) = book.people[*index].holder.named();
                KeyConflict {
                    key: *name,
                    candidate_id,
                    holder_line,
                }
            })
            .collect();
        let collision = RowError {
            conflicts,
            ..error(RowErrorCode::KeyHeld, None)
        };
        return refused(row, vec![collision]);
    }
    let Some(index) = joined else {
        // 7. One holder, phone only.
        let mut unconfirmed = error(RowErrorCode::PhoneMatchUnconfirmed, Some(Target::Phone));
        if let Some(&index) = holders.first() {
            (unconfirmed.candidate_id, unconfirmed.holder_line) = book.people[index].holder.named();
        }
        return refused(row, vec![unconfirmed]);
    };
    // 8. One holder with a held email, tax ID or LinkedIn URL.
    join(row, &book.people[index], &row_keys, &held)
}

fn join(
    row: &CheckedRow,
    person: &Person,
    row_keys: &BTreeMap<KeyName, String>,
    held: &[(KeyName, usize)],
) -> RowPlan {
    let values = &row.values;
    let adds_key = row_keys.keys().any(|name| !person.keys.contains_key(name));
    let current_stage = values.job_id.and_then(|job| person.applications.get(&job));
    let adds_application = values.job_id.is_some() && current_stage.is_none();

    let mut warnings = Vec::new();
    let mut differs = |differs: bool, code, field| {
        if differs {
            warnings.push(RowWarning {
                code,
                field: Some(field),
            });
        }
    };
    differs(
        values
            .full_name
            .as_ref()
            .is_some_and(|name| *name != person.full_name),
        RowWarningCode::FullNameDiffers,
        Target::FullName,
    );
    for (name, code, field) in [
        (KeyName::Email, RowWarningCode::EmailDiffers, Target::Email),
        (KeyName::Phone, RowWarningCode::PhoneDiffers, Target::Phone),
        (KeyName::TaxId, RowWarningCode::TaxIdDiffers, Target::TaxId),
        (
            KeyName::LinkedinUrl,
            RowWarningCode::LinkedinUrlDiffers,
            Target::LinkedinUrl,
        ),
    ] {
        let both = row_keys.get(&name).zip(person.keys.get(&name));
        differs(both.is_some_and(|(new, old)| new != old), code, field);
    }
    let country = values.country_code.as_deref().and_then(CountryCode::parse);
    differs(
        country.is_some() && country != person.country,
        RowWarningCode::CountryCodeDiffers,
        Target::CountryCode,
    );
    let locale = values.locale.as_deref().and_then(NoticeLocale::parse);
    differs(
        row.locale_given && locale != person.locale,
        RowWarningCode::LocaleDiffers,
        Target::Locale,
    );
    differs(
        current_stage.is_some_and(|stage| Some(*stage) != values.stage_id),
        RowWarningCode::StageDiffers,
        Target::Stage,
    );

    let (action, skip_reason) = if adds_key || adds_application {
        (RowAction::Merge, None)
    } else if values.job_id.is_some() {
        (RowAction::Skip, Some(SkipReason::AlreadyImported))
    } else {
        (RowAction::Skip, Some(SkipReason::NoChange))
    };
    let mut plan = RowPlan {
        skip_reason,
        warnings,
        matched_on: held.iter().map(|(name, _)| *name).collect(),
        ..row_plan(row, action)
    };
    match person.holder {
        Holder::Existing(id) => plan.target_candidate_id = Some(id),
        Holder::Line(line) => plan.target_line = Some(line),
    }
    plan
}

/// The last activity of a row dated `date`, imported at `now`: the start of the date in UTC, or
/// `now` when the date is today in UTC or its start is not before `now`. Units have no time zone.
pub fn last_activity(date: Date, now: Timestamp) -> Timestamp {
    match date.to_zoned(TimeZone::UTC) {
        Ok(start) if date < now.to_zoned(TimeZone::UTC).date() => start.timestamp(),
        _ => now,
    }
}

/// Whether the row's last activity plus the retention period the candidate would have is not in
/// the future. A row without a date was active at the import.
fn past_retention(row: &CheckedRow, joined: Option<&Person>, rules: &PlanRules<'_>) -> bool {
    let Some(date) = row
        .values
        .last_activity_on
        .as_deref()
        .and_then(|date| date.parse::<Date>().ok())
    else {
        return false;
    };
    let country = match joined {
        Some(person) => person.country,
        None => row
            .values
            .country_code
            .as_deref()
            .and_then(CountryCode::parse),
    };
    let days = retention_days_for(rules.unit_country, rules.unit_retention_days)(country);
    retention_until(last_activity(date, rules.now), days) <= rules.now
}

#[cfg(test)]
mod tests;
