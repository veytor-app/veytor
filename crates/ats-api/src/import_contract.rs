//! Migration importer contracts (migration importer spec §§7.3, 7.4 and 7.6), published for
//! clients before the handlers ship. No operation here is served. Every one needs
//! `imports.manage`, and every response, successful or not, sends
//! `Cache-Control: private, no-store`.

#![allow(dead_code)] // The stubs only carry their documentation.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};
use utoipa::openapi::header::HeaderBuilder;
use utoipa::openapi::schema::SchemaType;
use utoipa::openapi::{ObjectBuilder, RefOr, SchemaFormat, Type};
use utoipa::{OpenApi, ToSchema};
use uuid::Uuid;

use crate::error::ProblemDetails;

macro_rules! names {
    ($($(#[$meta:meta])* $name:ident { $($variant:ident => $text:literal,)+ })+) => {$(
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, ToSchema)]
        pub enum $name {
            $(#[serde(rename = $text)] #[schema(rename = $text)] $variant,)+
        }
    )+};
}

names! {
    ImportStatus {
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
    ImportFormat { Csv => "csv", Json => "json", }
    ImportEncoding { Utf8 => "utf-8", Windows1252 => "windows-1252", }
    ImportDelimiter { Comma => ",", Semicolon => ";", Tab => "\t", Pipe => "|", }
    ImportDateFormat {
        YearMonthDay => "YYYY-MM-DD",
        DayMonthYear => "DD/MM/YYYY",
        MonthDayYear => "MM/DD/YYYY",
    }
    ImportAvailableAction {
        EditMapping => "edit_mapping",
        DownloadErrors => "download_errors",
        Cancel => "cancel",
        Commit => "commit",
        Stop => "stop",
    }
    ImportRowAction { Create => "create", Merge => "merge", Skip => "skip", Error => "error", }
    ImportCommittedAction {
        Created => "created",
        Merged => "merged",
        Skipped => "skipped",
        Error => "error",
    }
    ImportSkipReason { AlreadyImported => "already_imported", NoChange => "no_change", }
    ImportKey {
        Email => "email",
        Phone => "phone",
        TaxId => "tax_id",
        LinkedinUrl => "linkedin_url",
    }
    ImportTarget {
        FullName => "full_name",
        FirstName => "first_name",
        LastName => "last_name",
        Email => "email",
        Phone => "phone",
        CountryCode => "country_code",
        Locale => "locale",
        TaxId => "tax_id",
        LinkedinUrl => "linkedin_url",
        LastActivityOn => "last_activity_on",
        Job => "job",
        Stage => "stage",
    }
    ImportRowErrorCode {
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
    ImportRowWarningCode {
        FullNameDiffers => "full_name_differs",
        EmailDiffers => "email_differs",
        PhoneDiffers => "phone_differs",
        TaxIdDiffers => "tax_id_differs",
        LinkedinUrlDiffers => "linkedin_url_differs",
        CountryCodeDiffers => "country_code_differs",
        LocaleDiffers => "locale_differs",
        StageDiffers => "stage_differs",
    }
    /// The codes in the `errors` of a `422 validation-failed` mapping (§6.2).
    ImportMappingCode {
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
    /// The codes in the `errors` of a `422 validation-failed` commit (§7.6).
    ImportCommitCode {
        ConfirmationRequired => "import.confirmation_required",
        NothingToCommit => "import.nothing_to_commit",
    }
    /// Why a batch is `failed` (§5.1).
    ImportFailureCode {
        Unreadable => "file.unreadable",
        NotAnArray => "file.not_an_array",
        DuplicateMember => "file.duplicate_member",
        JsonMemberLimit => "file.json_member_limit",
        NoHeader => "file.no_header",
        TooManyRows => "file.too_many_rows",
        TooManyColumns => "file.too_many_columns",
        CellTooLong => "file.cell_too_long",
        NestedTooDeep => "file.nested_too_deep",
        PermissionRevoked => "permission_revoked",
        JobFailed => "job_failed",
    }
}

#[derive(ToSchema)]
pub struct ImportUpload {
    /// A CSV or JSON file of at most 25 MiB. Its name is discarded.
    #[schema(value_type = String, format = Binary)]
    pub file: Vec<u8>,
}

/// Target to column index.
#[derive(Clone, Debug, Default, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ImportFields {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub full_name: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub first_name: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub last_name: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub email: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub phone: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub country_code: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub locale: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub tax_id: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub linkedin_url: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub last_activity_on: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub job: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub stage: Option<u32>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ImportDefaults {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub country_code: Option<String>,
    /// `en-US` or `pt-BR`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub locale: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub date_format: Option<ImportDateFormat>,
}

#[derive(Clone, Default, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ImportValueMappings {
    /// File value to job ID; `null` imports the candidate without an application.
    #[serde(default)]
    #[schema(schema_with = job_values)]
    pub job: BTreeMap<String, Option<Uuid>>,
    /// Job ID to file value to stage ID.
    #[serde(default)]
    #[schema(value_type = BTreeMap<String, BTreeMap<String, String>>)]
    pub stage: BTreeMap<String, BTreeMap<String, Uuid>>,
}

/// The keys are file values, so `Debug` shows none of them.
impl fmt::Debug for ImportValueMappings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ImportValueMappings")
            .finish_non_exhaustive()
    }
}

