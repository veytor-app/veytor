//! The migration importer's operations (migration importer spec §§7.3 and 7.5, ADR 0024). Each
//! one needs `imports.manage`, which no API key or MCP key holds. A batch belongs to one business
//! unit, and another unit's or organization's ID answers `404`. Nothing here logs a byte of a
//! file, a header or a value of it.

use std::sync::Arc;

use ats_core::auth::permissions::UnitPermission;
use ats_core::fast_apply::upload::{UPLOAD_WAIT, UploadError};
use ats_core::ids::{ImportBatchId, UserId};
use ats_core::imports::commit::{self, Confirmation, Requested};
use ats_core::imports::intake::{self, Created, MAX_FILE_BYTES, MAX_OPEN_BATCHES, NewImport};
use ats_core::imports::jobs::{self, ImportJob};
use ats_core::imports::model::{Batch, BatchStatus, Mapping, MappingCode};
use ats_core::imports::reader::{Dialect, Format, ReadError};
use ats_core::imports::{self, MappingContext, MappingIssue, check_mapping, load_unit_rules};
use ats_core::privacy::audit::TraceId;
use ats_core::repo::imports as store;
use ats_core::storage::{ObjectKey, ObjectStore, StorageError};
use axum::Extension;
use axum::Json;
use axum::extract::multipart::{MultipartError, MultipartRejection};
use axum::extract::rejection::QueryRejection;
use axum::extract::{FromRequest, Multipart, Path, Query, Request, State};
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use jiff::Timestamp;
use serde::Deserialize;
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::sync::OwnedSemaphorePermit;
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::BusinessUnitScope;
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use crate::import_contract::{
    CommitImport, ImportBatch, ImportBatchPage, ImportColumnValue, ImportColumnValues,
    ImportUpload, PutImportMapping,
};
use crate::request_id::RequestId;
use crate::routes::auth::trace_id;

/// The body limit of an upload: the file and the multipart framing around it. The file itself is
/// checked against [`MAX_FILE_BYTES`].
pub(crate) const MAX_UPLOAD_BODY_BYTES: usize = MAX_FILE_BYTES + 64 * 1024;

/// The files one process parses at once (ADR 0024 A4).
pub(crate) const PARSE_PERMITS: usize = 2;

const DEFAULT_LIMIT: u32 = 20;
const MAX_LIMIT: u32 = 100;

/// Every response of the importer, refusals too, is private.
pub(crate) async fn private_no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    response
}

/// The signed-in user who may import into the unit.
fn importer(scope: &BusinessUnitScope) -> Result<UserId, ApiError> {
    scope
        .ctx
        .require_in(scope.business_unit.id, UnitPermission::ImportsManage)?;
    scope.ctx.user_id().ok_or(ApiError::Forbidden)
}

fn batch_id(raw: &str) -> Result<ImportBatchId, ApiError> {
    Uuid::parse_str(raw)
        .map(ImportBatchId::from_uuid)
        .map_err(|_| ApiError::NotFound)
}

/// A stored value in its wire type. The two share their serde names.
fn recode<T: DeserializeOwned>(value: impl Serialize) -> Result<T, ApiError> {
    serde_json::to_value(value)
        .and_then(serde_json::from_value)
        .map_err(|_| ApiError::internal("an import value does not fit its contract"))
}

fn answer(batch: Batch) -> Result<ImportBatch, ApiError> {
    let time = |at: Option<Timestamp>| at.map(|at| at.to_string());
    Ok(ImportBatch {
        id: batch.id.as_uuid(),
        status: recode(batch.status)?,
        format: recode(batch.format)?,
        encoding: recode(batch.encoding)?,
        delimiter: recode(batch.delimiter)?,
        size_bytes: batch.size_bytes,
        row_count: batch.row_count,
        processed_rows: batch.processed_rows,
        columns: recode(&batch.columns)?,
        suggested_mapping: recode(&batch.suggested_mapping)?,
        mapping: recode(&batch.mapping)?,
        mapping_revision: batch.mapping_revision,
        preview_revision: batch.preview_revision,
        summary: recode(&batch.summary)?,
        failure_code: recode(&batch.failure_code)?,
        created_by: batch.created_by.as_uuid(),
        committed_by: batch.committed_by.map(UserId::as_uuid),
        confirmation_version: batch.confirmation_version,
        created_at: batch.created_at.to_string(),
        committed_at: time(batch.committed_at),
        finished_at: time(batch.finished_at),
        expires_at: batch.expires_at.to_string(),
        purged_at: time(batch.purged_at),
        available_actions: recode(batch.available_actions())?,
    })
}

