//! The provider contract harness: a mock provider HTTP server on the loopback interface, the
//! recorded fixtures under `tests/fixtures/llm/<provider>/`, and a gateway wired to one real
//! adapter. No test reaches the network.
#![allow(dead_code)]

use std::collections::{BTreeMap, VecDeque};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ats_core::ai::provider::ProviderKind;
use ats_core::ai::{
    AiCallContext, GatewaySettings, InMemoryUsageStore, JsonSchema, Label, LlmGateway, ManualClock,
    ProviderConfig, ProviderHttp, StaticCredentialResolver, StructuredRequest, UntrustedInput,
    adapter_for,
};
use ats_core::secret::Secret;
use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, Method, Response, StatusCode, Uri};
use jiff::Timestamp;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use uuid::Uuid;

/// A key that only exists in these tests. It is never a real key.
pub const TEST_KEY: &str = "test-key-not-real-7c1d0e";
pub const MODEL: &str = "test-model";
pub const EMBEDDING_MODEL: &str = "test-embed";
pub const PURPOSE: &str = "test.extract";
pub const INSTRUCTIONS: &str = "Extract the candidate's skills as JSON.";
pub const RESUME: &str = "Ana knows Rust and PostgreSQL.";
pub const MAX_OUTPUT_TOKENS: u32 = 256;
/// Distinct from every backoff and `Retry-After` in the fixtures, so the harness clock can hold
/// exactly this sleep.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(3600);
/// Replaces the per-call delimiter nonce in snapshots.
pub const NONCE_PLACEHOLDER: &str = "NONCE";

#[derive(Debug, Deserialize, PartialEq)]
pub struct Skills {
    pub skills: Vec<String>,
}

pub fn skills_schema() -> JsonSchema {
    JsonSchema::new(json!({
        "type": "object",
        "required": ["skills"],
        "properties": {"skills": {"type": "array", "items": {"type": "string"}}},
        "additionalProperties": false
    }))
    .unwrap()
}

pub fn structured_request() -> StructuredRequest {
    StructuredRequest {
        instructions: INSTRUCTIONS.to_owned(),
        untrusted: vec![UntrustedInput::new(Label::new("resume").unwrap(), RESUME)],
        schema: skills_schema(),
        max_output_tokens: MAX_OUTPUT_TOKENS,
    }
}

pub fn ctx(organization_id: Uuid) -> AiCallContext {
    AiCallContext {
        organization_id,
        purpose: PURPOSE,
        request_id: "req-contract".to_owned(),
    }
}

pub fn start() -> Timestamp {
    "2026-11-30T10:15:30Z".parse().unwrap()
}

/// One adapter under test.
#[derive(Debug, Clone, Copy)]
pub struct Case {
    pub kind: ProviderKind,
    /// The fixture directory under `tests/fixtures/llm/`.
    pub dir: &'static str,
    /// The base-URL path the adapter is configured with, as the provider documents it.
    pub base_path: &'static str,
    pub completion_path: &'static str,
    /// `None` when the provider has no embeddings.
    pub embeddings_path: Option<&'static str>,
    /// The documented key header and its expected value; `None` for a provider without keys.
    pub key_header: Option<(&'static str, &'static str)>,
}

pub const CASES: [Case; 4] = [
    Case {
        kind: ProviderKind::OpenAiCompatible,
        dir: "openai-compatible",
        base_path: "/v1",
        completion_path: "/v1/chat/completions",
        embeddings_path: Some("/v1/embeddings"),
        key_header: Some(("authorization", "Bearer test-key-not-real-7c1d0e")),
    },
    Case {
        kind: ProviderKind::Anthropic,
        dir: "anthropic",
        base_path: "/v1",
        completion_path: "/v1/messages",
        embeddings_path: None,
        key_header: Some(("x-api-key", TEST_KEY)),
    },
    Case {
        kind: ProviderKind::Gemini,
        dir: "gemini",
        base_path: "/v1beta",
        completion_path: "/v1beta/models/test-model:generateContent",
        embeddings_path: Some("/v1beta/models/test-embed:batchEmbedContents"),
        key_header: Some(("x-goog-api-key", TEST_KEY)),
    },
    Case {
        kind: ProviderKind::Ollama,
        dir: "ollama",
        base_path: "",
        completion_path: "/api/chat",
        embeddings_path: Some("/api/embed"),
        key_header: None,
    },
];