fn job_values() -> utoipa::openapi::Object {
    ObjectBuilder::new()
        .additional_properties(Some(
            ObjectBuilder::new()
                .schema_type(SchemaType::from_iter([Type::String, Type::Null]))
                .format(Some(SchemaFormat::Custom("uuid".to_owned()))),
        ))
        .description(Some(
            "File value to job ID; `null` imports the candidate without an application.",
        ))
        .build()
}

#[derive(Clone, Debug, Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ImportMapping {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub format: Option<ImportFormat>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub encoding: Option<ImportEncoding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub delimiter: Option<ImportDelimiter>,
    pub fields: ImportFields,
    #[serde(default)]
    pub defaults: ImportDefaults,
    #[serde(default)]
    pub values: ImportValueMappings,
}

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PutImportMapping {
    #[schema(minimum = 0)]
    pub expected_mapping_revision: i32,
    pub mapping: ImportMapping,
}

#[derive(Deserialize, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CommitImport {
    #[schema(minimum = 0)]
    pub expected_preview_revision: i32,
    /// The version of the confirmation text the person checked (§7.6). Now `1`.
    pub confirmation_version: i32,
}

#[derive(Serialize, ToSchema)]
pub struct ImportColumn {
    pub label: String,
    #[schema(max_items = 5)]
    pub samples: Vec<String>,
}

#[derive(Serialize, ToSchema)]
pub struct ImportNoticeCounts {
    pub email: u64,
    pub phone: u64,
    pub undelivered: u64,
}

#[derive(Serialize, ToSchema)]
pub struct ImportPreviewSummary {
    pub rows: u64,
    pub create: u64,
    pub merge: u64,
    pub skip: u64,
    pub error: u64,
    pub with_warnings: u64,
    pub candidates_to_create: u64,
    pub applications_to_create: u64,
    pub keys_to_add: u64,
    pub notices: ImportNoticeCounts,
    pub key_change_notices: u64,
    /// Count by skip reason.
    pub by_skip_reason: BTreeMap<String, u64>,
    /// Count by error code.
    pub by_error_code: BTreeMap<String, u64>,
    /// Count by warning code.
    pub by_warning_code: BTreeMap<String, u64>,
}

#[derive(Serialize, ToSchema)]
pub struct ImportCommitSummary {
    pub created: u64,
    pub merged: u64,
    pub skipped: u64,
    pub error: u64,
    pub applications: u64,
    pub keys_added: u64,
}

#[derive(Serialize, ToSchema)]
pub struct ImportSummary {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub preview: Option<ImportPreviewSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub commit: Option<ImportCommitSummary>,
}

