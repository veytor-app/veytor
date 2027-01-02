//! The deterministic fake provider used by every test in the repository. It needs no network
//! and no key.

mod interview;
pub mod talent_search;

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use tokio::sync::Notify;

use serde_json::{Map, Value};

use crate::ai::credentials::ProviderConfig;
use crate::ai::provider::{
    LlmProvider, ProviderEmbedRequest, ProviderEmbeddings, ProviderError, ProviderKind,
    ProviderRequest, ProviderResponse, ProviderTranscribeRequest, ProviderTranscription,
    estimate_tokens,
};
use crate::ai::{AudioSubject, BoxFuture, LlmError, TokenUsage, ogg};

/// The embedding dimension of the fake when none is configured. For tests only: it is not a
/// production choice.
pub const DEFAULT_FAKE_DIMENSIONS: usize = 768;

/// One scripted answer. Scripted steps are used in order, before any default behavior.
#[derive(Debug)]
pub enum FakeStep {
    /// Answer with this raw output text (it may be invalid JSON or violate the schema).
    Respond(String),
    /// Answer with this raw output text and report `usage` instead of the estimate.
    RespondBilled(String, TokenUsage),
    /// Fail with this error.
    Fail(LlmError),
    /// Fail with this error after reporting `billed` tokens as used.
    FailBilled(LlmError, TokenUsage),
    /// Never answer, so the gateway's request timeout fires.
    Hang,
    /// Signal `started` when the request arrives, then answer with this raw output text once
    /// the test signals `release`. A test changes state while the call is in flight on these
    /// signals, never on a timer.
    Gated {
        output: String,
        started: Arc<Notify>,
        release: Arc<Notify>,
    },
}

/// What one embedding request does, instead of answering at once.
#[derive(Debug)]
pub enum EmbedStep {
    /// Answer by rule, so a later step applies to a later request.
    Answer,
    Fail(LlmError),
    /// Answer with vectors of this size, as a model that was replaced behind the same name.
    Resized(usize),
    /// Signal `started` when the request arrives, then answer by rule once the test signals
    /// `release`.
    Gated {
        started: Arc<Notify>,
        release: Arc<Notify>,
    },
}

/// The `OpusTags` comment the fake reads a transcript from.
pub const FAKE_TRANSCRIPT_COMMENT: &str = "VEYTOR_FAKE_TRANSCRIPT";

/// What one transcription request does, instead of answering at once.
#[derive(Debug)]
pub enum TranscribeStep {
    Fail(LlmError),
    /// Never answer, so the gateway's request timeout fires.
    Hang,
    /// Signal `started` when the request arrives, then answer by rule once the test signals
    /// `release`.
    Gated {
        started: Arc<Notify>,
        release: Arc<Notify>,
    },
}

/// What the fake does with one request.
enum Answer {
    Ready(Result<(String, Option<TokenUsage>), ProviderError>),
    Hang,
    Gated {
        output: String,
        started: Arc<Notify>,
        release: Arc<Notify>,
    },
}

/// A deterministic provider.
///
/// - Completions: the next scripted step, else the response registered for the call's
///   `purpose`, else the smallest instance valid against the schema (required fields only,
///   first enum value, minimum lengths and values).
/// - Token usage: `ceil(characters / 4)` for input (instructions plus content) and output.
/// - Embeddings: a unit-length vector derived from a hash of the text.
/// - Requests are recorded unless history is disabled for a served instance.
#[derive(Debug)]
pub struct FakeProvider {
    record: bool,
    kind: ProviderKind,
    dimensions: usize,
    embeddings: bool,
    embed_batch_limit: usize,
    state: Mutex<State>,
}

#[derive(Debug, Default)]
struct State {
    rules: HashMap<&'static str, fn(&ProviderRequest) -> Value>,
    responses: HashMap<&'static str, Value>,
    marker_responses: Vec<(&'static str, String, Value)>,
    completions: VecDeque<FakeStep>,
    embeds: VecDeque<EmbedStep>,
    requests: Vec<ProviderRequest>,
    embed_requests: Vec<ProviderEmbedRequest>,
    transcriptions: VecDeque<TranscribeStep>,
    transcribe_requests: Vec<ProviderTranscribeRequest>,
}

impl Default for FakeProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeProvider {
    pub fn new() -> Self {
        Self {
            dimensions: DEFAULT_FAKE_DIMENSIONS,
            record: true,
            kind: ProviderKind::Fake,
            embeddings: true,
            embed_batch_limit: usize::MAX,
            state: Mutex::new(State::default()),
        }
    }

    /// Serve fixtures without retaining completion or embedding inputs.
    pub fn non_recording() -> Self {
        Self {
            record: false,
            ..Self::new()
        }
    }

