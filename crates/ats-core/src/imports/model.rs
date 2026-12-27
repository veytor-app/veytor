//! The types of a batch and its rows (migration importer spec §5, §6.2, §6.4, §7). Their serde
//! form is both what the database stores and what the API answers.

use std::collections::BTreeMap;
use std::fmt;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::Target;
use super::reader::{Delimiter, Encoding, FileError, Format};
use crate::candidates::identity::KeyKind;
use crate::ids::{
    ApplicationId, BusinessUnitId, CandidateId, ImportBatchId, ImportRowId, JobId, PipelineStageId,
    UserId,
};

/// An enum stored and answered as one of a fixed list of names.
macro_rules! names {
    ($($(#[$meta:meta])* $name:ident { $($(#[$doc:meta])* $variant:ident => $text:literal,)+ })+) => {$(
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        pub enum $name {
            $($(#[$doc])* #[serde(rename = $text)] $variant,)+
        }

        impl $name {
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];

            pub fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $text,)+
                }
            }

            pub fn parse(value: &str) -> Option<Self> {
                match value {
                    $($text => Some(Self::$variant),)+
                    _ => None,
                }
            }
        }
    )+};
}

names! {
    /// The status machine of §7.1.
    BatchStatus {
        Inspecting => "inspecting",
        NeedsMapping => "needs_mapping",
        Validating => "validating",
        Previewed => "previewed",
        Committing => "committing",
        Completed => "completed",
        Cancelled => "cancelled",
        Failed => "failed",
        Expired => "expired",
    }
    /// What the preview decided for a row.
    RowAction {
        Create => "create",
        Merge => "merge",
        Skip => "skip",
        Error => "error",
    }
    /// What the commit did with a row.
    CommittedAction {
        Created => "created",
        Merged => "merged",
        Skipped => "skipped",
        Error => "error",
    }
    SkipReason {
        AlreadyImported => "already_imported",
        NoChange => "no_change",
    }
    /// What a person may do with a batch now.
    AvailableAction {
        EditMapping => "edit_mapping",
        DownloadErrors => "download_errors",
        Cancel => "cancel",
        Commit => "commit",
        Stop => "stop",
    }
    DateFormat {
        YearMonthDay => "YYYY-MM-DD",
        DayMonthYear => "DD/MM/YYYY",
        MonthDayYear => "MM/DD/YYYY",
    }
    /// A broken mapping rule, `422 validation-failed` (§6.2).
    MappingCode {
        IdentityKeyRequired => "mapping.identity_key_required",
        NameRequired => "mapping.name_required",
        NameConflict => "mapping.name_conflict",
        StageWithoutJob => "mapping.stage_without_job",
        TaxIdUnsupported => "mapping.tax_id_unsupported",
        UnknownJob => "mapping.unknown_job",
        UnknownStage => "mapping.unknown_stage",
        StageNotActive => "mapping.stage_not_active",
        ColumnReused => "mapping.column_reused",
        UnknownColumn => "mapping.unknown_column",
    }
    /// Why a commit request is refused (§7.6).
    CommitCode {
        ConfirmationRequired => "import.confirmation_required",
        NothingToCommit => "import.nothing_to_commit",
    }
    /// Why a row is refused (§6.1, §6.3, §6.4, §7.7).
    RowErrorCode {
        CellCount => "row.cell_count",
        PreviewChanged => "row.preview_changed",
        ArrayNotSupported => "value.array_not_supported",
        IdentityRequired => "candidate.identity_required",
        KeyHeld => "candidate.key_held",
        PhoneMatchUnconfirmed => "candidate.phone_match_unconfirmed",
        EmailInvalid => "email.invalid",
        FullNameLength => "full_name.invalid_length",
        FullNameControlCharacters => "full_name.control_characters",
        PhoneInvalid => "phone.invalid_format",
        LinkedinUrlInvalid => "linkedin_url.invalid",
        CountryCodeUnknown => "country_code.unknown",
        LocaleUnsupported => "locale.unsupported",
        TaxIdUnsupportedKind => "tax_id.unsupported_kind",
        TaxIdInvalidFormat => "tax_id.invalid_format",
        TaxIdInvalidChecksum => "tax_id.invalid_checksum",
        TaxIdInvalidValue => "tax_id.invalid_value",
        LastActivityInvalid => "last_activity_on.invalid",
        LastActivityInFuture => "last_activity_on.in_future",
        LastActivityPastRetention => "last_activity_on.past_retention",
        JobUnmapped => "job.unmapped_value",
        JobNotOpen => "job.not_open",
        StageUnmapped => "stage.unmapped_value",
        StageArchived => "stage.archived",
        StageNotActive => "stage.not_active",
    }
    /// A difference the import does not write (§6.4).
    RowWarningCode {
        FullNameDiffers => "full_name_differs",
        EmailDiffers => "email_differs",
        PhoneDiffers => "phone_differs",
        TaxIdDiffers => "tax_id_differs",
        LinkedinUrlDiffers => "linkedin_url_differs",
        CountryCodeDiffers => "country_code_differs",
        LocaleDiffers => "locale_differs",
        StageDiffers => "stage_differs",
    }
}

