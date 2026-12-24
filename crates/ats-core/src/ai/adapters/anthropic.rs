//! Anthropic's Messages API.
//!
//! - Structured output: one tool whose `input_schema` is the request's schema, forced with
//!   `tool_choice`; the answer is the tool call's `input`.
//! - Key: `x-api-key`, with the documented `anthropic-version` header.
//! - Embeddings: not offered. `embed` returns `Unsupported` before any I/O.

use reqwest::header::{HeaderName, HeaderValue};
use serde_json::{Value, json};

use crate::ai::BoxFuture;
use crate::ai::LlmError;
use crate::ai::adapters::openai::reported_model;
use crate::ai::adapters::{
    refuse_image, 
    ErrorHint, ProviderHttp, Reply, base_url, key_header, status_error, usage_at,
};
use crate::ai::credentials::ProviderConfig;
use crate::ai::provider::{
    LlmProvider, ProviderEmbedRequest, ProviderEmbeddings, ProviderError, ProviderKind,
    ProviderRequest, ProviderResponse,
};

/// Anthropic's documented API base.
pub const DEFAULT_BASE_URL: &str = "https://api.anthropic.com/v1";

/// The documented API version header value.
pub const API_VERSION: &str = "2023-06-01";

/// The forced tool. Its input is the structured answer.
pub const TOOL_NAME: &str = "respond";

#[derive(Debug, Clone)]
pub struct AnthropicProvider {
    http: ProviderHttp,
}

impl AnthropicProvider {
    pub fn new(http: ProviderHttp) -> Self {
        Self { http }
    }

    fn failure(reply: &Reply) -> ProviderError {
        let body = reply.json_or_null();
        let hint = match body.pointer("/error/type").and_then(Value::as_str) {
            Some("authentication_error" | "permission_error") => ErrorHint::Authentication,
            _ => ErrorHint::None,
        };
        status_error(
            ProviderKind::Anthropic,
            reply.status,
            reply.retry_after,
            hint,
        )
        .into()
    }
}

/// The Messages body for one attempt.
pub fn messages_body(request: &ProviderRequest) -> Value {
    json!({
        "model": request.model,
        "max_tokens": request.max_output_tokens,
        "system": request.instructions,
        "messages": [
            {"role": "user", "content": request.content},
        ],
        "tools": [{
            "name": TOOL_NAME,
            "description": "Give the answer. Its input must satisfy the input schema.",
            "input_schema": request.schema,
        }],
        "tool_choice": {"type": "tool", "name": TOOL_NAME},
    })
}

/// The answer text: the forced tool call's input as JSON, or else the text blocks (which then
/// fail validation and lead to the repair attempt).
fn answer_text(body: &Value) -> String {
    let blocks = body
        .get("content")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    if let Some(input) = blocks.iter().find_map(|block| {
        (block.get("type").and_then(Value::as_str) == Some("tool_use")
            && block.get("name").and_then(Value::as_str) == Some(TOOL_NAME))
        .then(|| block.get("input"))
        .flatten()
    }) {
        return input.to_string();
    }
    blocks
        .iter()
        .filter_map(|block| block.get("text").and_then(Value::as_str))
        .collect()
}

impl LlmProvider for AnthropicProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Anthropic
    }

    fn complete<'a>(
        &'a self,
        config: &'a ProviderConfig,
        request: &'a ProviderRequest,
    ) -> BoxFuture<'a, Result<ProviderResponse, ProviderError>> {
        Box::pin(async move {
            refuse_image(request)?;
            let url = format!("{}/messages", base_url(config, DEFAULT_BASE_URL));
            let mut headers = key_header(
                HeaderName::from_static("x-api-key"),
                config.api_key.expose(),
                "",
            )?;
            headers.insert(
                HeaderName::from_static("anthropic-version"),
                HeaderValue::from_static(API_VERSION),
            );
            let reply = self
                .http
                .post_json(
                    &url,
                    config.has_stored_endpoint(),
                    headers,
                    &messages_body(request),
                )
                .await?;
            if !reply.is_success() {
                return Err(Self::failure(&reply));
            }
            let body = reply.json()?;
            Ok(ProviderResponse {
                output: answer_text(&body),
                // Cache writes and reads are billed input tokens too.
                usage: usage_at(
                    &body,
                    &[
                        "/usage/input_tokens",
                        "/usage/cache_creation_input_tokens",
                        "/usage/cache_read_input_tokens",
                    ],
                    &["/usage/output_tokens"],
                ),
                model: reported_model(&body, &request.model),
            })
        })
    }

    fn supports_embeddings(&self) -> bool {
        false
    }

    fn embed<'a>(
        &'a self,
        _config: &'a ProviderConfig,
        _request: &'a ProviderEmbedRequest,
    ) -> BoxFuture<'a, Result<ProviderEmbeddings, ProviderError>> {
        Box::pin(async {
            Err(LlmError::Unsupported {
                capability: "embeddings",
            }
            .into())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_answer_is_the_forced_tool_input_or_else_the_text() {
        let tool = json!({"content": [
            {"type": "text", "text": "Sure."},
            {"type": "tool_use", "name": "respond", "input": {"skills": ["Rust"]}}
        ]});
        assert_eq!(answer_text(&tool), r#"{"skills":["Rust"]}"#);
        let text = json!({"content": [{"type": "text", "text": "no tool"}]});
        assert_eq!(answer_text(&text), "no tool");
        assert_eq!(answer_text(&json!({})), "");
    }
}
