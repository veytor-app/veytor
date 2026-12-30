//! A multipart upload owns its abort obligation until S3 confirms completion.

use std::fmt::Write;
use std::sync::Arc;

use super::{Method, S3Client, StatusCode, invalid_response, unexpected, xml};
use crate::storage::streaming::Recording;
use crate::storage::{
    BackendFailure, ContentKind, ObjectKey, ObjectStream, StorageError, StoredObject,
};

const PART_BYTES: usize = 8 * 1024 * 1024;
const MAX_PARTS: usize = 10_000;
const ABORT_ATTEMPTS: usize = 3;

struct Upload {
    client: Arc<S3Client>,
    key: ObjectKey,
    id: Option<String>,
    etags: Vec<String>,
}

async fn abort(client: Arc<S3Client>, key: ObjectKey, id: String) -> Result<(), StorageError> {
    let mut attempt = 0;
    loop {
        attempt += 1;
        let response = client
            .send(
                Method::DELETE,
                Some(key.as_str()),
                &[("uploadId", &id)],
                &[],
                Vec::new(),
            )
            .await;
        let error = match response {
            Ok(r) if matches!(r.status, StatusCode::NO_CONTENT | StatusCode::NOT_FOUND) => {
                return Ok(());
            }
            Ok(r) => unexpected(r.status),
            Err(error) => error,
        };
        let transient = matches!(
            error,
            StorageError::Backend(BackendFailure::Unreachable)
                | StorageError::Backend(BackendFailure::Status(408 | 429 | 500..=599))
        );
        if !transient || attempt >= ABORT_ATTEMPTS {
            // The bucket lifecycle rule owns cleanup after process loss or exhaustion.
            tracing::warn!(%key, attempt, %error, "multipart abort failed; bucket lifecycle cleanup required");
            return Err(error);
        }
    }
}

impl Drop for Upload {
    fn drop(&mut self) {
        if let Some(id) = self.id.take() {
            tokio::spawn(abort(self.client.clone(), self.key.clone(), id));
        }
    }
}

impl Upload {
    async fn initiate(
        client: Arc<S3Client>,
        key: ObjectKey,
        kind: ContentKind,
    ) -> Result<Self, StorageError> {
        // If the caller drops the request before the ID arrives, the task still
        // receives the ID and drops the armed guard with its unclaimed result.
        tokio::spawn(async move {
            let response = client
                .send(
                    Method::POST,
                    Some(key.as_str()),
                    &[("uploads", "")],
                    &[("content-type", kind.media_type().to_owned())],
                    Vec::new(),
                )
                .await?;
            if response.status != StatusCode::OK {
                return Err(unexpected(response.status));
            }
            let text = std::str::from_utf8(&response.body).map_err(|_| invalid_response())?;
            let id = xml::first(text, "UploadId")
                .filter(|id| !id.is_empty())
                .ok_or_else(invalid_response)?;
            Ok(Self {
                client,
                key,
                id: Some(id),
                etags: Vec::new(),
            })
        })
        .await
        .map_err(|_| invalid_response())?
    }

    async fn part(&mut self, bytes: Vec<u8>) -> Result<(), StorageError> {
        if self.etags.len() >= MAX_PARTS {
            return Err(StorageError::TooLarge {
                limit: (PART_BYTES * MAX_PARTS) as u64,
            });
        }
        let number = (self.etags.len() + 1).to_string();
        let id = self.id.as_deref().ok_or_else(invalid_response)?;
        let response = self
            .client
            .send(
                Method::PUT,
                Some(self.key.as_str()),
                &[("partNumber", &number), ("uploadId", id)],
                &[],
                bytes,
            )
            .await?;
        if response.status != StatusCode::OK {
            return Err(unexpected(response.status));
        }
        let etag = response
            .headers
            .get("etag")
            .and_then(|v| v.to_str().ok())
            .filter(|tag| !tag.is_empty())
            .ok_or_else(invalid_response)?;
        self.etags.push(etag.to_owned());
        Ok(())
    }

    async fn complete(&mut self) -> Result<(), StorageError> {
        let mut body = String::from("<CompleteMultipartUpload>");
        for (index, etag) in self.etags.iter().enumerate() {
            let escaped = etag
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;");
            write!(
                body,
                "<Part><PartNumber>{}</PartNumber><ETag>{escaped}</ETag></Part>",
                index + 1
            )
            .expect("writing to a string");
        }
        body.push_str("</CompleteMultipartUpload>");
        let id = self.id.as_deref().ok_or_else(invalid_response)?;
        let response = self
            .client
            .send(
                Method::POST,
                Some(self.key.as_str()),
                &[("uploadId", id)],
                &[("content-type", "application/xml".to_owned())],
                body.into_bytes(),
            )
            .await?;
        if response.status != StatusCode::OK {
            return Err(unexpected(response.status));
        }
        // S3 can report a failed completion inside a 200 response.
        let text = std::str::from_utf8(&response.body).map_err(|_| invalid_response())?;
        if !text.contains("<CompleteMultipartUploadResult") || text.contains("<Error") {
            return Err(invalid_response());
        }
        self.id = None;
        Ok(())
    }

    async fn write(
        &mut self,
        recording: &mut Recording<'_>,
        initial: Vec<Vec<u8>>,
    ) -> Result<(), StorageError> {
        let mut chunks = initial.into_iter();
        let mut part = Vec::new();
        loop {
            let chunk = match chunks.next() {
                Some(chunk) => chunk,
                None => match recording.next().await? {
                    Some(chunk) => chunk,
                    None => break,
                },
            };
            let mut rest = chunk.as_slice();
            while !rest.is_empty() {
                let count = rest.len().min(PART_BYTES - part.len());
                part.extend_from_slice(&rest[..count]);
                rest = &rest[count..];
                if part.len() == PART_BYTES {
                    self.part(std::mem::take(&mut part)).await?;
                }
            }
        }
        if !part.is_empty() {
            self.part(part).await?;
        }
        self.complete().await
    }
}

pub(super) async fn put(
    client: Arc<S3Client>,
    key: &ObjectKey,
    kind: ContentKind,
    limit: u64,
    stream: ObjectStream<'_>,
) -> Result<StoredObject, StorageError> {
    let (mut recording, initial) = Recording::start(stream, kind, limit).await?;
    let mut upload = Upload::initiate(client, key.clone(), kind).await?;
    if let Err(error) = upload.write(&mut recording, initial).await {
        if let Some(id) = upload.id.take() {
            tokio::spawn(abort(upload.client.clone(), key.clone(), id))
                .await
                .map_err(|_| invalid_response())??;
        }
        return Err(error);
    }
    Ok(recording.finish(key))
}
