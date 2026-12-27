//! The planner (migration importer spec §6.4) and the preview counts (§7.4). Pure and
//! deterministic: the caller loads [`Existing`] for the keys of the file.

use std::collections::BTreeMap;

use jiff::Timestamp;
use jiff::tz::TimeZone;

use super::mapping::JobTarget;
use super::model::{Mapping, PreviewSummary, RowPlan, RowTaxId};
use super::row::CheckedRow;
use crate::candidates::identity::Digest;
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
    /// The unit's time zone: "today" and the start of a `last_activity_on` date.
    pub time_zone: TimeZone,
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

/// A stored candidate, with its keys in their stored form. No `Debug`: candidate PII.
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

/// What an earlier batch did with a line, as far as it decides the line again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EarlierLine {
    /// `created`, `merged` or `skipped`.
    Applied,
    /// Refused as `candidate.phone_match_unconfirmed`.
    PhoneUnconfirmed { candidate_id: Option<CandidateId> },
}

/// One plan for each row, in line order.
pub fn plan(rows: &[CheckedRow], existing: &Existing, rules: &PlanRules<'_>) -> Vec<RowPlan> {
    let _ = (rows, existing, rules);
    todo!()
}

/// `summary.preview` of the plans that [`plan`] made from the same `existing` and `rules`.
pub fn summarize(plans: &[RowPlan], existing: &Existing, rules: &PlanRules<'_>) -> PreviewSummary {
    let _ = (plans, existing, rules);
    todo!()
}
