//! Image input of a candidate call (resume matching spec §7.2, ADR 0016 A2).
//!
//! An [`UntrustedImage`] exists only as the result of [`ProvenImage::sanitize`]: a document
//! read with a consent proof ([`crate::privacy::ai_inputs::resume_image`]), decoded and
//! re-encoded without metadata by an [`ImageSanitizer`]. Its organization, candidate, document,
//! and consent come from that read; no caller can supply them or the bytes.

use std::fmt;
use std::sync::Arc;

use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::ai::BoxFuture;
use crate::ids::{CandidateId, ConsentId, OrganizationId};
use crate::storage::{ObjectKey, ObjectStore, StorageError};

/// The largest image the gateway sends.
pub const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;
/// What an image adds to the estimated tokens of a call.
pub const IMAGE_TOKEN_ESTIMATE: u64 = 1_600;

/// The image formats a provider is sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageFormat {
    Jpeg,
    Png,
}

impl ImageFormat {
    /// The format the first bytes name.
    pub fn of_magic(bytes: &[u8]) -> Option<Self> {
        if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
            Some(Self::Jpeg)
        } else if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            Some(Self::Png)
        } else {
            None
        }
    }

    pub fn media_type(&self) -> &'static str {
        match self {
            Self::Jpeg => "image/jpeg",
            Self::Png => "image/png",
        }
    }
}

/// Why an image could not be sanitized. No variant carries content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ImageFailure {
    #[error("the image could not be read")]
    Unreadable,
    #[error("the image is past the limits")]
    TooLarge,
    /// The host's fault (the child could not be isolated or started, or storage failed): retry.
    #[error("the image could not be processed now")]
    Operator,
}

/// Decodes a hostile image in an isolated process and re-encodes its pixels, upright and with
/// no metadata, in the same format.
pub trait ImageSanitizer: Send + Sync {
    fn sanitize<'a>(
        &'a self,
        format: ImageFormat,
        image: &'a [u8],
    ) -> BoxFuture<'a, Result<Vec<u8>, ImageFailure>>;
}

/// A resume image read with a consent proof, not yet sanitized.
pub struct ProvenImage {
    pub(crate) organization_id: OrganizationId,
    pub(crate) candidate_id: CandidateId,
    pub(crate) consent_id: ConsentId,
    pub(crate) document_id: Uuid,
    pub(crate) object_key: String,
}

impl ProvenImage {
    /// Reads the document's object and sanitizes it.
    pub async fn sanitize(
        self,
        store: &dyn ObjectStore,
        sanitizer: &dyn ImageSanitizer,
    ) -> Result<UntrustedImage, ImageFailure> {
        let key = ObjectKey::parse(&self.object_key).map_err(|_| ImageFailure::Operator)?;
        if !key.belongs_to(self.organization_id.as_uuid()) {
            return Err(ImageFailure::Operator);
        }
        let content = store.get(&key).await.map_err(|error| {
            // Retried all the same, as a missing document is: an operator has to look.
            if error == StorageError::NotFound {
                tracing::error!(
                    document_id = %self.document_id,
                    "the stored file of a resume is missing"
                );
            }
            ImageFailure::Operator
        })?;
        let format = ImageFormat::of_magic(&content.bytes).ok_or(ImageFailure::Unreadable)?;
        let bytes = sanitizer.sanitize(format, &content.bytes).await?;
        if bytes.len() > MAX_IMAGE_BYTES {
            return Err(ImageFailure::TooLarge);
        }
        if ImageFormat::of_magic(&bytes) != Some(format) {
            return Err(ImageFailure::Unreadable);
        }
        Ok(UntrustedImage {
            organization_id: self.organization_id,
            candidate_id: self.candidate_id,
            consent_id: self.consent_id,
            document_id: self.document_id,
            format,
            bytes: bytes.into(),
        })
    }
}

/// A sanitized candidate image. `Debug` shows the size only.
#[derive(Clone)]
pub struct UntrustedImage {
    organization_id: OrganizationId,
    candidate_id: CandidateId,
    consent_id: ConsentId,
    document_id: Uuid,
    format: ImageFormat,
    bytes: Arc<[u8]>,
}

impl UntrustedImage {
    pub fn organization_id(&self) -> OrganizationId {
        self.organization_id
    }

    pub fn candidate_id(&self) -> CandidateId {
        self.candidate_id
    }

    pub(crate) fn consent_id(&self) -> ConsentId {
        self.consent_id
    }

    pub fn document_id(&self) -> Uuid {
        self.document_id
    }

    pub(crate) fn payload(&self) -> ImagePayload {
        ImagePayload {
            format: self.format,
            bytes: self.bytes.clone(),
        }
    }

    /// What the input digest of the AI audit row covers in place of the bytes.
    pub(crate) fn digest_text(&self) -> String {
        format!("sha256:{}", hex::encode(Sha256::digest(&self.bytes)))
    }
}

impl fmt::Debug for UntrustedImage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UntrustedImage")
            .field("format", &self.format)
            .field("bytes", &self.bytes.len())
            .finish_non_exhaustive()
    }
}

/// The bytes an adapter sends. Only the gateway makes one, from an [`UntrustedImage`].
#[derive(Clone, PartialEq, Eq)]
pub struct ImagePayload {
    pub format: ImageFormat,
    pub bytes: Arc<[u8]>,
}

impl fmt::Debug for ImagePayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ImagePayload")
            .field("format", &self.format)
            .field("bytes", &self.bytes.len())
            .finish()
    }
}

/// Known answers of stored or sent digests: a change of the hash libraries must not change them.
#[cfg(test)]
mod known_answers {
    use super::*;

    #[test]
    fn the_audit_text_of_an_image_is_fixed() {
        let image = UntrustedImage {
            organization_id: OrganizationId::from_uuid(Uuid::from_u128(1)),
            candidate_id: CandidateId::from_uuid(Uuid::from_u128(2)),
            consent_id: ConsentId::from_uuid(Uuid::from_u128(3)),
            document_id: Uuid::from_u128(4),
            format: ImageFormat::Png,
            bytes: b"abc".to_vec().into(),
        };
        assert_eq!(
            image.digest_text(),
            "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
