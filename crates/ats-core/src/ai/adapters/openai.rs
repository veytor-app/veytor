//! OpenAI and every API that follows its chat-completions shape (vLLM, LM Studio, OpenRouter,
//! Azure OpenAI with a base URL).
//!
//! - Structured output: `response_format` of type `json_schema`.
//! - Key: `Authorization: Bearer <key>`.
//! - Embeddings: `POST /embeddings`.
//! - Transcription: `POST /audio/transcriptions`, `multipart/form-data`.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderValue};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::ai::BoxFuture;
use crate::ai::LlmError;
use crate::ai::adapters::{
    ErrorHint, ProviderHttp, Reply, base_url, key_header, status_error, usage_at, vector,
};
use crate::ai::credentials::ProviderConfig;
use crate::ai::provider::{
    LlmProvider, ProviderEmbedRequest, ProviderEmbeddings, ProviderError, ProviderKind,
    ProviderRequest, ProviderResponse, ProviderTranscribeRequest, ProviderTranscription,
};

/// OpenAI's documented API base.
pub const DEFAULT_BASE_URL: &str = "https://api.openai.com/v1";

/// The name the JSON Schema is sent under. The provider requires one; it has no meaning.
pub const SCHEMA_NAME: &str = "veytor_response";

#[derive(Debug, Clone)]
pub struct OpenAiCompatibleProvider {
    http: ProviderHttp,
}

impl OpenAiCompatibleProvider {
    pub fn new(http: ProviderHttp) -> Self {
        Self { http }
    }

    fn headers(config: &ProviderConfig) -> Result<HeaderMap, LlmError> {
        let key = config.api_key.expose();
        if key.is_empty() {
            // A self-hosted compatible server may need no key.
            return Ok(HeaderMap::new());
        }
        key_header(AUTHORIZATION, key, "Bearer ")
    }