async fn found(
    tx: &mut ats_core::tenancy::TenantTx,
    scope: &BusinessUnitScope,
    id: ImportBatchId,
) -> Result<Batch, ApiError> {
    store::get(tx, scope.business_unit.id, id)
        .await?
        .ok_or(ApiError::NotFound)
}

async fn read_batch(scope: &BusinessUnitScope, id: ImportBatchId) -> Result<Batch, ApiError> {
    let mut tx = scope.ctx.tenant_read_snapshot().await?;
    let batch = found(&mut tx, scope, id).await?;
    tx.commit().await?;
    Ok(batch)
}

#[derive(Debug, thiserror::Error)]
#[error("object storage is not configured")]
struct StorageNotConfigured;

fn objects(state: &AppState) -> Result<Arc<dyn ObjectStore>, ApiError> {
    Ok(state
        .storage
        .as_ref()
        .ok_or_else(|| ApiError::service_unavailable(StorageNotConfigured))?
        .store())
}

async fn parse_permit(state: &AppState) -> Result<OwnedSemaphorePermit, ApiError> {
    tokio::time::timeout(
        UPLOAD_WAIT,
        Arc::clone(&state.import_parsing).acquire_owned(),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .ok_or_else(|| ApiError::service_unavailable("too many import files are being read"))
}

/// The bytes of the only part, `file`. The browser's file name is never read.
async fn read_file(mut multipart: Multipart) -> Result<Vec<u8>, ApiError> {
    let failed = |error: MultipartError| {
        if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
            ApiError::PayloadTooLarge
        } else {
            ApiError::MalformedRequest
        }
    };
    let parts = || {
        ApiError::Validation(vec![FieldError::with_code(
            "",
            "multipart.parts",
            "Send one `file` part.",
        )])
    };
    let mut file = None;
    while let Some(field) = multipart.next_field().await.map_err(failed)? {
        if field.name() != Some("file") || file.is_some() {
            return Err(parts());
        }
        file = Some(Vec::from(field.bytes().await.map_err(failed)?));
    }
    file.ok_or_else(parts)
}