#[derive(Serialize, ToSchema)]
pub struct ImportBatch {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub status: ImportStatus,
    #[schema(required = true)]
    pub format: Option<ImportFormat>,
    #[schema(required = true)]
    pub encoding: Option<ImportEncoding>,
    #[schema(required = true)]
    pub delimiter: Option<ImportDelimiter>,
    #[schema(required = true)]
    pub size_bytes: Option<u64>,
    #[schema(required = true)]
    pub row_count: Option<u64>,
    pub processed_rows: u64,
    /// `null` before inspection and after the file content is deleted.
    #[schema(required = true)]
    pub columns: Option<Vec<ImportColumn>>,
    #[schema(required = true)]
    pub suggested_mapping: Option<ImportFields>,
    #[schema(required = true)]
    pub mapping: Option<ImportMapping>,
    pub mapping_revision: i32,
    #[schema(required = true)]
    pub preview_revision: Option<i32>,
    pub summary: ImportSummary,
    #[schema(required = true)]
    pub failure_code: Option<ImportFailureCode>,
    #[schema(value_type = String, format = "uuid")]
    pub created_by: Uuid,
    #[schema(value_type = Option<String>, format = "uuid", required = true)]
    pub committed_by: Option<Uuid>,
    #[schema(required = true)]
    pub confirmation_version: Option<i32>,
    #[schema(format = DateTime)]
    pub created_at: String,
    #[schema(required = true, format = DateTime)]
    pub committed_at: Option<String>,
    #[schema(required = true, format = DateTime)]
    pub finished_at: Option<String>,
    #[schema(format = DateTime)]
    pub expires_at: String,
    #[schema(required = true, format = DateTime)]
    pub purged_at: Option<String>,
    pub available_actions: Vec<ImportAvailableAction>,
}

