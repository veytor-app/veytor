//! The LLM gateway: the only way Veytor code calls an LLM (spec §5.6).
//!
//! [`LlmGateway`] owns the guardrails (per-organization rate and token budget), the delimiting
//! and sanitization of untrusted input (REL-05), and the validation of structured output. It
//! delegates the provider call to an [`LlmProvider`] adapter (see [`adapters`]) and resolves
//! bring-your-own-key credentials through a [`CredentialResolver`]. Feature code never calls an
//! adapter directly.
//!
//! Privacy: no error, usage record, or log line carries prompt text, output text, or a key.

pub mod adapters;
pub mod audio;
pub mod candidate;
pub mod clock;
pub mod credentials;
pub mod error;
pub mod fake;
pub mod gateway;
pub mod image;
pub mod ogg;
pub mod pg_usage;
pub mod provider;
pub mod sanitize;
pub mod schema;
pub mod usage;

use std::fmt;
use std::future::Future;
use std::pin::Pin;

use uuid::Uuid;

pub use adapters::{HttpClientError, ProviderHttp, adapter_for};
pub use audio::{AudioInput, AudioMediaType, AudioSubject, Transcript};
pub use candidate::{
    AttemptCheck, AttemptRefusal, CandidateCallError, CandidateCompletion, CandidateEmbeddings,
    CandidateImage, CandidateRequest, NoFurtherCheck, RefusalReason,
};
pub use clock::{Clock, ManualClock, SystemClock};
pub use credentials::{
    CredentialResolver, EmbeddingSupport, EndpointSource, EnvCredentialResolver, ProviderConfig,
    StaticCredentialResolver,
};
pub use error::LlmError;
pub use fake::{EmbedStep, FakeProvider, FakeStep, TranscribeStep};
pub use gateway::{GatewaySettings, LlmGateway, TrackedCall};
pub use image::{
    IMAGE_TOKEN_ESTIMATE, ImageFailure, ImageFormat, ImagePayload, ImageSanitizer, MAX_IMAGE_BYTES,
    ProvenImage, UntrustedImage,
};
pub use pg_usage::PgUsageStore;
pub use provider::{LlmProvider, ProviderError, ProviderKind};
pub use schema::JsonSchema;
pub use usage::{InMemoryUsageStore, UsageOutcome, UsageRecord, UsageStore};

/// A boxed, sendable future, so the gateway's traits stay object-safe.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Who is calling and why. Every gateway call carries one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiCallContext {
    /// The organization whose budget, rate limit, and credentials apply. Opaque until tenants
    /// exist (ATS-001).
    pub organization_id: Uuid,
    /// A short, stable name such as `resume.extract`. Used in usage records; never free text.
    pub purpose: &'static str,
    /// The request ID of the API request or job that made the call.
    pub request_id: String,
}

/// The name of an untrusted input, such as `resume`: `[a-z0-9_-]{1,32}`.
///
/// It is rendered into the prompt, so it only accepts `&'static str`: a label is chosen by a
/// developer and never taken from user input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Label(&'static str);

/// A label outside `[a-z0-9_-]{1,32}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("an untrusted-input label must match [a-z0-9_-]{{1,32}}")]
pub struct InvalidLabel;

impl Label {
    pub const MAX_LEN: usize = 32;

    pub fn new(label: &'static str) -> Result<Self, InvalidLabel> {
        let valid = (1..=Self::MAX_LEN).contains(&label.len())
            && label
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-');
        if valid {
            Ok(Self(label))
        } else {
            Err(InvalidLabel)
        }
    }

    pub fn as_str(&self) -> &'static str {
        self.0
    }
}

/// Text supplied by a candidate, a recruiter, or a third party. The gateway sanitizes it and
/// wraps it in a per-call delimiter; it never reaches the instructions.
///
/// `Debug` shows the label and the length only, never the text.
#[derive(Clone, PartialEq, Eq)]
pub struct UntrustedInput {
    pub label: Label,
    pub text: String,
}

impl UntrustedInput {
    pub fn new(label: Label, text: impl Into<String>) -> Self {
        Self {
            label,
            text: text.into(),
        }
    }
}

impl fmt::Debug for UntrustedInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UntrustedInput")
            .field("label", &self.label.as_str())
            .field("chars", &self.text.chars().count())
            .finish()
    }
}