/// Upload a file to import.
///
/// The whole file is checked before an import exists.
#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/imports", tag = "imports",
    operation_id = "createImport",
    params(("business_unit_id" = String, Path, description = "The business unit.")),
    request_body(content = ImportUpload, content_type = "multipart/form-data"),
    responses(
        (status = 201, headers(("Cache-Control" = String, description = "private, no-store")), description = "The batch, in `inspecting`.", body = ImportBatch),
        (status = 401, headers(("Cache-Control" = String, description = "private, no-store")), description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, headers(("Cache-Control" = String, description = "private, no-store")), description = "Forbidden, or CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, headers(("Cache-Control" = String, description = "private, no-store")), description = "Not Found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, headers(("Cache-Control" = String, description = "private, no-store")), description = "`import-limit`: the unit has 10 batches that are not terminal.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 413, headers(("Cache-Control" = String, description = "private, no-store")), description = "Payload Too Large.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, headers(("Cache-Control" = String, description = "private, no-store")), description = "Unsupported File, with the file-level `code`; or Validation Failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, headers(("Cache-Control" = String, description = "private, no-store")), description = "Rate Limited.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, headers(("Cache-Control" = String, description = "private, no-store")), description = "Storage is unavailable, or too many uploads run.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 500, headers(("Cache-Control" = String, description = "private, no-store")), description = "Internal Error: the server could not complete the request.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn create_import(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    request: Request,
) -> Result<impl IntoResponse, ApiError> {
    let user = importer(&scope)?;
    let unit = scope.business_unit.id;
    // Before the body is read.
    let mut tx = scope.ctx.tenant_read_snapshot().await?;
    let open = store::open_count(&mut tx, unit).await?;
    tx.commit().await?;
    if open >= MAX_OPEN_BATCHES {
        return Err(ApiError::ImportLimit);
    }
    let multipart =
        Multipart::from_request(request, &state)
            .await
            .map_err(|error: MultipartRejection| {
                if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
                    ApiError::PayloadTooLarge
                } else {
                    ApiError::UnsupportedMediaType
                }
            })?;
    let bytes = read_file(multipart).await?;
    if bytes.len() > MAX_FILE_BYTES {
        return Err(ApiError::PayloadTooLarge);
    }
    let objects = objects(&state)?;
    let permit = parse_permit(&state).await?;
    let (bytes, format) = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let format: Result<Format, _> = intake::check_file(&bytes);
        (bytes, format)
    })
    .await
    .map_err(|_| ApiError::internal("checking an import file failed"))?;
    let format = format.map_err(|error| ApiError::UnsupportedImportFile { code: error.code() })?;

    let organization = scope.ctx.organization_id;
    let file_digest = state.digest_keys.import_file(organization, &bytes);
    let Some(permit) = state
        .upload_admission
        .acquire_staff(organization, UPLOAD_WAIT)
        .await
    else {
        return Err(ApiError::service_unavailable("the upload limit is full"));
    };
    let pool = state.pool.clone();
    let clock = Arc::clone(&state.clock);
    // The task owns the permit: a client that goes away does not free the place before the
    // write ends (ADR 0014 A5).
    let staged = tokio::spawn(async move {
        let _permit = permit;
        intake::stage(
            &pool,
            objects.as_ref(),
            organization,
            unit,
            &bytes,
            format,
            clock.as_ref(),
        )
        .await
    })
    .await
    .map_err(|_| ApiError::service_unavailable("the upload did not finish"))?
    .map_err(|error| match error {
        UploadError::Db(error) => ApiError::from(error),
        // A store with a lower limit than the importer's.
        UploadError::Storage(StorageError::TooLarge { .. }) => ApiError::PayloadTooLarge,
        UploadError::Storage(error) => ApiError::from(error),
    })?;

    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let new = NewImport {
        unit,
        staged: &staged,
        file_digest,
        created_by: user,
        created_at: state.clock.now(),
    };
    let id = match intake::create(&mut tx, &new).await? {
        Created::Created(id) => id,
        Created::Limit => return Err(ApiError::ImportLimit),
        Created::Lost => return Err(ApiError::service_unavailable("the upload was swept")),
    };
    let batch = found(&mut tx, &scope, id).await?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    Ok((StatusCode::CREATED, Json(answer(batch)?)))
}

#[derive(Debug, Deserialize)]
pub struct ListImports {
    cursor: Option<String>,
    limit: Option<u32>,
}

fn invalid_query(pointer: &'static str) -> ApiError {
    ApiError::Validation(vec![FieldError::new(pointer, "This value is not valid.")])
}

fn encode_cursor(batch: &Batch) -> String {
    format!(
        "{}.{}",
        batch.created_at.as_microsecond(),
        batch.id.as_uuid()
    )
}

fn decode_cursor(cursor: &str) -> Option<(Timestamp, ImportBatchId)> {
    let (at, id) = cursor.split_once('.')?;
    Some((
        Timestamp::from_microsecond(at.parse().ok()?).ok()?,
        ImportBatchId::from_uuid(Uuid::parse_str(id).ok()?),
    ))
}