impl BatchStatus {
    /// No operation moves a batch out of a terminal status.
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Cancelled | Self::Failed | Self::Expired
        )
    }

    /// The actions a batch in this status offers (§7.3).
    pub fn available_actions(
        self,
        has_preview: bool,
        stop_requested: bool,
    ) -> Vec<AvailableAction> {
        use AvailableAction as A;
        let mut actions = match self {
            Self::Inspecting => vec![A::Cancel],
            Self::NeedsMapping | Self::Validating => vec![A::EditMapping, A::Cancel],
            Self::Previewed => vec![A::EditMapping, A::Cancel, A::Commit],
            Self::Committing if !stop_requested => vec![A::Stop],
            _ => Vec::new(),
        };
        if has_preview && self != Self::Validating {
            actions.push(A::DownloadErrors);
        }
        actions
    }
}

/// The mapping of §6.2. The maps are sorted, so its serialization is canonical.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mapping {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<Format>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encoding: Option<Encoding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delimiter: Option<Delimiter>,
    /// Target to column index.
    pub fields: BTreeMap<Target, u32>,
    #[serde(default)]
    pub defaults: MappingDefaults,
    #[serde(default)]
    pub values: ValueMappings,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MappingDefaults {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locale: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub date_format: Option<DateFormat>,
}

/// What the file's job and stage values stand for. Keys are trimmed file values.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ValueMappings {
    /// `None` imports the candidate without an application.
    #[serde(default)]
    pub job: BTreeMap<String, Option<JobId>>,
    #[serde(default)]
    pub stage: BTreeMap<JobId, BTreeMap<String, PipelineStageId>>,
}

/// `Debug` without members, for the types that hold candidate data or file values.
macro_rules! redacted {
    ($($name:ident),+) => {$(
        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.debug_struct(stringify!($name)).finish_non_exhaustive()
            }
        }
    )+};
}

redacted!(ValueMappings, BatchColumn, RowTaxId, RowValues);

/// A column as the mapping page shows it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchColumn {
    pub label: String,
    /// The member names of a JSON column; empty for CSV. It never leaves the server.
    #[serde(default)]
    pub path: Vec<String>,
    /// At most 5.
    pub samples: Vec<String>,
}

/// A person's tax ID as a row keeps it: never the value itself.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RowTaxId {
    pub kind: String,
    /// Hexadecimal keyed digest (ADR 0010 §2).
    pub digest: String,
}