    /// Serves the organizations configured for `kind`, so a test can give one its own account.
    pub fn answering_as(mut self, kind: ProviderKind) -> Self {
        self.kind = kind;
        self
    }

    /// Embeddings with `dimensions` values per vector.
    pub fn with_dimensions(mut self, dimensions: usize) -> Self {
        self.dimensions = dimensions;
        self
    }

    pub fn with_embed_batch_limit(mut self, limit: usize) -> Self {
        self.embed_batch_limit = limit;
        self
    }

    /// A provider that has no embeddings: `embed` returns
    /// `Unsupported { capability: "embeddings" }`.
    pub fn without_embeddings(mut self) -> Self {
        self.embeddings = false;
        self
    }

    /// Always answers calls with this `purpose` with `response` (unless a step is scripted).
    pub fn respond_for(&self, purpose: &'static str, response: Value) {
        self.lock().responses.insert(purpose, response);
    }

    /// Answers calls with `purpose` whose trusted instructions contain `marker` with
    /// `response` (ADR 0005 §5). Scripted steps keep their precedence, then the per-purpose
    /// response, then a marker match. The marker is matched in the instructions only, which
    /// are server text: untrusted input can never pick the answer.
    pub fn respond_for_marker(&self, purpose: &'static str, marker: &str, response: Value) {
        self.lock()
            .marker_responses
            .push((purpose, marker.to_owned(), response));
    }

    /// Answers calls with `purpose` with what `rule` reads from the request (ADR 0016 A9).
    /// Scripted steps and registered responses keep their precedence.
    pub fn respond_with(&self, purpose: &'static str, rule: fn(&ProviderRequest) -> Value) {
        self.lock().rules.insert(purpose, rule);
    }

    /// Queues the next completion answer.
    pub fn script(&self, step: FakeStep) {
        self.lock().completions.push_back(step);
    }

    /// Makes the next embedding request fail with `error`.
    pub fn script_embed_failure(&self, error: LlmError) {
        self.script_embed(EmbedStep::Fail(error));
    }

    /// Queues what the next embedding request without a queued step does.
    pub fn script_embed(&self, step: EmbedStep) {
        self.lock().embeds.push_back(step);
    }

    /// Queues what the next transcription request without a queued step does.
    pub fn script_transcription(&self, step: TranscribeStep) {
        self.lock().transcriptions.push_back(step);
    }

    /// Every transcription request received, in order.
    pub fn transcribe_requests(&self) -> Vec<ProviderTranscribeRequest> {
        self.lock().transcribe_requests.clone()
    }

    /// Every completion request received, in order.
    pub fn requests(&self) -> Vec<ProviderRequest> {
        self.lock().requests.clone()
    }

    /// Every embeddings request received, in order.
    pub fn embed_requests(&self) -> Vec<ProviderEmbedRequest> {
        self.lock().embed_requests.clone()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().expect("fake provider lock")
    }

    /// What to do with `request`: its answer with its scripted usage, a hang, or a gated answer.
    fn answer(&self, request: &ProviderRequest) -> Answer {
        let mut state = self.lock();
        if self.record {
            state.requests.push(request.clone());
        }
        Answer::Ready(match state.completions.pop_front() {
            Some(FakeStep::Respond(output)) => Ok((output, None)),
            Some(FakeStep::RespondBilled(output, usage)) => Ok((output, Some(usage))),
            Some(FakeStep::Fail(error)) => Err(error.into()),
            Some(FakeStep::FailBilled(error, billed)) => Err(ProviderError::billed(error, billed)),
            Some(FakeStep::Hang) => return Answer::Hang,
            Some(FakeStep::Gated {
                output,
                started,
                release,
            }) => {
                return Answer::Gated {
                    output,
                    started,
                    release,
                };
            }
            None => {
                let value = state
                    .responses
                    .get(request.purpose)
                    .cloned()
                    .or_else(|| {
                        state
                            .marker_responses
                            .iter()
                            .find(|(purpose, marker, _)| {
                                *purpose == request.purpose
                                    && request.instructions.contains(marker.as_str())
                            })
                            .map(|(_, _, response)| response.clone())
                    })
                    .or_else(|| state.rules.get(request.purpose).map(|rule| rule(request)))
                    .unwrap_or_else(|| minimal_instance(&request.schema, &request.schema));
                Ok((value.to_string(), None))
            }
        })
    }
}

impl LlmProvider for FakeProvider {
    fn kind(&self) -> ProviderKind {
        self.kind
    }