pub fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/llm")
}

/// A recorded provider answer: `{"status": …, "headers": {…}, "body": <JSON>}`, or `raw_body`
/// for a body that is not JSON.
#[derive(Debug, Clone, Deserialize)]
pub struct Fixture {
    pub status: u16,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub body: Option<Value>,
    #[serde(default)]
    pub raw_body: Option<String>,
}

impl Fixture {
    pub fn load(case: &Case, name: &str) -> Self {
        let path = fixtures_dir().join(case.dir).join(format!("{name}.json"));
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|err| panic!("read {}: {err}", path.display()));
        serde_json::from_str(&text).unwrap_or_else(|err| panic!("parse {}: {err}", path.display()))
    }

    pub fn redirect_to(location: &str) -> Self {
        Self {
            status: 307,
            headers: BTreeMap::from([("location".to_owned(), location.to_owned())]),
            body: None,
            raw_body: None,
        }
    }

    fn response(&self) -> Response<Body> {
        let mut builder = Response::builder().status(self.status);
        for (name, value) in &self.headers {
            builder = builder.header(name, value);
        }
        let body = match (&self.body, &self.raw_body) {
            (Some(value), _) => {
                builder = builder.header("content-type", "application/json");
                Body::from(value.to_string())
            }
            (None, Some(raw)) => Body::from(raw.clone()),
            (None, None) => Body::empty(),
        };
        builder.body(body).expect("fixture response")
    }
}

/// One request the mock server received.
#[derive(Debug, Clone)]
pub struct Captured {
    pub method: Method,
    /// The path and the query string, as sent.
    pub target: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Captured {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).expect("request body is JSON")
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    /// Everything the request sent, as text, for leak checks.
    pub fn everything(&self) -> String {
        let headers: Vec<String> = self
            .headers
            .iter()
            .map(|(n, v)| format!("{n}: {v}"))
            .collect();
        format!(
            "{} {}\n{}\n{}",
            self.method,
            self.target,
            headers.join("\n"),
            String::from_utf8_lossy(&self.body)
        )
    }
}

#[derive(Default)]
struct MockState {
    replies: VecDeque<Fixture>,
    last: Option<Fixture>,
    requests: Vec<Captured>,
}

/// A mock provider on `127.0.0.1:0`. It answers with the scripted fixtures in order and then
/// repeats the last one; it records every request.
pub struct MockProvider {
    addr: SocketAddr,
    state: Arc<Mutex<MockState>>,
    shutdown: Option<oneshot::Sender<()>>,
}

impl MockProvider {
    pub async fn start(replies: Vec<Fixture>) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind the loopback interface");
        let addr = listener.local_addr().expect("local address");
        assert!(addr.ip().is_loopback());
        let state = Arc::new(Mutex::new(MockState {
            replies: replies.into(),
            ..MockState::default()
        }));
        let handler_state = state.clone();
        let app = axum::Router::new().fallback(
            move |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| {
                let state = handler_state.clone();
                async move {
                    let mut state = state.lock().unwrap();
                    state.requests.push(Captured {
                        method,
                        target: uri
                            .path_and_query()
                            .map(|pq| pq.as_str().to_owned())
                            .unwrap_or_default(),
                        headers: headers
                            .iter()
                            .map(|(n, v)| {
                                (
                                    n.as_str().to_owned(),
                                    String::from_utf8_lossy(v.as_bytes()).into_owned(),
                                )
                            })
                            .collect(),
                        body: body.to_vec(),
                    });
                    let reply = match state.replies.pop_front() {
                        Some(reply) => {
                            state.last = Some(reply.clone());
                            reply
                        }
                        None => state.last.clone().unwrap_or(Fixture {
                            status: StatusCode::NOT_FOUND.as_u16(),
                            headers: BTreeMap::new(),
                            body: None,
                            raw_body: None,
                        }),
                    };
                    reply.response()
                }
            },
        );
        let (shutdown, stop) = oneshot::channel();
        tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = stop.await;
                })
                .await
                .expect("mock provider server");
        });
        Self {
            addr,
            state,
            shutdown: Some(shutdown),
        }
    }

    /// `http://127.0.0.1:<port><path>`.
    pub fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }

    pub fn requests(&self) -> Vec<Captured> {
        self.state.lock().unwrap().requests.clone()
    }
}