/// The mapped, normalized values of a row (§6.3).
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RowValues {
    pub full_name: Option<String>,
    pub email: Option<String>,
    pub phone: Option<String>,
    pub linkedin_url: Option<String>,
    pub country_code: Option<String>,
    pub locale: Option<String>,
    pub last_activity_on: Option<String>,
    pub job_id: Option<JobId>,
    pub stage_id: Option<PipelineStageId>,
    pub tax_id: Option<RowTaxId>,
}

/// A key of the row that another candidate, or an earlier line of the file, holds. Exactly one
/// of `candidate_id` and `holder_line` is set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyConflict {
    pub key: KeyName,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_id: Option<CandidateId>,
    /// The earlier line of the file, whose candidate has no ID yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder_line: Option<u64>,
}

names! {
    KeyName {
        Email => "email",
        Phone => "phone",
        TaxId => "tax_id",
        LinkedinUrl => "linkedin_url",
    }
}

impl From<KeyKind> for KeyName {
    fn from(kind: KeyKind) -> Self {
        match kind {
            KeyKind::Email => Self::Email,
            KeyKind::Phone => Self::Phone,
            KeyKind::TaxId => Self::TaxId,
            KeyKind::LinkedinUrl => Self::LinkedinUrl,
        }
    }
}

/// One error of a row: codes, the field and candidate IDs, never compared values.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RowError {
    pub code: RowErrorCode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<Target>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conflicts: Vec<KeyConflict>,
    /// The holder of `candidate.phone_match_unconfirmed`. At most one of this and
    /// `holder_line` is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_id: Option<CandidateId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder_line: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RowWarning {
    pub code: RowWarningCode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<Target>,
}

/// What the planner decided for one row (§6.4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowPlan {
    pub line: u64,
    pub values: RowValues,
    pub action: RowAction,
    pub skip_reason: Option<SkipReason>,
    pub errors: Vec<RowError>,
    pub warnings: Vec<RowWarning>,
    pub matched_on: Vec<KeyName>,
    /// The existing candidate the row joins.
    pub target_candidate_id: Option<CandidateId>,
    /// The earlier line whose candidate the row joins.
    pub target_line: Option<u64>,
}

impl RowPlan {
    /// Every candidate the row names as target or conflict.
    pub fn candidate_ids(&self) -> Vec<Uuid> {
        named(&self.errors, self.target_candidate_id)
    }
}