/// List the imports of a business unit, newest first.
#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/imports", tag = "imports",
    operation_id = "listImports",
    params(
        ("business_unit_id" = String, Path, description = "The business unit."),
        ("cursor" = Option<String>, Query, description = "From `next_cursor`."),
        ("limit" = Option<u32>, Query, minimum = 1, maximum = 100, description = "20 when absent."),
    ),
    responses(
        (status = 200, headers(("Cache-Control" = String, description = "private, no-store")), description = "A page of batches.", body = ImportBatchPage),
        (status = 401, headers(("Cache-Control" = String, description = "private, no-store")), description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, headers(("Cache-Control" = String, description = "private, no-store")), description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, headers(("Cache-Control" = String, description = "private, no-store")), description = "Not Found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, headers(("Cache-Control" = String, description = "private, no-store")), description = "Validation Failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 500, headers(("Cache-Control" = String, description = "private, no-store")), description = "Internal Error: the server could not complete the request.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn list_imports(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    query: Result<Query<ListImports>, QueryRejection>,
) -> Result<impl IntoResponse, ApiError> {
    let _ = state;
    importer(&scope)?;
    let Query(query) = query.map_err(|_| invalid_query("/limit"))?;
    let limit = query.limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(invalid_query("/limit"));
    }
    let after = query
        .cursor
        .as_deref()
        .map(|cursor| decode_cursor(cursor).ok_or_else(|| invalid_query("/cursor")))
        .transpose()?;
    let mut tx = scope.ctx.tenant_read_snapshot().await?;
    let mut batches = store::list(&mut tx, scope.business_unit.id, after, limit + 1).await?;
    tx.commit().await?;
    let more = batches.len() > limit as usize;
    batches.truncate(limit as usize);
    let next_cursor = batches.last().filter(|_| more).map(encode_cursor);
    Ok(Json(ImportBatchPage {
        items: batches.into_iter().map(answer).collect::<Result<_, _>>()?,
        next_cursor,
    }))
}

/// Read an import.
#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/imports/{import_id}", tag = "imports",
    operation_id = "getImport",
    params(
        ("business_unit_id" = String, Path, description = "The business unit."),
        ("import_id" = String, Path, description = "The import."),
    ),
    responses(
        (status = 200, headers(("Cache-Control" = String, description = "private, no-store")), description = "The batch.", body = ImportBatch),
        (status = 401, headers(("Cache-Control" = String, description = "private, no-store")), description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, headers(("Cache-Control" = String, description = "private, no-store")), description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, headers(("Cache-Control" = String, description = "private, no-store")), description = "Not Found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 500, headers(("Cache-Control" = String, description = "private, no-store")), description = "Internal Error: the server could not complete the request.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_import(
    scope: BusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,
) -> Result<impl IntoResponse, ApiError> {
    importer(&scope)?;
    let batch = read_batch(&scope, batch_id(&raw)?).await?;
    Ok(Json(answer(batch)?))
}

#[derive(Debug, Deserialize)]
pub struct ColumnQuery {
    column: u32,
    within_column: Option<u32>,
}

/// The distinct values of a column, most frequent first.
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
        (status = 200, headers(("Cache-Control" = String, description = "private, no-store")), description = "The values.", body = ImportColumnValues),
        (status = 401, headers(("Cache-Control" = String, description = "private, no-store")), description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, headers(("Cache-Control" = String, description = "private, no-store")), description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, headers(("Cache-Control" = String, description = "private, no-store")), description = "Not Found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, headers(("Cache-Control" = String, description = "private, no-store")), description = "`import-state-conflict`.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, headers(("Cache-Control" = String, description = "private, no-store")), description = "`import-purged`: the file content was deleted.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, headers(("Cache-Control" = String, description = "private, no-store")), description = "Validation Failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 500, headers(("Cache-Control" = String, description = "private, no-store")), description = "Internal Error: the server could not complete the request.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_import_column_values(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,
    query: Result<Query<ColumnQuery>, QueryRejection>,
) -> Result<impl IntoResponse, ApiError> {
    importer(&scope)?;
    let id = batch_id(&raw)?;
    let batch = read_batch(&scope, id).await?;
    let Query(query) = query.map_err(|_| invalid_query("/column"))?;
    if batch.purged_at.is_some() {
        return Err(ApiError::ImportPurged);
    }
    let conflict = || ApiError::ImportStateConflict {
        status: batch.status,
    };
    if batch.status == BatchStatus::Inspecting {
        return Err(conflict());
    }
    let (Some(format), Some(columns), Some(key)) =
        (batch.format, &batch.columns, &batch.object_key)
    else {
        return Err(conflict());
    };
    let index = |value: u32, pointer| {
        usize::try_from(value)
            .ok()
            .filter(|index| *index < columns.len())
            .ok_or_else(|| invalid_query(pointer))
    };
    let column = index(query.column, "/column")?;
    let within = query
        .within_column
        .map(|within| index(within, "/within_column"))
        .transpose()?;
    let dialect = Dialect {
        format,
        encoding: batch.encoding,
        delimiter: batch.delimiter,
    };
    let key = ObjectKey::parse_stored(key)
        .map_err(|_| ApiError::internal("an import batch holds a malformed object key"))?;
    let permit = parse_permit(&state).await?;
    let content = match objects(&state)?.get(&key).await {
        Ok(content) => content,
        // Deleted since the batch was read.
        Err(StorageError::NotFound) => return Err(ApiError::ImportPurged),
        Err(error) => return Err(error.into()),
    };
    let values = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        imports::column_values(&content.bytes, dialect, column, within)
    })
    .await
    .map_err(|_| ApiError::internal("reading an import file failed"))?
    .map_err(|error| match error {
        ReadError::File(error) => ApiError::UnsupportedImportFile { code: error.code() },
        ReadError::Source(_) => ApiError::internal("an import file could not be read"),
    })?;
    Ok(Json(ImportColumnValues {
        items: values
            .items
            .into_iter()
            .map(|item| ImportColumnValue {
                value: item.value,
                within_value: item.within_value,
                rows: item.rows,
                first_line: item.first_line,
            })
            .collect(),
        truncated: values.truncated,
    }))
}