    fn complete<'a>(
        &'a self,
        config: &'a ProviderConfig,
        request: &'a ProviderRequest,
    ) -> BoxFuture<'a, Result<ProviderResponse, ProviderError>> {
        Box::pin(async move {
            let (output, usage) = match self.answer(request) {
                Answer::Ready(answer) => answer?,
                Answer::Hang => return std::future::pending().await,
                Answer::Gated {
                    output,
                    started,
                    release,
                } => {
                    started.notify_one();
                    release.notified().await;
                    (output, None)
                }
            };
            let input_chars =
                request.instructions.chars().count() + request.content.chars().count();
            Ok(ProviderResponse {
                usage: usage.unwrap_or(TokenUsage {
                    input: estimate_tokens(input_chars),
                    output: estimate_tokens(output.chars().count()),
                }),
                output,
                model: config.model.clone(),
            })
        })
    }

    fn supports_images(&self) -> bool {
        true
    }

    fn supports_transcription(&self) -> bool {
        true
    }

    /// A screening message: the text of its [`FAKE_TRANSCRIPT_COMMENT`], so tests never need a
    /// real voice. An interview turn, whose browser clip holds no text: the line of the script
    /// that the job title names with `[[interview-script:<name>]]`, at the turn's attempt and
    /// answer. Without a line, the audio is refused with status 422.
    fn transcribe<'a>(
        &'a self,
        config: &'a ProviderConfig,
        request: &'a ProviderTranscribeRequest,
    ) -> BoxFuture<'a, Result<ProviderTranscription, ProviderError>> {
        Box::pin(async move {
            let step = {
                let mut state = self.lock();
                if self.record {
                    state.transcribe_requests.push(request.clone());
                }
                state.transcriptions.pop_front()
            };
            match step {
                Some(TranscribeStep::Fail(error)) => return Err(error.into()),
                Some(TranscribeStep::Hang) => return std::future::pending().await,
                Some(TranscribeStep::Gated { started, release }) => {
                    started.notify_one();
                    release.notified().await;
                }
                None => {}
            }
            let text = match &request.audio.subject {
                AudioSubject::ScreeningMessage => {
                    ogg::opus_comment(&request.audio.bytes, FAKE_TRANSCRIPT_COMMENT)
                }
                AudioSubject::InterviewTurn {
                    job_title,
                    attempt,
                    answer,
                } => interview::answer(job_title, *attempt, *answer).map(str::to_owned),
            }
            .ok_or(LlmError::ProviderRejected { status: 422 })?;
            Ok(ProviderTranscription {
                text,
                language: request.audio.language(),
                model: config.model.clone(),
                usage: TokenUsage::default(),
            })
        })
    }

    fn supports_embeddings(&self) -> bool {
        self.embeddings
    }

    fn max_embed_inputs(&self) -> usize {
        self.embed_batch_limit
    }

    fn embed<'a>(
        &'a self,
        _config: &'a ProviderConfig,
        request: &'a ProviderEmbedRequest,
    ) -> BoxFuture<'a, Result<ProviderEmbeddings, ProviderError>> {
        Box::pin(async move {
            if !self.embeddings {
                return Err(LlmError::Unsupported {
                    capability: "embeddings",
                }
                .into());
            }
            let step = {
                let mut state = self.lock();
                if self.record {
                    state.embed_requests.push(request.clone());
                }
                state.embeds.pop_front()
            };
            let mut dimensions = self.dimensions;
            match step {
                Some(EmbedStep::Resized(size)) => dimensions = size,
                Some(EmbedStep::Fail(error)) => return Err(error.into()),
                Some(EmbedStep::Gated { started, release }) => {
                    started.notify_one();
                    release.notified().await;
                }
                Some(EmbedStep::Answer) | None => {}
            }
            let chars = request.inputs.iter().map(|t| t.chars().count()).sum();
            Ok(ProviderEmbeddings {
                vectors: request
                    .inputs
                    .iter()
                    .map(|text| embedding(text, dimensions))
                    .collect(),
                model: request.model.clone(),
                dimensions,
                usage: TokenUsage {
                    input: estimate_tokens(chars),
                    output: 0,
                },
            })
        })
    }
}

/// A unit-length vector derived from a 64-bit FNV-1a hash of `text`, expanded with SplitMix64.
/// Equal text gives an equal vector.
pub fn embedding(text: &str, dimensions: usize) -> Vec<f32> {
    let mut seed = text.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
    });
    let mut vector: Vec<f64> = (0..dimensions)
        .map(|_| {
            seed = seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = seed;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^= z >> 31;
            // Top 53 bits as a float in [-1, 1).
            (z >> 11) as f64 / (1_u64 << 52) as f64 - 1.0
        })
        .collect();
    let norm = vector.iter().map(|v| v * v).sum::<f64>().sqrt();
    if norm > 0.0 {
        vector.iter_mut().for_each(|v| *v /= norm);
    }
    vector.into_iter().map(|v| v as f32).collect()
}