impl Drop for MockProvider {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
    }
}

pub struct Harness {
    pub gateway: LlmGateway,
    pub store: Arc<InMemoryUsageStore>,
    pub clock: Arc<ManualClock>,
    pub mock: MockProvider,
}

impl Harness {
    /// A gateway with `case`'s real adapter, pointed at a mock server serving `replies`.
    pub async fn new(case: &Case, replies: Vec<Fixture>) -> Self {
        Self::with_settings(case, replies, GatewaySettings::default()).await
    }

    /// [`Harness::new`] with `settings` (its request timeout is always [`REQUEST_TIMEOUT`]).
    pub async fn with_settings(
        case: &Case,
        replies: Vec<Fixture>,
        settings: GatewaySettings,
    ) -> Self {
        // The mock server answers every request; hold the request timeout and allow backoff.
        let clock = ManualClock::new(start()).holding(REQUEST_TIMEOUT);
        Self::with_clock(case, replies, settings, clock).await
    }

    pub async fn with_clock(
        case: &Case,
        replies: Vec<Fixture>,
        settings: GatewaySettings,
        clock: ManualClock,
    ) -> Self {
        let mock = MockProvider::start(replies).await;
        let clock = Arc::new(clock);
        let store = Arc::new(InMemoryUsageStore::new());
        let config = ProviderConfig {
            endpoint_source: ats_core::ai::EndpointSource::Operator,
            provider: case.kind,
            // Always the mock server: no test uses a provider's default URL.
            base_url: Some(mock.url(case.base_path)),
            model: MODEL.to_owned(),
            api_key: Secret::new(if case.key_header.is_some() {
                TEST_KEY.to_owned()
            } else {
                String::new()
            }),
            // Only providers with embeddings get an embedding model, as in production: the
            // gateway must answer Anthropic's `Unsupported` before it looks for one.
            embedding_model: case.embeddings_path.map(|_| EMBEDDING_MODEL.to_owned()),
            account_generation: None,
        };
        let http = ProviderHttp::direct(clock.clone()).expect("http client");
        let settings = GatewaySettings {
            request_timeout: REQUEST_TIMEOUT,
            ..settings
        };
        let gateway = LlmGateway::new(
            settings,
            Arc::new(StaticCredentialResolver::new(config)),
            store.clone(),
            clock.clone(),
        )
        .with_provider(adapter_for(case.kind, &http));
        Self {
            gateway,
            store,
            clock,
            mock,
        }
    }
}

/// Replaces the per-call nonce of the delimiter tags with [`NONCE_PLACEHOLDER`].
pub fn without_nonce(text: &str) -> String {
    let Some(at) = text.find("<untrusted-") else {
        return text.to_owned();
    };
    let start = at + "<untrusted-".len();
    let nonce = &text[start..start + 32];
    assert!(nonce.bytes().all(|b| b.is_ascii_hexdigit()), "{nonce}");
    text.replace(nonce, NONCE_PLACEHOLDER)
}

/// Compares `actual` with the committed snapshot `<case>/<name>.json`.
///
/// With `VEYTOR_UPDATE_SNAPSHOTS=1`, writes the snapshot instead (review the diff before
/// committing it).
pub fn assert_snapshot(case: &Case, name: &str, actual: &Value) {
    let path = fixtures_dir().join(case.dir).join(format!("{name}.json"));
    let pretty = format!("{}\n", serde_json::to_string_pretty(actual).unwrap());
    if std::env::var("VEYTOR_UPDATE_SNAPSHOTS")
        .or_else(|_| std::env::var("TALVORO_UPDATE_SNAPSHOTS"))
        .as_deref()
        == Ok("1")
    {
        std::fs::write(&path, &pretty).expect("write snapshot");
        return;
    }
    let committed = std::fs::read_to_string(&path)
        .unwrap_or_else(|err| panic!("read snapshot {}: {err}", path.display()));
    let committed: Value = serde_json::from_str(&committed).expect("snapshot is JSON");
    assert_eq!(
        &committed,
        actual,
        "{}: the request body differs from the snapshot {}; actual:\n{pretty}",
        case.dir,
        path.display()
    );
}