fn mapping_message(code: &str) -> &'static str {
    match MappingCode::parse(code) {
        Some(MappingCode::IdentityKeyRequired) => {
            "Map at least one of email, phone, tax ID and LinkedIn URL."
        }
        Some(MappingCode::NameRequired) => "Map the full name, or a first or a last name.",
        Some(MappingCode::NameConflict) => "Map the full name or its parts, not both.",
        Some(MappingCode::StageWithoutJob) => "Map the job column to map a stage.",
        Some(MappingCode::TaxIdUnsupported) => "The default country has no tax ID of a person.",
        Some(MappingCode::UnknownJob) => "Choose a job of this business unit.",
        Some(MappingCode::UnknownStage) => "Choose a stage of the job.",
        Some(MappingCode::StageNotActive) => "Choose a stage that is not hired or rejected.",
        Some(MappingCode::ColumnReused) => "Map each column to one field only.",
        Some(MappingCode::UnknownColumn) => "Choose a column of the file.",
        None => "This value is not valid.",
    }
}

fn broken(issues: Vec<MappingIssue>) -> ApiError {
    ApiError::Validation(
        issues
            .into_iter()
            .map(|issue| {
                FieldError::with_code(
                    format!("/mapping{}", issue.pointer),
                    issue.code,
                    mapping_message(issue.code),
                )
            })
            .collect(),
    )
}

/// Whether the mapping reads the file another way than it is read now.
fn changes_parser(mapping: &Mapping, batch: &Batch) -> bool {
    mapping
        .format
        .is_some_and(|format| Some(format) != batch.format)
        || mapping
            .encoding
            .is_some_and(|encoding| Some(encoding) != batch.encoding)
        || mapping
            .delimiter
            .is_some_and(|delimiter| Some(delimiter) != batch.delimiter)
}

/// The serialization `mapping_digest` is computed over: the defaults filled in, and the format,
/// encoding and delimiter that take effect (ADR 0024 A1).
fn canonical(mapping: &Mapping, batch: &Batch, defaults: imports::Defaults) -> Vec<u8> {
    let mut canonical = mapping.clone();
    canonical.format = mapping.format.or(batch.format);
    canonical.encoding = mapping.encoding.or(batch.encoding);
    canonical.delimiter = mapping.delimiter.or(batch.delimiter);
    canonical.defaults.country_code = Some(defaults.country.as_str().to_owned());
    canonical.defaults.locale = Some(defaults.locale.as_str().to_owned());
    canonical.defaults.date_format = Some(defaults.date_format);
    // Its maps are sorted, and nothing in it can fail to serialize.
    serde_json::to_vec(&canonical).unwrap_or_default()
}