#[derive(Serialize, ToSchema)]
pub struct ImportBatchPage {
    pub items: Vec<ImportBatch>,
    #[schema(required = true)]
    pub next_cursor: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub struct ImportColumnValue {
    pub value: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub within_value: Option<String>,
    pub rows: u64,
    pub first_line: u64,
}

#[derive(Serialize, ToSchema)]
pub struct ImportColumnValues {
    /// Distinct trimmed values, most frequent first.
    #[schema(max_items = 500)]
    pub items: Vec<ImportColumnValue>,
    pub truncated: bool,
}

#[derive(Serialize, ToSchema)]
pub struct ImportKeyConflict {
    pub key: ImportKey,
    /// The candidate that holds the key. Exactly one of this and `holder_line` is set.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<String>, format = "uuid", nullable = false)]
    pub candidate_id: Option<Uuid>,
    /// The earlier line of the file that holds the key
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub holder_line: Option<u64>,
}

#[derive(Serialize, ToSchema)]
pub struct ImportRowError {
    pub code: ImportRowErrorCode,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub field: Option<ImportTarget>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    #[schema(required = false)]
    pub conflicts: Vec<ImportKeyConflict>,
    /// The holder of `candidate.phone_match_unconfirmed`. At most one of this and
    /// `holder_line` is set.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<String>, format = "uuid", nullable = false)]
    pub candidate_id: Option<Uuid>,
    /// The earlier line of the file that holds the key
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub holder_line: Option<u64>,
}

#[derive(Serialize, ToSchema)]
pub struct ImportRowWarning {
    pub code: ImportRowWarningCode,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub field: Option<ImportTarget>,
}

/// A row's mapped values. A tax ID is shown as present or not, never its value or digest.
#[derive(Serialize, ToSchema)]
pub struct ImportRowValues {
    #[schema(required = true)]
    pub full_name: Option<String>,
    #[schema(required = true)]
    pub email: Option<String>,
    #[schema(required = true)]
    pub phone: Option<String>,
    #[schema(required = true)]
    pub linkedin_url: Option<String>,
    #[schema(required = true)]
    pub country_code: Option<String>,
    #[schema(required = true)]
    pub locale: Option<String>,
    #[schema(required = true, format = Date)]
    pub last_activity_on: Option<String>,
    #[schema(value_type = Option<String>, format = "uuid", required = true)]
    pub job_id: Option<Uuid>,
    #[schema(value_type = Option<String>, format = "uuid", required = true)]
    pub stage_id: Option<Uuid>,
    pub tax_id_present: bool,
}

#[derive(Serialize, ToSchema)]
pub struct ImportRow {
    pub line: u64,
    pub action: ImportRowAction,
    #[schema(required = true)]
    pub skip_reason: Option<ImportSkipReason>,
    pub errors: Vec<ImportRowError>,
    pub warnings: Vec<ImportRowWarning>,
    pub matched_on: Vec<ImportKey>,
    /// `null` after the file content is deleted.
    #[schema(required = true)]
    pub values: Option<ImportRowValues>,
    #[schema(value_type = Option<String>, format = "uuid", required = true)]
    pub candidate_id: Option<Uuid>,
    #[schema(value_type = Option<String>, format = "uuid", required = true)]
    pub application_id: Option<Uuid>,
    #[schema(required = true)]
    pub committed_action: Option<ImportCommittedAction>,
    pub changed_since_preview: bool,
}

#[derive(Serialize, ToSchema)]
pub struct ImportRowPage {
    pub items: Vec<ImportRow>,
    #[schema(required = true)]
    pub next_cursor: Option<String>,
}

/// Upload a file to import.
#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/imports", tag = "imports",
    operation_id = "createImport",
    params(("business_unit_id" = String, Path, description = "The business unit.")),
    request_body(content = ImportUpload, content_type = "multipart/form-data"),
    responses(
        (status = 201, description = "The batch, in `inspecting`.", body = ImportBatch),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden, or CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "`import-limit`: the unit has 10 batches that are not terminal.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 413, description = "Payload Too Large.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Unsupported File, with the file-level `code`; or Validation Failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, description = "Rate Limited.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Storage is unavailable, or too many uploads run.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
fn create_import() {}

/// The unit's imports, newest first.
#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/imports", tag = "imports",
    operation_id = "listImports",
    params(
        ("business_unit_id" = String, Path, description = "The business unit."),
        ("cursor" = Option<String>, Query, description = "From `next_cursor`."),
        ("limit" = Option<u32>, Query, minimum = 1, maximum = 100, description = "20 when absent."),
    ),
    responses(
        (status = 200, description = "A page of batches.", body = ImportBatchPage),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
fn list_imports() {}

/// One import.
#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/imports/{import_id}", tag = "imports",
    operation_id = "getImport",
    params(
        ("business_unit_id" = String, Path, description = "The business unit."),
        ("import_id" = String, Path, description = "The import."),
    ),
    responses(
        (status = 200, description = "The batch.", body = ImportBatch),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
fn get_import() {}

/// The distinct values of a column, to map jobs and stages.
#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/imports/{import_id}/values", tag = "imports",
    operation_id = "getImportColumnValues",
    params(
        ("business_unit_id" = String, Path, description = "The business unit."),
        ("import_id" = String, Path, description = "The import."),
        ("column" = u32, Query, description = "The column index."),
        ("within_column" = Option<u32>, Query, description = "Groups the values within another column's, such as stages within jobs."),
    ),
    responses(
        (status = 200, description = "The values.", body = ImportColumnValues),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "`import-state-conflict`.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, description = "`import-purged`: the file content was deleted.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
fn get_import_column_values() {}

/// Store the mapping and compute a preview.
#[utoipa::path(
    put, path = "/v1/business-units/{business_unit_id}/imports/{import_id}/mapping", tag = "imports",
    operation_id = "putImportMapping",
    params(
        ("business_unit_id" = String, Path, description = "The business unit."),
        ("import_id" = String, Path, description = "The import."),
    ),
    request_body = PutImportMapping,
    responses(
        (status = 202, description = "The batch, in `validating`, or `inspecting` for a parser override.", body = ImportBatch),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden, or CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "`import-state-conflict`.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, description = "`import-purged`.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed, one `errors` entry for each broken mapping rule.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
fn put_import_mapping() {}

/// Cancel an import, or stop it while it commits.
#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/imports/{import_id}/cancel", tag = "imports",
    operation_id = "cancelImport",
    params(
        ("business_unit_id" = String, Path, description = "The business unit."),
        ("import_id" = String, Path, description = "The import."),
    ),
    responses(
        (status = 200, description = "The batch: `cancelled`, or committing with a stop requested.", body = ImportBatch),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden, or CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "`import-state-conflict`: the batch is terminal.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
fn cancel_import() {}

/// The rows of the preview, by line, with what the commit did.
#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/imports/{import_id}/rows", tag = "imports",
    operation_id = "listImportRows",
    params(
        ("business_unit_id" = String, Path, description = "The business unit."),
        ("import_id" = String, Path, description = "The import."),
        ("action" = Option<ImportRowAction>, Query, description = "The preview action."),
        ("has_warnings" = Option<bool>, Query, description = "Only rows with a warning."),
        ("changed_since_preview" = Option<bool>, Query, description = "Only rows the commit refused because the data changed."),
        ("cursor" = Option<String>, Query, description = "From `next_cursor`."),
        ("limit" = Option<u32>, Query, minimum = 1, maximum = 200, description = "100 when absent."),
    ),
    responses(
        (status = 200, description = "A page of rows.", body = ImportRowPage),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "`import-state-conflict`: there is no preview yet.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
fn list_import_rows() {}

/// The errors as CSV, one record per error, in the caller's locale.
#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/imports/{import_id}/errors.csv", tag = "imports",
    operation_id = "downloadImportErrors",
    params(
        ("business_unit_id" = String, Path, description = "The business unit."),
        ("import_id" = String, Path, description = "The import."),
    ),
    responses(
        (status = 200, description = "`line, field, column, code, message`, then the row's values, with a byte order mark.", body = String, content_type = "text/csv; charset=utf-8"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "`import-state-conflict`: there is no preview yet.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
fn download_import_errors() {}

/// Confirm the preview and import its rows.
#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/imports/{import_id}/commit", tag = "imports",
    operation_id = "commitImport",
    params(
        ("business_unit_id" = String, Path, description = "The business unit."),
        ("import_id" = String, Path, description = "The import."),
    ),
    request_body = CommitImport,
    responses(
        (status = 202, description = "The batch, in `committing`.", body = ImportBatch),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: it also needs `candidates.manage` and `applications.manage`; or CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "`import-state-conflict`, or `import-in-progress` naming the batch of the unit that is committing.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed: `import.confirmation_required` or `import.nothing_to_commit`.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
fn commit_import() {}

#[derive(OpenApi)]
#[openapi(
    paths(
        create_import,
        list_imports,
        get_import,
        get_import_column_values,
        put_import_mapping,
        cancel_import,
        list_import_rows,
        download_import_errors,
        commit_import,
    ),
    components(schemas(ImportMappingCode, ImportCommitCode))
)]
struct ImportContract;

/// Adds the unserved operations, marked `x-contract-only`, with the cache header on every
/// response, the internal error's included.
pub(crate) fn add_to(document: &mut utoipa::openapi::OpenApi) {
    let mut preview = ImportContract::openapi();
    let header = HeaderBuilder::new()
        .schema(ObjectBuilder::new().schema_type(Type::String))
        .description(Some("private, no-store"))
        .build();
    for path in preview.paths.paths.values_mut() {
        for operation in [&mut path.get, &mut path.put, &mut path.post]
            .into_iter()
            .flatten()
        {
            operation.extensions = Some(
                [("x-contract-only", serde_json::Value::Bool(true))]
                    .into_iter()
                    .collect(),
            );
            crate::openapi::add_internal_error(operation);
            for response in operation.responses.responses.values_mut() {
                if let RefOr::T(response) = response {
                    response
                        .headers
                        .insert("Cache-Control".to_owned(), header.clone());
                }
            }
        }
    }
    document.merge(preview);
}
