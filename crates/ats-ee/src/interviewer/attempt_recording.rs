//! The room's recording of a whole attempt, streamed into the object store (interviews spec
//! §6.5). The caller reserves the key first and attaches the result under a fresh room lock.

use ats_core::{
    extensions::interviewer::{Error, RecordingUpload},
    interviews::recording::Recording,
    storage::{ContentKind, ObjectKey, ObjectStore, StorageError, WebmUploadError},
};

const MEDIA_TYPE: &str = "audio/webm";

/// Streams an audio-only WebM recording to `key`. A refused or broken upload leaves no object.
pub async fn store(
    store: &dyn ObjectStore,
    key: &ObjectKey,
    upload: RecordingUpload,
) -> Result<Recording, Error> {
    // A browser names the codec after the type: `audio/webm;codecs=opus`.
    let essence = upload.content_type.split(';').next().unwrap_or_default();
    if !essence.trim().eq_ignore_ascii_case(MEDIA_TYPE) {
        return Err(Error::UnsupportedMedia);
    }
    let checked = ats_core::storage::check_webm_upload(upload.body, true, upload.limit)
        .await
        .map_err(|error| match error {
            WebmUploadError::TooLarge => Error::TooLarge,
            WebmUploadError::NotWebm => Error::UnsupportedMedia,
            WebmUploadError::NotAudio => Error::InvalidMedia("media.video_not_allowed"),
            WebmUploadError::Unreadable => Error::InvalidMedia("media.unreadable"),
            WebmUploadError::Read => Error::Unavailable,
        })?;
    let file = store
        .put_stream(key, ContentKind::Webm, upload.limit, checked.stream)
        .await
        .map_err(|error| match error {
            StorageError::TooLarge { .. } => Error::TooLarge,
            _ => Error::Unavailable,
        })?;
    Recording::from_stored(&file, MEDIA_TYPE).map_err(|_| Error::Unavailable)
}