/// The candidates that `errors` name, and `joined`, sorted and each one once.
fn named(errors: &[RowError], joined: Option<CandidateId>) -> Vec<Uuid> {
    let mut ids: Vec<Uuid> = errors
        .iter()
        .flat_map(|error| {
            error
                .conflicts
                .iter()
                .filter_map(|conflict| conflict.candidate_id)
                .chain(error.candidate_id)
        })
        .chain(joined)
        .map(CandidateId::as_uuid)
        .collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

/// `summary.preview` (§7.4).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PreviewSummary {
    pub rows: u64,
    pub create: u64,
    pub merge: u64,
    pub skip: u64,
    pub error: u64,
    pub with_warnings: u64,
    pub candidates_to_create: u64,
    pub applications_to_create: u64,
    pub keys_to_add: u64,
    pub notices: NoticeCounts,
    pub key_change_notices: u64,
    pub by_skip_reason: BTreeMap<SkipReason, u64>,
    pub by_error_code: BTreeMap<RowErrorCode, u64>,
    pub by_warning_code: BTreeMap<RowWarningCode, u64>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NoticeCounts {
    pub email: u64,
    pub phone: u64,
    pub undelivered: u64,
}

/// `summary.commit` (§7.7).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CommitSummary {
    pub created: u64,
    pub merged: u64,
    pub skipped: u64,
    pub error: u64,
    pub applications: u64,
    pub keys_added: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Summary {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<PreviewSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub commit: Option<CommitSummary>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip_through_serde() {
        for code in RowErrorCode::ALL {
            let json = serde_json::to_value(code).unwrap();
            assert_eq!(json, code.as_str());
            assert_eq!(RowErrorCode::parse(code.as_str()), Some(*code));
        }
    }

    #[test]
    fn a_terminal_batch_offers_no_change() {
        for status in BatchStatus::ALL
            .iter()
            .filter(|status| status.is_terminal())
        {
            assert!(status.available_actions(false, false).is_empty());
        }
    }

    #[test]
    fn a_mapping_refuses_unknown_members() {
        let refused = serde_json::from_str::<Mapping>(r#"{"fields":{},"extra":1}"#);
        assert!(refused.is_err());
    }

    #[test]
    fn debug_output_holds_nothing_from_the_file() {
        let text = || "MARKER".to_owned();
        let values = RowValues {
            full_name: Some(text()),
            email: Some(text()),
            phone: Some(text()),
            linkedin_url: Some(text()),
            country_code: Some(text()),
            locale: Some(text()),
            last_activity_on: Some(text()),
            job_id: None,
            stage_id: None,
            tax_id: Some(RowTaxId {
                kind: text(),
                digest: text(),
            }),
        };
        let column = BatchColumn {
            label: text(),
            path: vec![text()],
            samples: vec![text()],
        };
        let mapped = ValueMappings {
            job: BTreeMap::from([(text(), None)]),
            stage: BTreeMap::from([(
                JobId::new(),
                BTreeMap::from([(text(), PipelineStageId::new())]),
            )]),
        };
        let mapping = Mapping {
            values: mapped.clone(),
            ..Mapping::default()
        };
        let plan = RowPlan {
            line: 2,
            values: values.clone(),
            action: RowAction::Create,
            skip_reason: None,
            errors: Vec::new(),
            warnings: Vec::new(),
            matched_on: Vec::new(),
            target_candidate_id: None,
            target_line: None,
        };
        let shown = format!(
            "{values:?} {:?} {column:?} {mapped:?} {mapping:?} {plan:?}",
            values.tax_id
        );
        assert!(!shown.contains("MARKER"), "{shown}");
    }

    #[test]
    fn both_holders_survive_the_stored_json() {
        let id = CandidateId::new();
        for (candidate_id, holder_line) in [(Some(id), None), (None, Some(2))] {
            let error = RowError {
                code: RowErrorCode::KeyHeld,
                field: None,
                conflicts: vec![KeyConflict {
                    key: KeyName::Email,
                    candidate_id,
                    holder_line,
                }],
                candidate_id,
                holder_line,
            };
            let stored = serde_json::to_string(&error).unwrap();
            assert!(!stored.contains("null"), "{stored}");
            assert_eq!(serde_json::from_str::<RowError>(&stored).unwrap(), error);
        }
    }

    #[test]
    fn a_plan_with_only_a_holder_line_names_no_candidate() {
        let plan = RowPlan {
            line: 3,
            values: RowValues::default(),
            action: RowAction::Error,
            skip_reason: None,
            errors: vec![RowError {
                code: RowErrorCode::KeyHeld,
                field: None,
                conflicts: vec![KeyConflict {
                    key: KeyName::Email,
                    candidate_id: None,
                    holder_line: Some(2),
                }],
                candidate_id: None,
                holder_line: Some(2),
            }],
            warnings: Vec::new(),
            matched_on: Vec::new(),
            target_candidate_id: None,
            target_line: None,
        };
        assert!(plan.candidate_ids().is_empty());
    }

    #[test]
    fn a_plan_names_each_candidate_once() {
        let id = CandidateId::new();
        let plan = RowPlan {
            line: 2,
            values: RowValues::default(),
            action: RowAction::Error,
            skip_reason: None,
            errors: vec![RowError {
                code: RowErrorCode::KeyHeld,
                field: None,
                conflicts: vec![
                    KeyConflict {
                        key: KeyName::Email,
                        candidate_id: Some(id),
                        holder_line: None,
                    },
                    KeyConflict {
                        key: KeyName::Phone,
                        candidate_id: Some(id),
                        holder_line: None,
                    },
                ],
                candidate_id: None,
                holder_line: None,
            }],
            warnings: Vec::new(),
            matched_on: Vec::new(),
            target_candidate_id: Some(id),
            target_line: None,
        };
        assert_eq!(plan.candidate_ids(), [id.as_uuid()]);
    }
}

/// Why a batch ended as `failed` (§5.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatchFailure {
    File(FileError),
    PermissionRevoked,
    JobFailed,
}

impl BatchFailure {
    pub fn code(self) -> &'static str {
        match self {
            Self::File(error) => error.code(),
            Self::PermissionRevoked => "permission_revoked",
            Self::JobFailed => "job_failed",
        }
    }
}