    fn failure(reply: &Reply) -> ProviderError {
        let body = reply.json_or_null();
        let kind = |field: &str| {
            body.pointer(&format!("/error/{field}"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        let hint = match (kind("code").as_deref(), kind("type").as_deref()) {
            (Some("insufficient_quota"), _) | (_, Some("insufficient_quota")) => {
                ErrorHint::QuotaExhausted
            }
            (Some("invalid_api_key"), _) => ErrorHint::Authentication,
            _ => ErrorHint::None,
        };
        status_error(
            ProviderKind::OpenAiCompatible,
            reply.status,
            reply.retry_after,
            hint,
        )
        .into()
    }
}

/// The chat-completions body for one attempt.
pub fn completion_body(request: &ProviderRequest) -> Value {
    json!({
        "model": request.model,
        "messages": [
            {"role": "system", "content": request.instructions},
            {"role": "user", "content": user_content(request)},
        ],
        "response_format": {
            "type": "json_schema",
            "json_schema": {
                "name": SCHEMA_NAME,
                // Strict mode accepts only a subset of JSON Schema (every property required,
                // no `minLength`, …). The gateway validates every answer itself.
                "strict": false,
                "schema": request.schema,
            },
        },
        "max_completion_tokens": request.max_output_tokens,
    })
}

/// The user message: the delimited text, followed by the image as a data URL content part.
fn user_content(request: &ProviderRequest) -> Value {
    let Some(image) = &request.image else {
        return json!(request.content);
    };
    let url = format!(
        "data:{};base64,{}",
        image.format.media_type(),
        STANDARD.encode(&image.bytes)
    );
    json!([
        {"type": "text", "text": request.content},
        {"type": "image_url", "image_url": {"url": url}},
    ])
}

/// The embeddings body.
pub fn embeddings_body(request: &ProviderEmbedRequest) -> Value {
    json!({
        "model": request.model,
        "input": request.inputs,
        "encoding_format": "float",
    })
}

impl LlmProvider for OpenAiCompatibleProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::OpenAiCompatible
    }

    fn supports_images(&self) -> bool {
        true
    }

    fn complete<'a>(
        &'a self,
        config: &'a ProviderConfig,
        request: &'a ProviderRequest,
    ) -> BoxFuture<'a, Result<ProviderResponse, ProviderError>> {
        Box::pin(async move {
            let url = format!("{}/chat/completions", base_url(config, DEFAULT_BASE_URL));
            let reply = self
                .http
                .post_json(
                    &url,
                    config.has_stored_endpoint(),
                    Self::headers(config)?,
                    &completion_body(request),
                )
                .await?;
            if !reply.is_success() {
                return Err(Self::failure(&reply));
            }
            let body = reply.json()?;
            // A refusal or an empty answer has no content: it fails validation in the gateway,
            // which then makes its repair attempt.
            let output = body
                .pointer("/choices/0/message/content")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            Ok(ProviderResponse {
                output,
                usage: usage_at(
                    &body,
                    &["/usage/prompt_tokens"],
                    &["/usage/completion_tokens"],
                ),
                model: reported_model(&body, &request.model),
            })
        })
    }

    fn supports_transcription(&self) -> bool {
        true
    }

    fn transcribe<'a>(
        &'a self,
        config: &'a ProviderConfig,
        request: &'a ProviderTranscribeRequest,
    ) -> BoxFuture<'a, Result<ProviderTranscription, ProviderError>> {
        Box::pin(async move {
            let url = format!(
                "{}/audio/transcriptions",
                base_url(config, DEFAULT_BASE_URL)
            );
            // Random, so no audio can hold it.
            let boundary = format!("veytor-{}", Uuid::new_v4().simple());
            let content_type =
                HeaderValue::from_str(&format!("multipart/form-data; boundary={boundary}"))
                    .map_err(|_| LlmError::NotConfigured)?;
            let reply = self
                .http
                .post(
                    &url,
                    config.has_stored_endpoint(),
                    Self::headers(config)?,
                    content_type,
                    transcription_body(request, &boundary),
                )
                .await?;
            if !reply.is_success() {
                return Err(Self::failure(&reply));
            }
            let body = reply.json()?;
            let usage = usage_at(&body, &["/usage/input_tokens"], &["/usage/output_tokens"]);
            let Some(text) = body.get("text").and_then(Value::as_str) else {
                return Err(ProviderError::billed(LlmError::SchemaViolation, usage));
            };
            Ok(ProviderTranscription {
                text: text.to_owned(),
                language: body
                    .get("language")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                model: reported_model(&body, &request.model),
                usage,
            })
        })
    }

    /// The API takes at most 2048 inputs per request.
    fn max_embed_inputs(&self) -> usize {
        2048
    }

    fn embed<'a>(
        &'a self,
        config: &'a ProviderConfig,
        request: &'a ProviderEmbedRequest,
    ) -> BoxFuture<'a, Result<ProviderEmbeddings, ProviderError>> {
        Box::pin(async move {
            let url = format!("{}/embeddings", base_url(config, DEFAULT_BASE_URL));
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
            let usage = usage_at(&body, &["/usage/prompt_tokens"], &[]);
            let mut items: Vec<(u64, Vec<f32>)> = Vec::new();
            for (position, item) in body
                .get("data")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .enumerate()
            {
                let index = item
                    .get("index")
                    .and_then(Value::as_u64)
                    .unwrap_or(position as u64);
                let Some(values) = item.get("embedding").and_then(vector) else {
                    return Err(ProviderError::billed(LlmError::SchemaViolation, usage));
                };
                items.push((index, values));
            }
            items.sort_by_key(|(index, _)| *index);
            // Each vector is paired with its input by `index`, so the indices must be exactly
            // the input positions: a duplicate or a gap would pair vectors with the wrong inputs.
            let exact = items.len() == request.inputs.len()
                && items
                    .iter()
                    .enumerate()
                    .all(|(position, (index, _))| *index == position as u64);
            if !exact {
                return Err(ProviderError::billed(LlmError::SchemaViolation, usage));
            }
            let vectors: Vec<Vec<f32>> = items.into_iter().map(|(_, v)| v).collect();
            Ok(ProviderEmbeddings {
                dimensions: vectors.first().map_or(0, Vec::len),
                vectors,
                model: reported_model(&body, &request.model),
                usage,
            })
        })
    }
}

/// The `multipart/form-data` body of one transcription, delimited by `boundary`: the model, the
/// language when the hint names one, and the file.
pub fn transcription_body(request: &ProviderTranscribeRequest, boundary: &str) -> Vec<u8> {
    let audio = &request.audio;
    // A model name is one line: it cannot open another part.
    let model = request.model.replace(['\r', '\n'], "");
    let mut fields = vec![("model", model), ("response_format", "json".to_owned())];
    if let Some(language) = audio.language() {
        fields.push(("language", language));
    }
    let mut body = Vec::with_capacity(audio.bytes.len() + 512);
    for (name, value) in fields {
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            )
            .as_bytes(),
        );
    }
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{}\"\r\n\
             Content-Type: {}\r\n\r\n",
            audio.media_type.file_name(),
            audio.media_type.as_str()
        )
        .as_bytes(),
    );
    body.extend_from_slice(&audio.bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    body
}

/// The model the provider reports, or the requested one when it reports none.
pub(crate) fn reported_model(body: &Value, requested: &str) -> String {
    body.get("model")
        .and_then(Value::as_str)
        .filter(|model| !model.is_empty())
        .unwrap_or(requested)
        .to_owned()
}
