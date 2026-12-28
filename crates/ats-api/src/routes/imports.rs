//! The migration importer's operations (migration importer spec §§7.3 and 7.5, ADR 0024). Each
//! one needs `imports.manage`, which no API key or MCP key holds. A batch belongs to one business
//! unit, and another unit's or organization's ID answers `404`. Nothing here logs a byte of a
//! file, a header or a value of it.

use std::sync::Arc;
use std::time::Duration;

use ats_core::auth::permissions::UnitPermission;
use ats_core::candidates::identity::KeyKind;
use ats_core::country_packs::NoticeLocale;
use ats_core::fast_apply::upload::{Limits, Permit, UPLOAD_WAIT, UploadError};
use ats_core::ids::{ImportBatchId, UserId};
use ats_core::imports::Target;
use ats_core::imports::commit::{self, Confirmation, Requested};
use ats_core::imports::error_csv::ErrorCsv;
use ats_core::imports::intake::{self, Created, MAX_FILE_BYTES, MAX_OPEN_BATCHES, NewImport};
use ats_core::imports::jobs::{self, ImportJob};
use ats_core::imports::model::{
    Batch, BatchStatus, KeyName, Mapping, MappingCode, Row, RowAction, RowError,
};
use ats_core::imports::reader::{Dialect, Format, MAX_VALUE_CHARS, ReadError};
use ats_core::imports::{
    self, MAX_VALUES, MappingContext, MappingIssue, check_mapping, load_unit_rules,
};
use ats_core::privacy::audit::TraceId;
use ats_core::repo::imports as store;
use ats_core::storage::{ObjectKey, ObjectStore, StorageError};
use axum::Extension;
use axum::Json;
use axum::extract::multipart::{MultipartError, MultipartRejection};
use axum::extract::rejection::QueryRejection;
use axum::extract::{FromRequest, MatchedPath, Multipart, Path, Query, Request, State};
use axum::http::header::{ACCEPT_LANGUAGE, CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_TYPE};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::middleware::Next;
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
    ImportMapping, ImportRow, ImportRowAction, ImportRowPage, ImportRowValues, ImportUpload,
    ImportValueMappings, PutImportMapping,
};
use crate::request_id::RequestId;
use crate::routes::auth::trace_id;
use crate::routes::candidates::pii_field;
use crate::routes::masking::PersonMasker;

/// The body limit of an upload: the file and the multipart framing around it. The file itself is
/// checked against [`MAX_FILE_BYTES`].
pub(crate) const MAX_UPLOAD_BODY_BYTES: usize = MAX_FILE_BYTES + 64 * 1024;

/// The time a client has to send an upload (ADR 0024 A4).
const UPLOAD_READ_LIMIT: Duration = Duration::from_secs(300);

/// The files one process parses at once (ADR 0024 A4).
pub(crate) const PARSE_PERMITS: usize = 2;

/// The uploads whose bytes one process holds at once, and how many of them one organization
/// can hold (ADR 0024 A4).
pub(crate) const UPLOAD_PLACES: Limits = Limits {
    total: 4,
    per_organization: 2,
};

const DEFAULT_LIMIT: u32 = 20;
const MAX_LIMIT: u32 = 100;