/// Map the file's columns and values.
///
/// Changing the format, encoding or delimiter reads the file again. Any other mapping starts the
/// dry run.
#[utoipa::path(
    put, path = "/v1/business-units/{business_unit_id}/imports/{import_id}/mapping", tag = "imports",
    operation_id = "putImportMapping",
    params(
        ("business_unit_id" = String, Path, description = "The business unit."),
        ("import_id" = String, Path, description = "The import."),
    ),
    request_body = PutImportMapping,
    responses(
        (status = 202, headers(("Cache-Control" = String, description = "private, no-store")), description = "The batch, in `validating`, or `inspecting` for a parser override.", body = ImportBatch),
        (status = 401, headers(("Cache-Control" = String, description = "private, no-store")), description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, headers(("Cache-Control" = String, description = "private, no-store")), description = "Forbidden, or CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, headers(("Cache-Control" = String, description = "private, no-store")), description = "Not Found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, headers(("Cache-Control" = String, description = "private, no-store")), description = "`import-state-conflict`.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, headers(("Cache-Control" = String, description = "private, no-store")), description = "`import-purged`.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, headers(("Cache-Control" = String, description = "private, no-store")), description = "Validation Failed, one `errors` entry for each broken mapping rule.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 500, headers(("Cache-Control" = String, description = "private, no-store")), description = "Internal Error: the server could not complete the request.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn put_import_mapping(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,
    ApiJson(body): ApiJson<PutImportMapping>,
) -> Result<impl IntoResponse, ApiError> {
    importer(&scope)?;
    let id = batch_id(&raw)?;
    let unit = scope.business_unit.id;
    let mapping: Mapping = serde_json::to_value(&body.mapping)
        .and_then(serde_json::from_value)
        .map_err(|_| {
            ApiError::Validation(vec![FieldError::new(
                "/mapping/values/stage",
                "Name each job by its ID.",
            )])
        })?;
    let expected = body.expected_mapping_revision;

    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let batch = found(&mut tx, &scope, id).await?;
    let conflict = ApiError::ImportStateConflict {
        status: batch.status,
    };
    if batch.purged_at.is_some() {
        return Err(ApiError::ImportPurged);
    }
    if !matches!(
        batch.status,
        BatchStatus::NeedsMapping | BatchStatus::Validating | BatchStatus::Previewed
    ) || batch.mapping_revision != expected
    {
        return Err(conflict);
    }
    let organization = scope.ctx.organization_id;
    let code_channel = state.extensions.code_channel.is_configured(organization);
    let rules = load_unit_rules(&mut tx, unit, &mapping, code_channel)
        .await?
        .ok_or(ApiError::NotFound)?;
    // A request that only reads the file another way maps nothing yet.
    let parser_only = mapping.fields.is_empty()
        && (mapping.format.is_some() || mapping.encoding.is_some() || mapping.delimiter.is_some());
    let reinspect = parser_only || changes_parser(&mapping, &batch);
    if !reinspect {
        let issues = check_mapping(
            &mapping,
            &MappingContext {
                unit_country: rules.country,
                column_count: batch.columns.as_ref().map_or(0, Vec::len),
                jobs: &rules.jobs,
            },
        );
        if !issues.is_empty() {
            return Err(broken(issues));
        }
    }
    let defaults = imports::effective_defaults(&mapping.defaults, rules.country);
    let digest = state
        .digest_keys
        .import_mapping(organization, &canonical(&mapping, &batch, defaults));
    let now = state.clock.now();
    if !store::save_mapping(
        &mut tx, unit, id, expected, &mapping, &digest, reinspect, now,
    )
    .await?
    {
        return Err(conflict);
    }
    let job = ImportJob {
        organization_id: organization.as_uuid(),
        batch_id: id.as_uuid(),
        revision: expected + 1,
    };
    if reinspect {
        jobs::enqueue_inspect(&mut tx, job).await?;
    } else {
        jobs::enqueue_dry_run(&mut tx, job).await?;
    }
    let batch = found(&mut tx, &scope, id).await?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    Ok((StatusCode::ACCEPTED, Json(answer(batch)?)))
}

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
        (status = 202, headers(("Cache-Control" = String, description = "private, no-store")), description = "The batch, in `committing`.", body = ImportBatch),
        (status = 401, headers(("Cache-Control" = String, description = "private, no-store")), description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, headers(("Cache-Control" = String, description = "private, no-store")), description = "Forbidden: it also needs `candidates.manage` and `applications.manage`; or CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, headers(("Cache-Control" = String, description = "private, no-store")), description = "Not Found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, headers(("Cache-Control" = String, description = "private, no-store")), description = "`import-state-conflict`, or `import-in-progress` naming the batch of the unit that is committing.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, headers(("Cache-Control" = String, description = "private, no-store")), description = "Validation Failed: `import.confirmation_required` or `import.nothing_to_commit`.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 500, headers(("Cache-Control" = String, description = "private, no-store")), description = "Internal Error: the server could not complete the request.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn commit_import(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    scope: BusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,
    ApiJson(request): ApiJson<CommitImport>,
) -> Result<impl IntoResponse, ApiError> {
    let by = importer(&scope)?;
    let unit = scope.business_unit.id;
    for permission in [
        UnitPermission::CandidatesManage,
        UnitPermission::ApplicationsManage,
    ] {
        scope.ctx.require_in(unit, permission)?;
    }
    let id = batch_id(&raw)?;
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let confirmation = Confirmation {
        batch: id,
        expected_preview_revision: request.expected_preview_revision,
        confirmation_version: request.confirmation_version,
        by,
        trace_id: TraceId::parse(trace_id(&request_id)),
        at: state.clock.now(),
    };
    let refused = |code, message| {
        ApiError::Validation(vec![FieldError::with_code(
            "/confirmation_version",
            code,
            message,
        )])
    };
    match commit::request(&mut tx, unit, confirmation).await? {
        Requested::Started => {}
        Requested::ConfirmationRequired => {
            return Err(refused(
                "import.confirmation_required",
                "Confirm the current text before the import.",
            ));
        }
        Requested::NothingToCommit => {
            return Err(refused(
                "import.nothing_to_commit",
                "This preview creates and merges nothing.",
            ));
        }
        Requested::NotFound => return Err(ApiError::NotFound),
        Requested::Stale(status) => return Err(ApiError::ImportStateConflict { status }),
        Requested::InProgress => {
            drop(tx);
            let mut tx = scope.ctx.tenant_tx().await?;
            let running = store::committing(&mut tx, unit).await?;
            tx.commit().await?;
            return Err(match running {
                Some(running) => ApiError::ImportInProgress {
                    import_id: running.as_uuid(),
                },
                // It ended between the two reads: the caller may confirm again.
                None => ApiError::ImportStateConflict {
                    status: BatchStatus::Previewed,
                },
            });
        }
    }
    let batch = found(&mut tx, &scope, id).await?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    Ok((StatusCode::ACCEPTED, Json(answer(batch)?)))
}

/// Cancel an import, or stop one that is committing.
///
/// Cancelling deletes the file content.
#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/imports/{import_id}/cancel", tag = "imports",
    operation_id = "cancelImport",
    params(
        ("business_unit_id" = String, Path, description = "The business unit."),
        ("import_id" = String, Path, description = "The import."),
    ),
    responses(
        (status = 200, headers(("Cache-Control" = String, description = "private, no-store")), description = "The batch: `cancelled`, or committing with a stop requested.", body = ImportBatch),
        (status = 401, headers(("Cache-Control" = String, description = "private, no-store")), description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, headers(("Cache-Control" = String, description = "private, no-store")), description = "Forbidden, or CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, headers(("Cache-Control" = String, description = "private, no-store")), description = "Not Found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, headers(("Cache-Control" = String, description = "private, no-store")), description = "`import-state-conflict`: the batch is terminal.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 500, headers(("Cache-Control" = String, description = "private, no-store")), description = "Internal Error: the server could not complete the request.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn cancel_import(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,
) -> Result<impl IntoResponse, ApiError> {
    importer(&scope)?;
    let id = batch_id(&raw)?;
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    // Under the lock, so no job moves the batch between the read and the change.
    let batch = store::lock(&mut tx, scope.business_unit.id, id)
        .await?
        .ok_or(ApiError::NotFound)?;
    let now = state.clock.now();
    let done = match batch.status {
        BatchStatus::Committing => {
            store::request_stop(&mut tx, scope.business_unit.id, id, now).await?
        }
        status if status.is_terminal() => false,
        _ => imports::finish(&mut tx, &batch, BatchStatus::Cancelled, None, now).await?,
    };
    if !done {
        return Err(ApiError::ImportStateConflict {
            status: batch.status,
        });
    }
    let batch = found(&mut tx, &scope, id).await?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    Ok(Json(answer(batch)?))
}
