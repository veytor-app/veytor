//! Shared playback for staff and candidate exports (ADR 0026 A2).
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ats_core::ids::OrganizationId;
use ats_core::interviews::recording::Playback;
use ats_core::storage::{MAX_RANGE_BYTES, ObjectStore, RangeError};
use axum::body::Body;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;
use futures_util::stream;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::app::AppState;
use crate::error::ApiError;

pub(crate) struct Limits {
    total: Arc<Semaphore>,
    tenants: Mutex<HashMap<OrganizationId, Arc<Semaphore>>>,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            total: Arc::new(Semaphore::new(16)),
            tenants: Mutex::new(HashMap::new()),
        }
    }
}

impl Limits {
    fn admit(
        &self,
        org: OrganizationId,
    ) -> Result<(OwnedSemaphorePermit, OwnedSemaphorePermit), ApiError> {
        let busy = |_| ApiError::PlaybackBusy {
            retry_after: Duration::from_secs(1),
        };
        let total = self.total.clone().try_acquire_owned().map_err(busy)?;
        let mut tenants = self
            .tenants
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        tenants.retain(|_, permits| permits.available_permits() < 4);
        let tenant = tenants
            .entry(org)
            .or_insert_with(|| Arc::new(Semaphore::new(4)))
            .clone()
            .try_acquire_owned()
            .map_err(busy)?;
        Ok((total, tenant))
    }
}

fn range(headers: &HeaderMap, size: u64) -> Result<Option<(u64, u64)>, ApiError> {
    let mut values = headers.get_all(header::RANGE).iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    let invalid = ApiError::RangeNotSatisfiable;
    if values.next().is_some() {
        return Err(invalid);
    }
    let value = value.to_str().map_err(|_| ApiError::RangeNotSatisfiable)?;
    let (unit, bounds) = value.split_once('=').ok_or(ApiError::RangeNotSatisfiable)?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return Err(invalid);
    }
    let (first, last) = bounds
        .split_once('-')
        .ok_or(ApiError::RangeNotSatisfiable)?;
    let number = |raw: &str| {
        if !raw.bytes().all(|b| b.is_ascii_digit()) {
            return Err(ApiError::RangeNotSatisfiable);
        }
        raw.parse::<u64>()
            .map_err(|_| ApiError::RangeNotSatisfiable)
    };
    let (start, end) = if first.is_empty() {
        (size.saturating_sub(number(last)?), size - 1)
    } else {
        let start = number(first)?;
        let end = if last.is_empty() {
            size - 1
        } else {
            number(last)?.min(size - 1)
        };
        (start, end)
    };
    if start > end {
        return Err(invalid);
    }
    Ok(Some((
        start,
        end.min(start.saturating_add(MAX_RANGE_BYTES - 1)),
    )))
}

async fn block(
    store: &dyn ObjectStore,
    file: &Playback,
    start: u64,
    end: u64,
) -> Result<Vec<u8>, ApiError> {
    let bytes = store
        .get_range(&file.key, start, end)
        .await
        .map_err(|error| match error {
            RangeError::Unsatisfiable => ApiError::RangeNotSatisfiable,
            RangeError::Storage(error) => error.into(),
        })?;
    if bytes.len() as u64 != end - start + 1 {
        return Err(ApiError::service_unavailable("Incomplete recording block"));
    }
    Ok(bytes)
}

pub(crate) async fn play(
    state: &AppState,
    org: OrganizationId,
    file: Playback,
    headers: &HeaderMap,
) -> Result<Response, ApiError> {
    let requested = match range(headers, file.size) {
        Ok(range) => range,
        Err(error) => {
            use axum::response::IntoResponse;
            let mut response = error.into_response();
            response.headers_mut().insert(
                header::CONTENT_RANGE,
                format!("bytes */{}", file.size)
                    .parse()
                    .map_err(ApiError::internal)?,
            );
            response
                .headers_mut()
                .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
            return Ok(response);
        }
    };
    let permits = state.playback.admit(org)?;
    let store = state
        .storage
        .as_ref()
        .ok_or_else(|| ApiError::service_unavailable("Storage is unavailable"))?
        .store();
    let (start, end) = requested.unwrap_or((0, file.size - 1));
    let last = end.min(start.saturating_add(MAX_RANGE_BYTES - 1));
    // Resolve missing objects before sending headers. Hold both permits until the body is dropped.
    let initial = block(store.as_ref(), &file, start, last).await?;
    let size = file.size;
    let mut response = Response::builder()
        .header(header::CONTENT_TYPE, &file.media_type)
        .header(header::CONTENT_DISPOSITION, "inline")
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::REFERRER_POLICY, "no-referrer")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, end - start + 1);
    if requested.is_some() {
        response = response
            .status(StatusCode::PARTIAL_CONTENT)
            .header(header::CONTENT_RANGE, format!("bytes {start}-{end}/{size}"));
    }
    let blocks = stream::try_unfold(
        (Some(initial), last + 1, store, file, permits),
        move |(initial, next, store, file, permits)| async move {
            if let Some(bytes) = initial {
                return Ok::<_, std::io::Error>(Some((bytes, (None, next, store, file, permits))));
            }
            if next > end {
                return Ok(None);
            }
            let last = end.min(next.saturating_add(MAX_RANGE_BYTES - 1));
            let bytes = block(store.as_ref(), &file, next, last)
                .await
                .map_err(|_| std::io::Error::other("Recording read failed"))?;
            Ok(Some((bytes, (None, last + 1, store, file, permits))))
        },
    );
    response
        .body(Body::from_stream(blocks))
        .map_err(ApiError::internal)
}