/// Every response of the importer, refusals too, is private. It wraps the CSRF check, so it
/// goes around the whole router and picks the import routes by their matched path.
pub(crate) async fn private_no_store(request: Request, next: Next) -> Response {
    let imports = request
        .extensions()
        .get::<MatchedPath>()
        .is_some_and(|path| {
            path.as_str()
                .starts_with("/v1/business-units/{business_unit_id}/imports")
        });
    let mut response = next.run(request).await;
    if imports {
        response
            .headers_mut()
            .insert(CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    }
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

/// [`read_file`] with a total limit, so a slow client cannot keep its upload place.
async fn read_file_in_time(multipart: Multipart) -> Result<Vec<u8>, ApiError> {
    tokio::time::timeout(UPLOAD_READ_LIMIT, read_file(multipart))
        .await
        .map_err(|_| ApiError::service_unavailable("an import upload took too long"))?
}

/// The bytes of an upload, with the place they hold until they are dropped.
struct Upload {
    bytes: Vec<u8>,
    _place: Permit,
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
        (status = 400, headers(("Cache-Control" = String, description = "private, no-store")), description = "Malformed Request.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, headers(("Cache-Control" = String, description = "private, no-store")), description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, headers(("Cache-Control" = String, description = "private, no-store")), description = "Forbidden, or CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, headers(("Cache-Control" = String, description = "private, no-store")), description = "Not Found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, headers(("Cache-Control" = String, description = "private, no-store")), description = "`import-limit`: the unit has 10 batches that are not terminal.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 413, headers(("Cache-Control" = String, description = "private, no-store")), description = "Payload Too Large.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 415, headers(("Cache-Control" = String, description = "private, no-store")), description = "Unsupported Media Type.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, headers(("Cache-Control" = String, description = "private, no-store")), description = "Unsupported File, with the file-level `code`; or Validation Failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, headers(("Cache-Control" = String, description = "private, no-store")), description = "Rate Limited.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, headers(("Cache-Control" = String, description = "private, no-store")), description = "Storage is unavailable, too many uploads run, or the body took longer than 5 minutes.", body = ProblemDetails, content_type = "application/problem+json"),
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
    // Taken before the body is read. Whatever holds the bytes holds the place.
    let place = state
        .import_uploads
        .acquire_staff(scope.ctx.organization_id, UPLOAD_WAIT)
        .await
        .ok_or_else(|| ApiError::service_unavailable("too many import uploads run"))?;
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
    let bytes = read_file_in_time(multipart).await?;
    if bytes.len() > MAX_FILE_BYTES {
        return Err(ApiError::PayloadTooLarge);
    }
    let objects = objects(&state)?;
    let permit = parse_permit(&state).await?;
    let upload = Upload {
        bytes,
        _place: place,
    };
    let (upload, format) = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let format: Result<Format, _> = intake::check_file(&upload.bytes);
        (upload, format)
    })
    .await
    .map_err(|_| ApiError::internal("checking an import file failed"))?;
    let format = format.map_err(|error| ApiError::UnsupportedImportFile { code: error.code() })?;

    let organization = scope.ctx.organization_id;
    let file_digest = state.digest_keys.import_file(organization, &upload.bytes);
    let Some(permit) = state
        .upload_admission
        .acquire_staff(organization, UPLOAD_WAIT)
        .await
    else {
        return Err(ApiError::service_unavailable("the upload limit is full"));
    };
    let pool = state.pool.clone();
    let clock = Arc::clone(&state.clock);
    // The task owns the permit and the upload: a client that goes away does not free either
    // place before the write ends (ADR 0014 A5).
    let staged = tokio::spawn(async move {
        let _permit = permit;
        // All of it: its bytes alone would leave the place with the request.
        let upload = upload;
        intake::stage(
            &pool,
            objects.as_ref(),
            organization,
            unit,
            &upload.bytes,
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
        (status = 503, headers(("Cache-Control" = String, description = "private, no-store")), description = "Storage is unavailable, or too many files are being read.", body = ProblemDetails, content_type = "application/problem+json"),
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
    // A batch that is switched to JSON still holds those of its last reading.
    if canonical.format != Some(Format::Json) {
        canonical.encoding = mapping.encoding.or(batch.encoding);
        canonical.delimiter = mapping.delimiter.or(batch.delimiter);
    }
    canonical.defaults.country_code = Some(defaults.country.as_str().to_owned());
    canonical.defaults.locale = Some(defaults.locale.as_str().to_owned());
    canonical.defaults.date_format = Some(defaults.date_format);
    // Its maps are sorted, and nothing in it can fail to serialize.
    serde_json::to_vec(&canonical).unwrap_or_default()
}

/// The keys of the value maps are values of the file, so a pointer to a wrong type stops at
/// the map (§4).
fn without_file_values(mut error: ApiError) -> ApiError {
    if let ApiError::Validation(errors) = &mut error {
        for error in errors {
            for map in ["/mapping/values/job", "/mapping/values/stage"] {
                if error.pointer.starts_with(&format!("{map}/")) {
                    error.pointer.truncate(map.len());
                }
            }
        }
    }
    error
}

/// The value maps hold at most what `GET …/values` can return, and no value longer than a
/// file can hold. A stage job with an empty map counts as one entry. No error names a value.
fn within_value_limits(values: &ImportValueMappings) -> Result<(), ApiError> {
    let long = |value: &String| value.chars().count() > MAX_VALUE_CHARS;
    let stages: usize = values
        .stage
        .values()
        .map(|stages| stages.len().max(1))
        .sum();
    let refused = |pointer| {
        ApiError::Validation(vec![FieldError::new(
            pointer,
            "Map at most 500 values, each of at most 10000 characters.",
        )])
    };
    if values.job.len() > MAX_VALUES || values.job.keys().any(long) {
        return Err(refused("/mapping/values/job"));
    }
    if stages > MAX_VALUES || values.stage.values().flat_map(|s| s.keys()).any(long) {
        return Err(refused("/mapping/values/stage"));
    }
    Ok(())
}

/// PostgreSQL stores no NUL in a JSON document. No error names a value.
fn without_nul(mapping: &ImportMapping) -> Result<(), ApiError> {
    let nul = |value: &String| value.contains('\0');
    let values = &mapping.values;
    let defaults = &mapping.defaults;
    let found = [
        ("/mapping/values/job", values.job.keys().any(nul)),
        (
            "/mapping/values/stage",
            values.stage.values().flat_map(|s| s.keys()).any(nul),
        ),
        (
            "/mapping/defaults/country_code",
            defaults.country_code.as_ref().is_some_and(nul),
        ),
        (
            "/mapping/defaults/locale",
            defaults.locale.as_ref().is_some_and(nul),
        ),
    ]
    .into_iter()
    .find(|(_, found)| *found);
    match found {
        Some((pointer, _)) => Err(ApiError::Validation(vec![FieldError::new(
            pointer,
            "This value holds a character that is not allowed.",
        )])),
        None => Ok(()),
    }
}

/// A file value is compared after trimming, so a key with outer spaces would match no row. It is
/// refused rather than trimmed, which could make two keys one. No error names a value.
fn trimmed_value_keys(values: &ImportValueMappings) -> Result<(), ApiError> {
    let padded = |value: &String| value.trim() != value;
    let refused = |pointer| {
        ApiError::Validation(vec![FieldError::new(
            pointer,
            "Give each value without leading or trailing spaces.",
        )])
    };
    if values.job.keys().any(padded) {
        return Err(refused("/mapping/values/job"));
    }
    if values.stage.values().flat_map(|s| s.keys()).any(padded) {
        return Err(refused("/mapping/values/stage"));
    }
    Ok(())
}

/// Map the file's columns and values.
///
/// Changing the format, encoding or delimiter reads the file again. Any other mapping starts the
/// dry run. `values.job` takes at most 500 entries, `values.stage` at most 500 stage entries in
/// all (a job with an empty map counts as one), and a file value at most 10000 characters. A file
/// value with a leading or trailing space is refused.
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
        (status = 400, headers(("Cache-Control" = String, description = "private, no-store")), description = "Malformed Request.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, headers(("Cache-Control" = String, description = "private, no-store")), description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, headers(("Cache-Control" = String, description = "private, no-store")), description = "Forbidden, or CSRF Rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, headers(("Cache-Control" = String, description = "private, no-store")), description = "Not Found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, headers(("Cache-Control" = String, description = "private, no-store")), description = "`import-state-conflict`.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 410, headers(("Cache-Control" = String, description = "private, no-store")), description = "`import-purged`.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 413, headers(("Cache-Control" = String, description = "private, no-store")), description = "Payload Too Large.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 415, headers(("Cache-Control" = String, description = "private, no-store")), description = "Unsupported Media Type.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, headers(("Cache-Control" = String, description = "private, no-store")), description = "Validation Failed, one `errors` entry for each broken mapping rule.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 500, headers(("Cache-Control" = String, description = "private, no-store")), description = "Internal Error: the server could not complete the request.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn put_import_mapping(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,
    body: Result<ApiJson<PutImportMapping>, ApiError>,
) -> Result<impl IntoResponse, ApiError> {
    let ApiJson(body) = body.map_err(without_file_values)?;
    importer(&scope)?;
    let id = batch_id(&raw)?;
    within_value_limits(&body.mapping.values)?;
    without_nul(&body.mapping)?;
    trimmed_value_keys(&body.mapping.values)?;
    let unit = scope.business_unit.id;
    let mut mapping: Mapping = serde_json::to_value(&body.mapping)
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
    // JSON has neither, and the pages send back what the stored mapping holds (§6.2).
    if mapping.format.or(batch.format) == Some(Format::Json) {
        mapping.encoding = None;
        mapping.delimiter = None;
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

const DEFAULT_ROWS: u32 = 100;
const MAX_ROWS: u32 = 200;
/// Rows read at a time for the error CSV.
const CSV_PAGE: u32 = 1_000;

/// A batch whose preview belongs to its current mapping.
fn previewed(batch: &Batch) -> Result<(), ApiError> {
    if batch.preview_revision == Some(batch.mapping_revision)
        && batch.status != BatchStatus::Validating
    {
        Ok(())
    } else {
        Err(ApiError::ImportStateConflict {
            status: batch.status,
        })
    }
}

fn key_kind(key: KeyName) -> KeyKind {
    match key {
        KeyName::Email => KeyKind::Email,
        KeyName::Phone => KeyKind::Phone,
        KeyName::TaxId => KeyKind::TaxId,
        KeyName::LinkedinUrl => KeyKind::LinkedinUrl,
    }
}

/// The errors as this viewer may see them: a holder is named only when the viewer sees the key it
/// holds, as `409 candidate-key-held` answers a staff write.
fn visible(masker: &PersonMasker<'_>, reads: bool, mut errors: Vec<RowError>) -> Vec<RowError> {
    let reveals = |key: KeyName| reads && masker.reveals(pii_field(key_kind(key)));
    for error in &mut errors {
        error
            .conflicts
            .retain(|conflict| conflict.candidate_id.is_none() || reveals(conflict.key));
        // The holder of `candidate.phone_match_unconfirmed` holds the phone.
        if !reveals(KeyName::Phone) {
            error.candidate_id = None;
        }
    }
    errors
}

fn item(masker: &PersonMasker<'_>, reads: bool, row: Row) -> Result<ImportRow, ApiError> {
    let changed_since_preview = row.changed_since_preview();
    let committed = row.committed_action.is_some();
    let sees_matched_keys = row
        .matched_on
        .iter()
        .all(|&key| masker.reveals(pii_field(key_kind(key))));
    let (errors, warnings) = if committed {
        (row.committed_errors, row.committed_warnings)
    } else {
        (row.preview_errors, row.preview_warnings)
    };
    Ok(ImportRow {
        line: row.line,
        action: recode(row.preview_action)?,
        skip_reason: recode(row.skip_reason)?,
        errors: recode(visible(masker, reads, errors))?,
        warnings: recode(warnings)?,
        matched_on: recode(row.matched_on)?,
        values: row.values.map(|values| ImportRowValues {
            full_name: values.full_name,
            email: values.email,
            phone: values.phone,
            linkedin_url: values.linkedin_url,
            country_code: values.country_code,
            locale: values.locale,
            last_activity_on: values.last_activity_on,
            job_id: values.job_id.map(|id| id.as_uuid()),
            stage_id: values.stage_id.map(|id| id.as_uuid()),
            tax_id_present: values.tax_id.is_some(),
        }),
        candidate_id: row
            .candidate_id
            .or(row.target_candidate_id)
            .filter(|_| reads && sees_matched_keys)
            .map(|id| id.as_uuid()),
        application_id: row.application_id.map(|id| id.as_uuid()),
        job_id: row.job_id.map(|id| id.as_uuid()),
        committed_action: recode(row.committed_action)?,
        changed_since_preview,
    })
}

#[derive(Debug, Deserialize)]
pub struct RowsQuery {
    action: Option<ImportRowAction>,
    #[serde(default)]
    has_warnings: bool,
    #[serde(default)]
    changed_since_preview: bool,
    cursor: Option<String>,
    limit: Option<u32>,
}

/// The rows of a preview, by line, with what the commit did.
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
        (status = 200, headers(("Cache-Control" = String, description = "private, no-store")), description = "A page of rows.", body = ImportRowPage),
        (status = 401, headers(("Cache-Control" = String, description = "private, no-store")), description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, headers(("Cache-Control" = String, description = "private, no-store")), description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, headers(("Cache-Control" = String, description = "private, no-store")), description = "Not Found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, headers(("Cache-Control" = String, description = "private, no-store")), description = "`import-state-conflict`: there is no preview yet.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, headers(("Cache-Control" = String, description = "private, no-store")), description = "Validation Failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 500, headers(("Cache-Control" = String, description = "private, no-store")), description = "Internal Error: the server could not complete the request.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn list_import_rows(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,
    query: Result<Query<RowsQuery>, QueryRejection>,
) -> Result<impl IntoResponse, ApiError> {
    importer(&scope)?;
    let id = batch_id(&raw)?;
    let unit = scope.business_unit.id;
    let mut tx = scope.ctx.tenant_read_snapshot().await?;
    let batch = found(&mut tx, &scope, id).await?;
    let Query(query) = query.map_err(|_| invalid_query("/action"))?;
    let limit = query.limit.unwrap_or(DEFAULT_ROWS);
    if !(1..=MAX_ROWS).contains(&limit) {
        return Err(invalid_query("/limit"));
    }
    let after = match &query.cursor {
        Some(cursor) => cursor.parse().map_err(|_| invalid_query("/cursor"))?,
        None => 0,
    };
    previewed(&batch)?;
    let filter = store::RowFilter {
        action: query.action.map(recode::<RowAction>).transpose()?,
        has_warnings: query.has_warnings,
        changed_since_preview: query.changed_since_preview,
        pending: false,
    };
    let mut rows = store::rows(&mut tx, unit, id, filter, after, limit + 1).await?;
    tx.commit().await?;
    let more = rows.len() > limit as usize;
    rows.truncate(limit as usize);
    let next_cursor = rows.last().filter(|_| more).map(|row| row.line.to_string());
    let masker = PersonMasker {
        masker: state.extensions.pii_masker.as_ref(),
        viewer: scope.ctx.viewer(),
        business_unit: unit,
    };
    let reads = scope
        .ctx
        .require_in(unit, UnitPermission::CandidatesRead)
        .is_ok();
    Ok(Json(ImportRowPage {
        items: rows
            .into_iter()
            .map(|row| item(&masker, reads, row))
            .collect::<Result<_, _>>()?,
        next_cursor,
    }))
}

/// The first language of `Accept-Language` that has messages; `en-US` otherwise.
fn locale(headers: &HeaderMap) -> NoticeLocale {
    headers
        .get(ACCEPT_LANGUAGE)
        .and_then(|value| value.to_str().ok())
        .into_iter()
        .flat_map(|value| value.split(','))
        .find_map(|tag| {
            let language = tag.split([';', '-']).next()?.trim();
            if language.eq_ignore_ascii_case("pt") {
                Some(NoticeLocale::PtBr)
            } else {
                language
                    .eq_ignore_ascii_case("en")
                    .then_some(NoticeLocale::EnUs)
            }
        })
        .unwrap_or(NoticeLocale::EnUs)
}

/// The errors of an import as a CSV file, one record for each error.
#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/imports/{import_id}/errors.csv", tag = "imports",
    operation_id = "downloadImportErrors",
    params(
        ("business_unit_id" = String, Path, description = "The business unit."),
        ("import_id" = String, Path, description = "The import."),
    ),
    responses(
        (status = 200, headers(("Cache-Control" = String, description = "private, no-store")), description = "`line, field, column, code, message`, then the row's values, with a byte order mark.", body = String, content_type = "text/csv; charset=utf-8"),
        (status = 401, headers(("Cache-Control" = String, description = "private, no-store")), description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, headers(("Cache-Control" = String, description = "private, no-store")), description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, headers(("Cache-Control" = String, description = "private, no-store")), description = "Not Found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, headers(("Cache-Control" = String, description = "private, no-store")), description = "`import-state-conflict`: there is no preview yet.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 500, headers(("Cache-Control" = String, description = "private, no-store")), description = "Internal Error: the server could not complete the request.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn download_import_errors(
    scope: BusinessUnitScope,
    Path((_, raw)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    importer(&scope)?;
    let id = batch_id(&raw)?;
    let unit = scope.business_unit.id;
    let mut tx = scope.ctx.tenant_read_snapshot().await?;
    let batch = found(&mut tx, &scope, id).await?;
    previewed(&batch)?;
    let failed = |_| ApiError::internal("writing the error CSV failed");
    let mut file = ErrorCsv::new(locale(&headers)).map_err(failed)?;
    let column = |target: Target| {
        let index = *batch.mapping.as_ref()?.fields.get(&target)?;
        let column = batch.columns.as_ref()?.get(usize::try_from(index).ok()?)?;
        Some(column.label.as_str())
    };
    let mut after = 0;
    loop {
        let filter = store::RowFilter::default();
        let rows = store::rows(&mut tx, unit, id, filter, after, CSV_PAGE).await?;
        let Some(last) = rows.last() else {
            break;
        };
        after = last.line;
        for row in &rows {
            file.row(row, column).map_err(failed)?;
        }
    }
    tx.commit().await?;
    let bytes = file.finish().map_err(failed)?;
    Ok((
        [
            (CONTENT_TYPE, "text/csv; charset=utf-8"),
            (
                CONTENT_DISPOSITION,
                "attachment; filename=\"import-errors.csv\"",
            ),
        ],
        bytes,
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use ats_core::extensions::pii::{FieldView, PiiField, PiiMasker, Viewer};
    use ats_core::ids::{BusinessUnitId, CandidateId, ImportRowId};
    use axum::body::Body;

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_body_that_does_not_end_is_given_up_after_the_read_limit() {
        let request = Request::builder()
            .header(CONTENT_TYPE, "multipart/form-data; boundary=b")
            .body(Body::from_stream(futures_util::stream::pending::<
                Result<Vec<u8>, std::io::Error>,
            >()))
            .unwrap();
        let multipart = Multipart::from_request(request, &()).await.unwrap();
        let started = tokio::time::Instant::now();

        let refused = read_file_in_time(multipart).await;

        assert!(matches!(refused, Err(ApiError::ServiceUnavailable(_))));
        assert_eq!(started.elapsed(), UPLOAD_READ_LIMIT);
    }

    /// A viewer who sees no phone number.
    #[derive(Debug)]
    struct NoPhone;

    impl PiiMasker for NoPhone {
        fn mask(
            &self,
            _viewer: Viewer<'_>,
            _business_unit: BusinessUnitId,
            field: PiiField,
            value: &str,
        ) -> FieldView {
            if field == PiiField::Phone {
                FieldView::Masked
            } else {
                FieldView::Visible(value.to_owned())
            }
        }
    }

    #[test]
    fn a_row_names_its_candidate_only_when_every_matched_key_is_seen() {
        let unit = BusinessUnitId::new();
        let roles = Default::default();
        let masker = PersonMasker {
            masker: &NoPhone,
            viewer: Viewer::new(&roles),
            business_unit: unit,
        };
        let named = |matched_on: Vec<KeyName>| {
            let row = Row {
                id: ImportRowId::new(),
                line: 2,
                values: None,
                preview_action: RowAction::Merge,
                preview_errors: Vec::new(),
                preview_warnings: Vec::new(),
                matched_on,
                skip_reason: None,
                target_candidate_id: Some(CandidateId::new()),
                target_line: None,
                committed_action: None,
                committed_errors: Vec::new(),
                committed_warnings: Vec::new(),
                candidate_id: None,
                application_id: None,
                job_id: None,
            };
            item(&masker, true, row).unwrap().candidate_id.is_some()
        };

        assert!(named(vec![KeyName::Email]));
        assert!(!named(vec![KeyName::Phone]));
        assert!(!named(vec![KeyName::Email, KeyName::Phone]));
    }
}
