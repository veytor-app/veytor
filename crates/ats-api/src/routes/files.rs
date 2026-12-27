//! `GET /v1/files/{token}`: downloads through a signed URL of the local object store
//! (spec §5.5).
//!
//! The token carries the object key and the expiry, signed with HMAC-SHA256 under
//! `STORAGE_SIGNING_KEY`. A malformed, tampered, expired, or unknown token, and an object that
//! was erased, all get the same `404 not-found`, so a probe cannot tell them apart. The token
//! is never logged: the request log carries the route template only.

use axum::extract::rejection::PathRejection;
use axum::extract::{Path, State};
use axum::http::HeaderValue;
use axum::http::header::{
    CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_TYPE, X_CONTENT_TYPE_OPTIONS,
};
use axum::response::{IntoResponse, Response};
use utoipa::openapi::RefOr;
use utoipa::openapi::schema::{KnownFormat, ObjectBuilder, Schema, SchemaFormat, Type};
use utoipa::{PartialSchema, ToSchema};

use crate::app::AppState;
use crate::error::{ApiError, ProblemDetails};

/// The schema of a downloaded file: binary content.
pub struct FileContent;

impl PartialSchema for FileContent {
    fn schema() -> RefOr<Schema> {
        ObjectBuilder::new()
            .schema_type(Type::String)
            .format(Some(SchemaFormat::KnownFormat(KnownFormat::Binary)))
            .description(Some("The file's bytes."))
            .into()
    }
}

impl ToSchema for FileContent {}

/// Storage is not configured on this deployment.
#[derive(Debug, thiserror::Error)]
#[error("object storage is not configured")]
pub(crate) struct StorageNotConfigured;

/// Download a file through a signed URL.
///
/// Always an attachment with the canonical media type, named `document` with the extension of
/// its kind. Served by the local storage backend only.
#[utoipa::path(
    get,
    path = "/v1/files/{token}",
    tag = "files",
    operation_id = "downloadFile",
    params(
        ("token" = String, Path, description = "The download token of a signed URL."),
    ),
    responses(
        (
            status = 200,
            description = "The file, as an attachment with the canonical media type of its kind.",
            content(
                (FileContent = "application/pdf"),
                (FileContent = "application/vnd.openxmlformats-officedocument.wordprocessingml.document"),
                (FileContent = "image/png"),
                (FileContent = "image/jpeg"),
                (FileContent = "audio/ogg"),
            ),
            headers(
                ("Content-Disposition" = String, description = "`attachment; filename=\"document.<ext>\"`, where `<ext>` is `pdf`, `docx`, `png`, `jpg` or `ogg`, from the kind of the content."),
            ),
        ),
        (status = 404, description = "Not Found: the token is malformed, tampered with, expired, or unknown, or the file was erased. These cases are indistinguishable.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable: object storage is not configured.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn download_file(
    State(state): State<AppState>,
    token: Result<Path<String>, PathRejection>,
) -> Result<Response, ApiError> {
    let Some(storage) = &state.storage else {
        return Err(ApiError::service_unavailable(StorageNotConfigured));
    };
    let (Some(store), Ok(Path(token))) = (storage.local(), token) else {
        return Err(ApiError::NotFound);
    };
    let content = store.open_download(&token).await?;
    let kind = content.object.content_kind;
    let media_type = HeaderValue::from_static(kind.media_type());
    Ok((
        [
            (CONTENT_TYPE, media_type),
            (
                CONTENT_DISPOSITION,
                HeaderValue::from_static(kind.content_disposition()),
            ),
            (CACHE_CONTROL, HeaderValue::from_static("private, no-store")),
            (X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff")),
        ],
        content.bytes,
    )
        .into_response())
}