use ats_core::interviews::recording::{Pending, Recording};
use ats_core::storage::{ContentKind, StorageError, webm_tracks};
use axum::extract::Request;
use futures_util::StreamExt;

// Leave a full hour for cancellation and backend cleanup before the first sweep.
async fn bounded_upload<T>(
    operation: impl std::future::Future<Output = Result<T, ApiError>>,
) -> Result<T, ApiError> {
    tokio::time::timeout(std::time::Duration::from_secs(23 * 3600), operation)
        .await
        .map_err(|_| ApiError::service_unavailable("Recording upload timed out"))?
}

pub(super) struct PreparedUpload {
    store: Arc<dyn ObjectStore>,
    kind: ContentKind,
    audio: bool,
    limit: u64,
    body: Body,
}

/// Check headers after authorization, while a refusal can still roll back the reservation.
pub(super) fn prepare_upload(
    state: &AppState,
    request: Request,
) -> Result<PreparedUpload, ApiError> {
    let limit = state.interview_recording_max_bytes;
    let media = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .ok_or(ApiError::UnsupportedMediaType)?;
    let kind = match media {
        "video/mp4" => ContentKind::Mp4,
        "video/webm" | "audio/webm" => ContentKind::Webm,
        _ => return Err(ApiError::UnsupportedMediaType),
    };
    if request
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .is_some_and(|size| size > limit)
    {
        return Err(ApiError::PayloadTooLarge);
    }
    let store = state
        .storage
        .as_ref()
        .ok_or_else(|| ApiError::service_unavailable("Storage is unavailable"))?
        .store();
    Ok(PreparedUpload {
        store,
        kind,
        audio: media == "audio/webm",
        limit,
        body: request.into_body(),
    })
}

pub(super) async fn upload(
    pending: &Pending,
    prepared: PreparedUpload,
) -> Result<Recording, ApiError> {
    bounded_upload(stream_recording(pending, prepared)).await
}

async fn stream_recording(
    pending: &Pending,
    prepared: PreparedUpload,
) -> Result<Recording, ApiError> {
    let PreparedUpload {
        store,
        kind,
        audio,
        limit,
        body,
    } = prepared;
    let mut body = body.into_data_stream();
    let mut prefix = Vec::new();
    let mut remainder = None;
    // The track parser inspects only the first MiB. Replay it into the same upload.
    let media_type = if kind == ContentKind::Webm {
        let bound = limit.min(1024 * 1024) as usize;
        while prefix.len() < bound {
            let Some(chunk) = body.next().await else {
                break;
            };
            let chunk = chunk.map_err(|_| ApiError::MalformedRequest)?;
            if chunk.len() as u64 > limit - prefix.len() as u64 {
                return Err(ApiError::PayloadTooLarge);
            }
            let take = chunk.len().min(bound - prefix.len());
            prefix.extend_from_slice(&chunk[..take]);
            if take < chunk.len() {
                remainder = Some(chunk.slice(take..));
            }
        }
        if ContentKind::detect(&prefix) != Some(ContentKind::Webm) {
            return Err(ApiError::UnsupportedMediaType);
        }
        let tracks = webm_tracks(&prefix).map_err(|_| super::invalid("", "media.unreadable"))?;
        if audio && !tracks.audio_only() {
            return Err(ApiError::UnsupportedMediaType);
        }
        if tracks.audio_only() {
            "audio/webm"
        } else {
            "video/webm"
        }
    } else {
        "video/mp4"
    };
    let chunks = stream::iter(remainder.into_iter().map(Ok)).chain(body);
    let bytes = stream::once(async move { Ok(prefix) }).chain(chunks.map(|chunk| {
        chunk.map(|bytes| bytes.to_vec()).map_err(|_| {
            StorageError::Backend(ats_core::storage::BackendFailure::Io(
                std::io::ErrorKind::UnexpectedEof,
            ))
        })
    }));
    let file = store
        .put_stream(pending.key(), kind, limit, Box::pin(bytes))
        .await?;
    Recording::from_stored(&file, media_type).map_err(ApiError::internal)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_stalled_upload_is_cancelled_before_cleanup() {
        let start = tokio::time::Instant::now();
        let result = bounded_upload(std::future::pending::<Result<(), ApiError>>()).await;
        assert!(result.is_err());
        assert!(start.elapsed() < std::time::Duration::from_secs(24 * 3600));
    }

    #[test]
    fn playback_is_bounded_across_organizations_and_releases_on_drop() {
        let limits = Limits::default();
        let org = OrganizationId::new();
        let mut active = (0..4)
            .map(|_| limits.admit(org).unwrap())
            .collect::<Vec<_>>();
        assert!(limits.admit(org).is_err());
        for _ in 0..12 {
            active.push(limits.admit(OrganizationId::new()).unwrap());
        }
        assert!(limits.admit(OrganizationId::new()).is_err());
        drop(active.remove(0));
        assert!(limits.admit(org).is_ok());
    }

    #[test]
    fn ranges_are_inclusive_and_capped() {
        let mut headers = HeaderMap::new();
        headers.insert(header::RANGE, "bytes=1-".parse().unwrap());
        assert_eq!(
            range(&headers, MAX_RANGE_BYTES + 8).unwrap(),
            Some((1, MAX_RANGE_BYTES))
        );
        headers.insert(header::RANGE, "bytes=-3".parse().unwrap());
        assert_eq!(range(&headers, 16).unwrap(), Some((13, 15)));
        headers.append(header::RANGE, "bytes=1-4".parse().unwrap());
        assert!(range(&headers, 16).is_err());
    }
}
