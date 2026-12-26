//! Google's Gemini API (`generativelanguage.googleapis.com`).
//!
//! - Structured output: `generationConfig.responseMimeType` `application/json` with
//!   `responseJsonSchema`, which takes a JSON Schema as it is. (`responseSchema` takes only an
//!   OpenAPI subset and rejects keywords such as `additionalProperties`.)
//! - Key: `x-goog-api-key`, never the `key` query parameter.
//! - Embeddings: `batchEmbedContents`. Its answer reports neither the model nor the usage, so
//!   the model is the requested one and the usage is the gateway's estimate.

use std::time::Duration;

use reqwest::header::HeaderName;
use serde_json::{Value, json};

use crate::ai::BoxFuture;
use crate::ai::adapters::{
    ErrorHint, ProviderHttp, Reply, base_url, key_header, path_segment, refuse_image, status_error,
    usage_at, vector,
};
use crate::ai::credentials::ProviderConfig;
use crate::ai::provider::{
    LlmProvider, ProviderEmbedRequest, ProviderEmbeddings, ProviderError, ProviderKind,
    ProviderRequest, ProviderResponse, estimate_tokens,
};
use crate::ai::{LlmError, TokenUsage};

/// Google's documented API base.
pub const DEFAULT_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta";

#[derive(Debug, Clone)]
pub struct GeminiProvider {
    http: ProviderHttp,
}

impl GeminiProvider {
    pub fn new(http: ProviderHttp) -> Self {
        Self { http }
    }

    fn url(config: &ProviderConfig, model: &str, method: &str) -> String {
        format!(
            "{}/models/{}:{method}",
            base_url(config, DEFAULT_BASE_URL),
            path_segment(bare_model(model))
        )
    }

    fn headers(config: &ProviderConfig) -> Result<reqwest::header::HeaderMap, LlmError> {
        key_header(
            HeaderName::from_static("x-goog-api-key"),
            config.api_key.expose(),
            "",
        )
    }

    fn failure(reply: &Reply) -> ProviderError {
        let body = reply.json_or_null();
        let details = body
            .pointer("/error/details")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        // An invalid key is a 400 whose `ErrorInfo` detail has this reason.
        let invalid_key = details
            .iter()
            .any(|detail| detail.get("reason").and_then(Value::as_str) == Some("API_KEY_INVALID"));
        let hint = match body.pointer("/error/status").and_then(Value::as_str) {
            _ if invalid_key => ErrorHint::Authentication,
            Some("UNAUTHENTICATED" | "PERMISSION_DENIED") => ErrorHint::Authentication,
            _ => ErrorHint::None,
        };
        // Without a `Retry-After` header, a 429 carries the delay in its `RetryInfo` detail.
        let retry_after = reply.retry_after.or_else(|| {
            details
                .iter()
                .find_map(|detail| detail.get("retryDelay").and_then(Value::as_str))
                .and_then(parse_proto_duration)
        });
        status_error(ProviderKind::Gemini, reply.status, retry_after, hint).into()
    }
}

/// `models/gemini-x` and `gemini-x` name the same model.
fn bare_model(model: &str) -> &str {
    model.strip_prefix("models/").unwrap_or(model)
}

/// A protobuf JSON duration such as `"37s"` or `"1.5s"`.
fn parse_proto_duration(value: &str) -> Option<Duration> {
    let seconds: f64 = value.strip_suffix('s')?.parse().ok()?;
    Duration::try_from_secs_f64(seconds).ok()
}

/// The `generateContent` body for one attempt.
pub fn generate_body(request: &ProviderRequest) -> Value {
    json!({
        "systemInstruction": {"parts": [{"text": request.instructions}]},
        "contents": [
            {"role": "user", "parts": [{"text": request.content}]},
        ],
        "generationConfig": {
            "responseMimeType": "application/json",
            "responseJsonSchema": request.schema,
            "maxOutputTokens": request.max_output_tokens,
        },
    })
}

/// The `batchEmbedContents` body.
pub fn embeddings_body(request: &ProviderEmbedRequest) -> Value {
    let model = format!("models/{}", bare_model(&request.model));
    json!({
        "requests": request.inputs.iter().map(|text| json!({
            "model": model,
            "content": {"parts": [{"text": text}]},
        })).collect::<Vec<_>>(),
    })
}

impl LlmProvider for GeminiProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Gemini
    }

    fn complete<'a>(
        &'a self,
        config: &'a ProviderConfig,
        request: &'a ProviderRequest,
    ) -> BoxFuture<'a, Result<ProviderResponse, ProviderError>> {
        Box::pin(async move {
            refuse_image(request)?;
            let url = Self::url(config, &request.model, "generateContent");
            let reply = self
                .http
                .post_json(
                    &url,
                    config.has_stored_endpoint(),
                    Self::headers(config)?,
                    &generate_body(request),
                )
                .await?;
            if !reply.is_success() {
                return Err(Self::failure(&reply));
            }
            let body = reply.json()?;
            let output: String = body
                .pointer("/candidates/0/content/parts")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|part| part.get("thought").and_then(Value::as_bool) != Some(true))
                .filter_map(|part| part.get("text").and_then(Value::as_str))
                .collect();
            let model = body
                .get("modelVersion")
                .and_then(Value::as_str)
                .filter(|m| !m.is_empty())
                .unwrap_or(&request.model)
                .to_owned();
            Ok(ProviderResponse {
                output,
                // Thinking tokens are billed as output.
                usage: usage_at(
                    &body,
                    &["/usageMetadata/promptTokenCount"],
                    &[
                        "/usageMetadata/candidatesTokenCount",
                        "/usageMetadata/thoughtsTokenCount",
                    ],
                ),
                model,
            })
        })
    }

    /// `batchEmbedContents` takes at most 100 requests.
    fn max_embed_inputs(&self) -> usize {
        100
    }

    fn embed<'a>(
        &'a self,
        config: &'a ProviderConfig,
        request: &'a ProviderEmbedRequest,
    ) -> BoxFuture<'a, Result<ProviderEmbeddings, ProviderError>> {
        Box::pin(async move {
            let url = Self::url(config, &request.model, "batchEmbedContents");
            let reply = self
                .http
                .post_json(
                    &url,
                    config.has_stored_endpoint(),
                    Self::headers(config)?,
                    &embeddings_body(request),
                )
                .await?;
            if !reply.is_success() {
                return Err(Self::failure(&reply));
            }
            let body = reply.json()?;
            let usage = TokenUsage {
                input: estimate_tokens(request.inputs.iter().map(|t| t.chars().count()).sum()),
                output: 0,
            };
            let mut vectors = Vec::new();
            for item in body
                .get("embeddings")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let Some(values) = item.get("values").and_then(vector) else {
                    return Err(ProviderError::billed(LlmError::SchemaViolation, usage));
                };
                vectors.push(values);
            }
            Ok(ProviderEmbeddings {
                dimensions: vectors.first().map_or(0, Vec::len),
                vectors,
                model: bare_model(&request.model).to_owned(),
                usage,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proto_durations_parse() {
        assert_eq!(parse_proto_duration("37s"), Some(Duration::from_secs(37)));
        assert_eq!(
            parse_proto_duration("1.5s"),
            Some(Duration::from_millis(1500))
        );
        assert_eq!(parse_proto_duration("-1s"), None);
        assert_eq!(parse_proto_duration("37"), None);
    }

    #[test]
    fn model_names_accept_the_models_prefix() {
        assert_eq!(bare_model("models/gemini-x"), "gemini-x");
        assert_eq!(bare_model("gemini-x"), "gemini-x");
    }
}