/// A batch as stored (§5.1). Every member that holds file content is `None` once purged.
#[derive(Debug, Clone, PartialEq)]
pub struct Batch {
    pub id: ImportBatchId,
    pub business_unit_id: BusinessUnitId,
    pub status: BatchStatus,
    pub format: Option<Format>,
    pub encoding: Option<Encoding>,
    pub delimiter: Option<Delimiter>,
    pub object_key: Option<String>,
    pub size_bytes: Option<u64>,
    pub file_digest: Vec<u8>,
    pub mapping_digest: Option<Vec<u8>>,
    pub row_count: Option<u64>,
    pub processed_rows: u64,
    pub columns: Option<Vec<BatchColumn>>,
    pub suggested_mapping: Option<BTreeMap<Target, u32>>,
    pub mapping: Option<Mapping>,
    pub mapping_revision: i32,
    pub preview_revision: Option<i32>,
    pub summary: Summary,
    pub stop_requested_at: Option<Timestamp>,
    pub failure_code: Option<String>,
    pub confirmation_version: Option<i32>,
    pub created_by: UserId,
    pub committed_by: Option<UserId>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub committed_at: Option<Timestamp>,
    pub finished_at: Option<Timestamp>,
    pub expires_at: Timestamp,
    pub purged_at: Option<Timestamp>,
}

impl Batch {
    pub fn available_actions(&self) -> Vec<AvailableAction> {
        self.status.available_actions(
            self.preview_revision == Some(self.mapping_revision),
            self.stop_requested_at.is_some(),
        )
    }
}

/// The commit's decision for one row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowOutcome {
    pub action: CommittedAction,
    pub errors: Vec<RowError>,
    pub warnings: Vec<RowWarning>,
    /// What the row created or joined.
    pub candidate_id: Option<CandidateId>,
    pub application_id: Option<ApplicationId>,
    pub applications_added: u32,
    pub keys_added: u32,
}

impl RowOutcome {
    /// Every candidate the outcome names as result or conflict.
    pub fn candidate_ids(&self) -> Vec<Uuid> {
        named(&self.errors, self.candidate_id)
    }
}

/// A row as stored (§5.2). `values` is `None` once purged.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub id: ImportRowId,
    pub line: u64,
    pub values: Option<RowValues>,
    pub preview_action: RowAction,
    pub preview_errors: Vec<RowError>,
    pub preview_warnings: Vec<RowWarning>,
    pub matched_on: Vec<KeyName>,
    pub skip_reason: Option<SkipReason>,
    pub target_candidate_id: Option<CandidateId>,
    pub target_line: Option<u64>,
    pub committed_action: Option<CommittedAction>,
    pub committed_errors: Vec<RowError>,
    pub committed_warnings: Vec<RowWarning>,
    pub candidate_id: Option<CandidateId>,
    pub application_id: Option<ApplicationId>,
    /// The job of `application_id`, which stays after `values` are deleted.
    pub job_id: Option<JobId>,
}

impl Row {
    /// Whether the commit refused the row because the data moved after the preview.
    pub fn changed_since_preview(&self) -> bool {
        self.committed_errors
            .iter()
            .any(|error| error.code == RowErrorCode::PreviewChanged)
    }
}