/// The smallest instance of `schema`: required properties only, the first enum value, and
/// minimum lengths, counts, and values. Local `$ref`s (`#/...`) resolve against `root`.
pub fn minimal_instance(schema: &Value, root: &Value) -> Value {
    let Value::Object(schema) = schema else {
        return Value::Null;
    };
    if let Some(Value::String(reference)) = schema.get("$ref")
        && let Some(target) = reference.strip_prefix('#').and_then(|p| root.pointer(p))
    {
        return minimal_instance(target, root);
    }
    if let Some(value) = schema.get("const") {
        return value.clone();
    }
    if let Some(Value::Array(values)) = schema.get("enum")
        && let Some(first) = values.first()
    {
        return first.clone();
    }
    for key in ["anyOf", "oneOf", "allOf"] {
        if let Some(Value::Array(options)) = schema.get(key)
            && let Some(first) = options.first()
        {
            return minimal_instance(first, root);
        }
    }
    let kind = match schema.get("type") {
        Some(Value::String(kind)) => kind.as_str(),
        Some(Value::Array(kinds)) => kinds
            .iter()
            .filter_map(Value::as_str)
            .find(|k| *k != "null")
            .unwrap_or("null"),
        _ if schema.contains_key("properties") => "object",
        _ => "null",
    };
    let min = |key: &str| schema.get(key).and_then(Value::as_u64).unwrap_or(0);
    match kind {
        "object" => {
            let properties = schema.get("properties").and_then(Value::as_object);
            let mut object = Map::new();
            for name in schema
                .get("required")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                let property = properties
                    .and_then(|p| p.get(name))
                    .cloned()
                    .unwrap_or(Value::Bool(true));
                object.insert(name.to_owned(), minimal_instance(&property, root));
            }
            Value::Object(object)
        }
        "array" => {
            let item = schema
                .get("items")
                .map_or(Value::Null, |items| minimal_instance(items, root));
            Value::Array(vec![item; usize::try_from(min("minItems")).unwrap_or(0)])
        }
        "string" => Value::String("a".repeat(usize::try_from(min("minLength")).unwrap_or(0))),
        "integer" => {
            let value = lower_bound(schema).map_or(0, |(bound, exclusive)| {
                let floor = bound.ceil();
                let floor = if exclusive && floor == bound {
                    floor + 1.0
                } else {
                    floor
                };
                floor as i64
            });
            Value::from(value)
        }
        "number" => {
            let value =
                lower_bound(schema).map_or(
                    0.0,
                    |(bound, exclusive)| {
                        if exclusive { bound + 1.0 } else { bound }
                    },
                );
            Value::from(value)
        }
        "boolean" => Value::Bool(false),
        _ => Value::Null,
    }
}

/// The lower bound and whether it is exclusive.
fn lower_bound(schema: &Map<String, Value>) -> Option<(f64, bool)> {
    if let Some(bound) = schema.get("exclusiveMinimum").and_then(Value::as_f64) {
        return Some((bound, true));
    }
    let bound = schema.get("minimum").and_then(Value::as_f64)?;
    let exclusive = schema.get("exclusiveMinimum") == Some(&Value::Bool(true));
    Some((bound, exclusive))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn minimal_instance_is_valid_for_common_schemas() {
        let schema = json!({
            "type": "object",
            "required": ["name", "skills", "level", "years", "score", "remote", "ref", "maybe"],
            "properties": {
                "name": {"type": "string", "minLength": 2},
                "skills": {"type": "array", "minItems": 1, "items": {"type": "string"}},
                "level": {"enum": ["junior", "senior"]},
                "years": {"type": "integer", "minimum": 1},
                "score": {"type": "number", "exclusiveMinimum": 0.5},
                "remote": {"type": "boolean"},
                "ref": {"$ref": "#/$defs/Place"},
                "maybe": {"type": ["null", "string"]},
                "optional": {"type": "string", "minLength": 3}
            },
            "$defs": {"Place": {"type": "object", "required": ["city"], "properties": {"city": {"type": "string"}}}}
        });
        let instance = minimal_instance(&schema, &schema);
        assert!(
            crate::ai::JsonSchema::new(schema)
                .unwrap()
                .is_valid(&instance),
            "{instance}"
        );
        assert_eq!(instance["level"], "junior");
        assert!(instance.get("optional").is_none());
    }

    #[test]
    fn embeddings_are_unit_length_and_deterministic() {
        let a = embedding("rust engineer", 768);
        assert_eq!(a.len(), 768);
        let norm: f32 = a.iter().map(|v| v * v).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-4, "{norm}");
        assert_eq!(a, embedding("rust engineer", 768));
        assert_ne!(a, embedding("rust engineers", 768));
    }
}
