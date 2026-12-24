//! Ollama's native API.
//!
//! - Structured output: `format` set to the JSON Schema.
//! - Key: none. Ollama has no authentication; a configured key is never sent.
//! - Embeddings: `POST /api/embed`.

use reqwest::header::HeaderMap;
use serde_json::{Value, json};

use crate::ai::BoxFuture;
use crate::ai::LlmError;
use crate::ai::adapters::openai::reported_model;
use crate::ai::adapters::{
    refuse_image, 
    ErrorHint, ProviderHttp, Reply, base_url, status_error, usage_at, vector,
};
use crate::ai::credentials::ProviderConfig;
use crate::ai::provider::{
    LlmProvider, ProviderEmbedRequest, ProviderEmbeddings, ProviderError, ProviderKind,
    ProviderRequest, ProviderResponse,
};

/// Ollama's documented local address. It runs next to Veytor, over plain HTTP.
pub const DEFAULT_BASE_URL: &str = "http://localhost:11434";

#[derive(Debug, Clone)]
pub struct OllamaProvider {
    http: ProviderHttp,
}

impl OllamaProvider {
    pub fn new(http: ProviderHttp) -> Self {
        Self { http }
    }

    fn failure(reply: &Reply) -> ProviderError {
        // Ollama's error body is `{"error": "<free text>"}`: nothing machine-readable to read.
        status_error(
            ProviderKind::Ollama,
            reply.status,
            reply.retry_after,
            ErrorHint::None,
        )
        .into()
    }
}

/// The `/api/chat` body for one attempt.
pub fn chat_body(request: &ProviderRequest) -> Value {
    json!({
        "model": request.model,
        "messages": [
            {"role": "system", "content": request.instructions},
            {"role": "user", "content": request.content},
        ],
        "stream": false,
        "format": request.schema,
        "options": {"num_predict": request.max_output_tokens},
    })
}

/// The `/api/embed` body.
pub fn embeddings_body(request: &ProviderEmbedRequest) -> Value {
    json!({
        "model": request.model,
        "input": request.inputs,
    })
}

impl LlmProvider for OllamaProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Ollama
    }

    fn complete<'a>(
        &'a self,
        config: &'a ProviderConfig,
        request: &'a ProviderRequest,
    ) -> BoxFuture<'a, Result<ProviderResponse, ProviderError>> {
        Box::pin(async move {
            refuse_image(request)?;
            let url = format!("{}/api/chat", base_url(config, DEFAULT_BASE_URL));
            let reply = self
                .http
                .post_json(
                    &url,
                    config.has_stored_endpoint(),
                    HeaderMap::new(),
                    &chat_body(request),
                )
                .await?;
            if !reply.is_success() {
                return Err(Self::failure(&reply));
            }
            let body = reply.json()?;
            Ok(ProviderResponse {
                output: body
                    .pointer("/message/content")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                usage: usage_at(&body, &["/prompt_eval_count"], &["/eval_count"]),
                model: reported_model(&body, &request.model),
            })
        })
    }

    fn embed<'a>(
        &'a self,
        config: &'a ProviderConfig,
        request: &'a ProviderEmbedRequest,
    ) -> BoxFuture<'a, Result<ProviderEmbeddings, ProviderError>> {
        Box::pin(async move {
            let url = format!("{}/api/embed", base_url(config, DEFAULT_BASE_URL));
            let reply = self
                .http
                .post_json(
                    &url,
                    config.has_stored_endpoint(),
                    HeaderMap::new(),
                    &embeddings_body(request),
                )
                .await?;
            if !reply.is_success() {
                return Err(Self::failure(&reply));
            }
            let body = reply.json()?;
            let usage = usage_at(&body, &["/prompt_eval_count"], &[]);
            let mut vectors = Vec::new();
            for item in body
                .get("embeddings")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                let Some(values) = vector(item) else {
                    return Err(ProviderError::billed(LlmError::SchemaViolation, usage));
                };
                vectors.push(values);
            }
            Ok(ProviderEmbeddings {
                dimensions: vectors.first().map_or(0, Vec::len),
                vectors,
                model: reported_model(&body, &request.model),
                usage,
            })
        })
    }
}
