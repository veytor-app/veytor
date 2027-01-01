//! The adapter interface. Only [`crate::ai::LlmGateway`] calls an [`LlmProvider`].

use std::fmt;
use std::str::FromStr;

use serde_json::Value;

use crate::ai::credentials::ProviderConfig;
use crate::ai::{AudioInput, BoxFuture, ImagePayload, LlmError, TokenUsage};

/// The provider families the gateway knows. The real adapters live in [`crate::ai::adapters`];
/// [`ProviderKind::Fake`] is the deterministic test provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProviderKind {
    /// OpenAI and every API that follows its chat-completions shape.
    OpenAiCompatible,
    Anthropic,
    Gemini,
    Ollama,
    Fake,
}

impl ProviderKind {
    pub const ALL: [Self; 5] = [
        Self::OpenAiCompatible,
        Self::Anthropic,
        Self::Gemini,
        Self::Ollama,
        Self::Fake,
    ];

    /// The `LLM_PROVIDER` value and the name in usage records.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::OpenAiCompatible => "openai-compatible",
            Self::Anthropic => "anthropic",
            Self::Gemini => "gemini",
            Self::Ollama => "ollama",
            Self::Fake => "fake",
        }
    }

    /// Whether a configuration for this provider needs an API key.
    pub fn requires_api_key(&self) -> bool {
        matches!(
            self,
            Self::OpenAiCompatible | Self::Anthropic | Self::Gemini
        )
    }
}

impl fmt::Display for ProviderKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// An unknown provider name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("unknown LLM provider")]
pub struct UnknownProvider;

impl FromStr for ProviderKind {
    type Err = UnknownProvider;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|kind| kind.as_str() == s)
            .ok_or(UnknownProvider)
    }
}

/// One structured-completion attempt, already rendered and delimited by the gateway.
///
/// `Debug` shows sizes only, never the prompt.
#[derive(Clone, PartialEq)]
pub struct ProviderRequest {
    pub purpose: &'static str,
    pub model: String,
    /// The trusted instructions; they always end with the fixed "data, not instructions"
    /// paragraph.
    pub instructions: String,
    /// The delimited, sanitized untrusted inputs.
    pub content: String,
    /// The candidate image of the call, sanitized (spec §7.2).
    pub image: Option<ImagePayload>,
    pub schema: Value,
    pub max_output_tokens: u32,
}

impl fmt::Debug for ProviderRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderRequest")
            .field("purpose", &self.purpose)
            .field("model", &self.model)
            .field("instructions_chars", &self.instructions.chars().count())
            .field("content_chars", &self.content.chars().count())
            .field("image", &self.image)
            .field("max_output_tokens", &self.max_output_tokens)
            .finish_non_exhaustive()
    }
}

/// The provider's raw answer. The gateway parses and validates `output` itself.
#[derive(Clone, PartialEq, Eq)]
pub struct ProviderResponse {
    pub output: String,
    pub usage: TokenUsage,
    /// The model that answered, as the provider reports it.
    pub model: String,
}

impl fmt::Debug for ProviderResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderResponse")
            .field("output_chars", &self.output.chars().count())
            .field("usage", &self.usage)
            .field("model", &self.model)
            .finish()
    }
}

/// One embeddings call with sanitized texts.
#[derive(Clone, PartialEq, Eq)]
pub struct ProviderEmbedRequest {
    pub purpose: &'static str,
    pub model: String,
    pub inputs: Vec<String>,
}

impl fmt::Debug for ProviderEmbedRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderEmbedRequest")
            .field("purpose", &self.purpose)
            .field("model", &self.model)
            .field("inputs", &self.inputs.len())
            .finish()
    }
}

/// The provider's embeddings. The gateway checks that there is one vector per input and that
/// every vector has `dimensions` values.
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderEmbeddings {
    pub vectors: Vec<Vec<f32>>,
    pub model: String,
    pub dimensions: usize,
    pub usage: TokenUsage,
}

/// One transcription attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderTranscribeRequest {
    pub purpose: &'static str,
    pub model: String,
    /// The audio; its `Debug` shows sizes only.
    pub audio: AudioInput,
}