/// Tokens reported by the provider for one call (or the sum over the attempts of one call).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TokenUsage {
    pub input: u64,
    pub output: u64,
}

impl TokenUsage {
    pub fn total(&self) -> u64 {
        self.input.saturating_add(self.output)
    }

    pub(crate) fn add(&mut self, other: TokenUsage) {
        self.input = self.input.saturating_add(other.input);
        self.output = self.output.saturating_add(other.output);
    }
}

/// A structured completion: the model must answer with JSON that satisfies `schema`.
#[derive(Clone)]
pub struct StructuredRequest {
    /// Trusted text written by Veytor developers (the system prompt).
    pub instructions: String,
    /// Every piece of candidate-, recruiter-, or third-party-supplied text, and nothing else.
    pub untrusted: Vec<UntrustedInput>,
    /// The JSON Schema the answer must satisfy.
    pub schema: JsonSchema,
    pub max_output_tokens: u32,
}

impl fmt::Debug for StructuredRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StructuredRequest")
            .field("instructions_chars", &self.instructions.chars().count())
            .field("untrusted", &self.untrusted)
            .field("max_output_tokens", &self.max_output_tokens)
            .finish_non_exhaustive()
    }
}

/// A validated structured answer. `value` always satisfies the request's schema.
///
/// `Debug` never shows `value`: it is model output and may quote candidate data.
#[derive(Clone, PartialEq)]
pub struct StructuredResponse<T> {
    pub value: T,
    /// Summed over every attempt, including a repair attempt.
    pub usage: TokenUsage,
    pub model: String,
    pub provider: ProviderKind,
    /// The ID of the usage record this call wrote, when the gateway assigns one (always, for
    /// calls through [`LlmGateway::complete`]). `Uuid::nil()` only in hand-built test values.
    pub usage_record_id: Uuid,
}

impl<T> fmt::Debug for StructuredResponse<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StructuredResponse")
            .field("value", &format_args!("[REDACTED]"))
            .field("usage", &self.usage)
            .field("model", &self.model)
            .field("provider", &self.provider)
            .finish()
    }
}

/// Texts to embed. They go through the same sanitization as [`StructuredRequest::untrusted`].
#[derive(Debug, Clone)]
pub struct EmbedRequest {
    pub inputs: Vec<UntrustedInput>,
}

/// Embedding vectors with the model and dimension that produced them, so a caller can store
/// them next to each vector and detect a model change.
#[derive(Debug, Clone, PartialEq)]
pub struct Embeddings {
    /// One vector per input, in input order.
    pub vectors: Vec<Vec<f32>>,
    pub model: String,
    pub dimensions: usize,
    pub usage: TokenUsage,
    /// The provider of the configuration used.
    pub provider: ProviderKind,
    /// The digest of that configuration at `dimensions`
    /// ([`crate::talent::embedding_config_digest`]), stored next to each vector.
    pub config_digest: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_follow_the_pattern() {
        for ok in [
            "resume",
            "job_ad",
            "a-1",
            "x",
            "abcdefghijklmnopqrstuvwxyz012345",
        ] {
            assert!(Label::new(ok).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "Resume",
            "with space",
            "quote\"",
            "abcdefghijklmnopqrstuvwxyz0123456",
            "é",
        ] {
            assert_eq!(Label::new(bad), Err(InvalidLabel), "{bad}");
        }
    }

    #[test]
    fn structured_response_debug_never_shows_the_value() {
        let response = StructuredResponse {
            value: vec!["Ana Souza".to_owned()],
            usage: TokenUsage {
                input: 3,
                output: 4,
            },
            model: "m-1".to_owned(),
            provider: ProviderKind::Fake,
            usage_record_id: Uuid::nil(),
        };
        let shown = format!("{response:?} {response:#?}");
        assert!(!shown.contains("Ana"), "{shown}");
        assert!(
            shown.contains("[REDACTED]") && shown.contains("m-1"),
            "{shown}"
        );
    }

    #[test]
    fn debug_never_shows_untrusted_text() {
        let input =
            UntrustedInput::new(Label::new("resume").unwrap(), "Ana Souza, ana@example.com");
        let shown = format!("{input:?}");
        assert!(!shown.contains("Ana"), "{shown}");
        assert!(shown.contains("resume"));
    }
}