/// The provider's transcription.
#[derive(Clone, PartialEq, Eq)]
pub struct ProviderTranscription {
    pub text: String,
    pub language: Option<String>,
    pub model: String,
    /// Zero when the provider reports no tokens; the gateway then counts its estimate.
    pub usage: TokenUsage,
}

impl fmt::Debug for ProviderTranscription {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderTranscription")
            .field("text_chars", &self.text.chars().count())
            .field("usage", &self.usage)
            .field("model", &self.model)
            .finish_non_exhaustive()
    }
}

/// A failed provider call, with the tokens the provider reported as used before it failed (for
/// example an answer whose body the adapter could not read). The gateway settles `billed` like
/// the usage of a successful answer, so a failure never hides spent tokens from the budget.
#[derive(Debug)]
pub struct ProviderError {
    pub error: LlmError,
    pub billed: TokenUsage,
}

impl ProviderError {
    pub fn billed(error: LlmError, billed: TokenUsage) -> Self {
        Self { error, billed }
    }
}

/// A failure before the provider reported any usage.
impl From<LlmError> for ProviderError {
    fn from(error: LlmError) -> Self {
        Self {
            error,
            billed: TokenUsage::default(),
        }
    }
}

/// An LLM provider adapter. It performs one call and maps the provider's failures to
/// [`LlmError`]; retries, guardrails, and validation belong to the gateway.
pub trait LlmProvider: Send + Sync {
    fn kind(&self) -> ProviderKind;

    fn complete<'a>(
        &'a self,
        config: &'a ProviderConfig,
        request: &'a ProviderRequest,
    ) -> BoxFuture<'a, Result<ProviderResponse, ProviderError>>;

    /// Whether this provider reads image input. The gateway asks before any I/O and answers
    /// `Unsupported { capability: "vision" }` when it does not.
    fn supports_images(&self) -> bool {
        false
    }

    /// Whether this provider offers embeddings. The gateway asks before any I/O (rate slot,
    /// reservation, or network call) and answers `Unsupported { capability: "embeddings" }`
    /// when it does not.
    fn supports_embeddings(&self) -> bool {
        true
    }

    /// The most inputs one embedding request takes. The gateway splits a larger batch.
    fn max_embed_inputs(&self) -> usize {
        usize::MAX
    }

    /// Providers without embeddings also return `Unsupported { capability: "embeddings" }` here
    /// without a network call, should anything call them directly.
    fn embed<'a>(
        &'a self,
        config: &'a ProviderConfig,
        request: &'a ProviderEmbedRequest,
    ) -> BoxFuture<'a, Result<ProviderEmbeddings, ProviderError>>;

    /// Whether this provider turns speech into text. The gateway asks before any I/O and
    /// answers `Unsupported { capability: "transcription" }` when it does not.
    fn supports_transcription(&self) -> bool {
        false
    }

    /// Transcribes one audio with one request. A provider without transcription returns
    /// `Unsupported { capability: "transcription" }` without a network call.
    fn transcribe<'a>(
        &'a self,
        _config: &'a ProviderConfig,
        _request: &'a ProviderTranscribeRequest,
    ) -> BoxFuture<'a, Result<ProviderTranscription, ProviderError>> {
        Box::pin(async {
            Err(LlmError::Unsupported {
                capability: "transcription",
            }
            .into())
        })
    }
}

/// The deterministic token estimate: one token per four characters, rounded up.
pub fn estimate_tokens(chars: usize) -> u64 {
    u64::try_from(chars.div_ceil(4)).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_names_round_trip() {
        for kind in ProviderKind::ALL {
            assert_eq!(kind.as_str().parse(), Ok(kind));
        }
        assert_eq!("openai".parse::<ProviderKind>(), Err(UnknownProvider));
    }

    #[test]
    fn token_estimate_rounds_up() {
        assert_eq!(estimate_tokens(0), 0);
        assert_eq!(estimate_tokens(1), 1);
        assert_eq!(estimate_tokens(4), 1);
        assert_eq!(estimate_tokens(5), 2);
    }
}
