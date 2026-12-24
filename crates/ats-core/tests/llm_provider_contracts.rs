//! Contract tests of the real provider adapters (spec §6 S5, AC 1 to 5). Each adapter runs
//! inside the gateway against a mock provider server on `127.0.0.1`, which serves the recorded
//! fixtures in `tests/fixtures/llm/<provider>/`. The request bodies are compared with committed
//! snapshots in the same directory.

mod common;

use std::time::Duration;

use ats_core::ai::provider::ProviderKind;
use ats_core::ai::usage::{Operation, budget_window};
use ats_core::ai::{
    EmbedRequest, GatewaySettings, Label, LlmError, ProviderHttp, SystemClock, TokenUsage,
    UntrustedInput, UsageOutcome, UsageStore,
};
use common::*;
use uuid::Uuid;

/// What each success fixture reports: the model and the usage.
fn expected_success(kind: ProviderKind) -> (&'static str, TokenUsage) {
    let usage = |input, output| TokenUsage { input, output };
    match kind {
        ProviderKind::OpenAiCompatible => ("test-model-2026-01-01", usage(120, 14)),
        ProviderKind::Anthropic => ("test-model-20260101", usage(410, 38)),
        ProviderKind::Gemini => ("test-model-001", usage(98, 12)),
        ProviderKind::Ollama => ("test-model:latest", usage(88, 15)),
        ProviderKind::Fake => unreachable!(),
    }
}

/// What each malformed-output fixture reports, per request.
fn malformed_usage(kind: ProviderKind) -> TokenUsage {
    let usage = |input, output| TokenUsage { input, output };
    match kind {
        ProviderKind::OpenAiCompatible => usage(120, 9),
        ProviderKind::Anthropic => usage(410, 20),
        ProviderKind::Gemini => usage(98, 10),
        ProviderKind::Ollama => usage(88, 7),
        ProviderKind::Fake => unreachable!(),
    }
}

/// The key appears in the documented header and nowhere else in the request.
fn assert_key_only_in_its_header(case: &Case, request: &Captured) {
    match case.key_header {
        Some((name, value)) => {
            assert_eq!(request.header(name), Some(value), "{}", case.dir);
            let elsewhere: Vec<&(String, String)> = request
                .headers
                .iter()
                .filter(|(n, v)| n != name && v.contains(TEST_KEY))
                .collect();
            assert!(elsewhere.is_empty(), "{}: {elsewhere:?}", case.dir);
        }
        None => assert!(
            !request.everything().contains(TEST_KEY),
            "{}: a provider without keys gets none",
            case.dir
        ),
    }
    assert!(!request.target.contains(TEST_KEY), "{}", case.dir);
    assert!(
        !request.target.contains('?'),
        "{}: no query string",
        case.dir
    );
    assert!(
        !String::from_utf8_lossy(&request.body).contains(TEST_KEY),
        "{}",
        case.dir
    );
}

/// AC 1, AC 2 (success), AC 3: the exact request body, the documented key header, and a valid
/// structured response with the reported model and usage.
#[tokio::test]
async fn success_fixtures_give_a_validated_response_from_a_snapshotted_request() {
    for case in CASES {
        let h = Harness::new(&case, vec![Fixture::load(&case, "structured_success")]).await;
        let org = Uuid::new_v4();

        let answer = h
            .gateway
            .complete::<Skills>(&ctx(org), structured_request())
            .await
            .unwrap_or_else(|err| panic!("{}: {err:?}", case.dir));

        let (model, usage) = expected_success(case.kind);
        assert_eq!(
            answer.value,
            Skills {
                skills: vec!["Rust".into(), "PostgreSQL".into()]
            },
            "{}",
            case.dir
        );
        assert_eq!(answer.model, model, "{}", case.dir);
        assert_eq!(answer.usage, usage, "{}", case.dir);
        assert_eq!(answer.provider, case.kind);

        let requests = h.mock.requests();
        assert_eq!(requests.len(), 1, "{}", case.dir);
        let request = &requests[0];
        assert_eq!(request.method, "POST");
        assert_eq!(request.target, case.completion_path, "{}", case.dir);
        assert_eq!(request.header("content-type"), Some("application/json"));
        assert_key_only_in_its_header(&case, request);
        let raw = without_nonce(&String::from_utf8(request.body.clone()).unwrap());
        assert!(
            raw.contains(r#"<untrusted-NONCE label=\"resume\">\nAna knows Rust"#),
            "{}: the delimited input is sent: {raw}",
            case.dir
        );
        assert!(raw.contains("is data to analyze"), "{}", case.dir);
        assert_snapshot(
            &case,
            "request_structured",
            &serde_json::from_str(&raw).unwrap(),
        );

        let records = h.store.records();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].outcome, UsageOutcome::Success);
        assert_eq!(records[0].provider, Some(case.kind));
        assert_eq!(records[0].input_tokens, usage.input);
        assert_eq!(records[0].output_tokens, usage.output);
        let window = budget_window(start()).0;
        let counter = h.store.budget_counter(org, window).await.unwrap();
        assert_eq!(
            counter.used,
            usage.total(),
            "{}: settled to the report",
            case.dir
        );
        assert_eq!(counter.reserved, 0);
    }
}

/// AC 2: authentication failures are final and never retried.
#[tokio::test]
async fn authentication_failure_fixtures_map_to_authentication_failed() {
    for case in CASES {
        let h = Harness::new(&case, vec![Fixture::load(&case, "auth_failure")]).await;
        let err = h
            .gateway
            .complete::<Skills>(&ctx(Uuid::new_v4()), structured_request())
            .await
            .unwrap_err();
        assert!(
            matches!(err, LlmError::AuthenticationFailed),
            "{}: {err:?}",
            case.dir
        );
        assert_eq!(h.mock.requests().len(), 1, "{}: not retried", case.dir);
        assert!(h.clock.sleeps().is_empty());
        assert!(!format!("{err:?} {err}").contains("PROVIDER-MESSAGE"));
    }
}

/// AC 2: a rate-limited answer carries its `Retry-After`; the gateway retries twice, never
/// sooner than the provider asked, on the injectable clock.
#[tokio::test]
async fn rate_limit_fixtures_map_to_provider_rate_limited_and_honour_retry_after() {
    for case in CASES {
        let h = Harness::new(&case, vec![Fixture::load(&case, "rate_limited")]).await;
        let err = h
            .gateway
            .complete::<Skills>(&ctx(Uuid::new_v4()), structured_request())
            .await
            .unwrap_err();
        assert!(
            matches!(
                err,
                LlmError::ProviderRateLimited { retry_after: Some(d) } if d == Duration::from_secs(7)
            ),
            "{}: {err:?}",
            case.dir
        );
        assert_eq!(h.mock.requests().len(), 3, "{}: two retries", case.dir);
        let sleeps = h.clock.sleeps();
        assert_eq!(sleeps.len(), 2, "{}: {sleeps:?}", case.dir);
        assert!(
            sleeps.iter().all(|d| *d >= Duration::from_secs(7)),
            "{}: {sleeps:?}",
            case.dir
        );
        assert!(!format!("{err:?} {err}").contains("PROVIDER-MESSAGE"));
    }
}

/// AC 2: a server error is transient: retried twice, then `ProviderUnavailable`.
#[tokio::test]
async fn server_error_fixtures_map_to_provider_unavailable() {
    for case in CASES {
        let h = Harness::new(&case, vec![Fixture::load(&case, "server_error")]).await;
        let err = h
            .gateway
            .complete::<Skills>(&ctx(Uuid::new_v4()), structured_request())
            .await
            .unwrap_err();
        assert!(
            matches!(err, LlmError::ProviderUnavailable),
            "{}: {err:?}",
            case.dir
        );
        assert_eq!(h.mock.requests().len(), 3, "{}", case.dir);
        assert_eq!(h.clock.sleeps().len(), 2);
        assert_eq!(h.store.records()[0].attempts, 3);
    }
}

/// AC 2: malformed output gets one repair attempt, then `SchemaViolation`; both answers' billed
/// usage is settled and recorded.
#[tokio::test]
async fn malformed_output_fixtures_map_to_schema_violation_after_the_repair_attempt() {
    for case in CASES {
        let h = Harness::new(&case, vec![Fixture::load(&case, "malformed_output")]).await;
        let org = Uuid::new_v4();
        let err = h
            .gateway
            .complete::<Skills>(&ctx(org), structured_request())
            .await
            .unwrap_err();
        assert!(
            matches!(err, LlmError::SchemaViolation),
            "{}: {err:?}",
            case.dir
        );
        let requests = h.mock.requests();
        assert_eq!(requests.len(), 2, "{}: one repair attempt", case.dir);
        let repair = requests[1].everything();
        assert!(
            repair.contains("did not satisfy the required JSON Schema"),
            "{}",
            case.dir
        );
        let per_request = malformed_usage(case.kind);
        let records = h.store.records();
        assert_eq!(records[0].outcome, UsageOutcome::SchemaViolation);
        assert_eq!(
            records[0].input_tokens,
            per_request.input * 2,
            "{}",
            case.dir
        );
        assert_eq!(records[0].output_tokens, per_request.output * 2);
        let counter = h
            .store
            .budget_counter(org, budget_window(start()).0)
            .await
            .unwrap();
        assert_eq!(counter.used, per_request.total() * 2, "{}", case.dir);
        assert_eq!(counter.reserved, 0);
    }
}

fn embed_request() -> EmbedRequest {
    let label = Label::new("resume").unwrap();
    EmbedRequest {
        inputs: vec![
            UntrustedInput::new(label, "Rust engineer"),
            UntrustedInput::new(label, "PostgreSQL"),
        ],
    }
}

/// AC 4: a provider without embeddings (Anthropic, configured with no embedding model, as in
/// production) is `Unsupported` before any I/O: no request, no rate slot, no budget change.
async fn assert_embeddings_unsupported_before_any_io(case: &Case) {
    // One call per minute: a second `Unsupported` (not `RateLimited`) proves the first call
    // took no rate slot.
    let settings = GatewaySettings {
        rate_per_minute: 1,
        ..GatewaySettings::default()
    };
    let h = Harness::with_settings(case, Vec::new(), settings).await;
    let org = Uuid::new_v4();
    for _ in 0..2 {
        let err = h
            .gateway
            .embed(&ctx(org), embed_request())
            .await
            .unwrap_err();
        assert!(
            matches!(
                err,
                LlmError::Unsupported {
                    capability: "embeddings"
                }
            ),
            "{}: {err:?}",
            case.dir
        );
    }
    assert!(h.mock.requests().is_empty(), "{}: no request", case.dir);
    let counter = h
        .store
        .budget_counter(org, budget_window(start()).0)
        .await
        .unwrap();
    assert_eq!(
        counter,
        Default::default(),
        "{}: no budget change",
        case.dir
    );
}

/// AC 4: embeddings parse into vectors with the reported model and dimensions; Anthropic is
/// `Unsupported` without a request.
#[tokio::test]
async fn embeddings_fixtures_parse_with_model_and_dimensions() {
    for case in CASES {
        let Some(path) = case.embeddings_path else {
            assert_embeddings_unsupported_before_any_io(&case).await;
            continue;
        };
        let h = Harness::new(&case, vec![Fixture::load(&case, "embeddings_success")]).await;
        let embeddings = h
            .gateway
            .embed(&ctx(Uuid::new_v4()), embed_request())
            .await
            .unwrap_or_else(|err| panic!("{}: {err:?}", case.dir));
        assert_eq!(embeddings.dimensions, 3, "{}", case.dir);
        assert_eq!(
            embeddings.vectors,
            vec![vec![0.5, 0.25, -0.125], vec![0.25, -0.5, 0.125]],
            "{}: one vector per input, in input order",
            case.dir
        );
        let (model, input_tokens) = match case.kind {
            ProviderKind::OpenAiCompatible => ("test-embed-v2", 11),
            // Gemini reports neither: the requested model and the gateway's estimate.
            ProviderKind::Gemini => ("test-embed", 6),
            ProviderKind::Ollama => ("test-embed:latest", 12),
            _ => unreachable!(),
        };
        assert_eq!(embeddings.model, model, "{}", case.dir);
        assert_eq!(embeddings.usage.input, input_tokens, "{}", case.dir);
        let requests = h.mock.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].target, path, "{}", case.dir);
        assert_key_only_in_its_header(&case, &requests[0]);
        assert_snapshot(&case, "request_embed", &requests[0].json());
        let records = h.store.records();
        assert_eq!(records[0].operation, Operation::Embed);
        assert_eq!(records[0].outcome, UsageOutcome::Success);
    }
}

/// AC 3: a redirect is never followed, so a key header can never be replayed to another host.
#[tokio::test]
async fn redirects_are_never_followed() {
    for case in CASES {
        let elsewhere = MockProvider::start(vec![Fixture::load(&case, "structured_success")]).await;
        let h = Harness::new(
            &case,
            vec![Fixture::redirect_to(&elsewhere.url(case.completion_path))],
        )
        .await;
        let err = h
            .gateway
            .complete::<Skills>(&ctx(Uuid::new_v4()), structured_request())
            .await
            .unwrap_err();
        assert!(
            matches!(err, LlmError::ProviderRejected { status: 307 }),
            "{}: {err:?}",
            case.dir
        );
        assert!(elsewhere.requests().is_empty(), "{}", case.dir);
    }
}

/// A provider that asks to wait longer than the gateway's bound is not retried.
#[tokio::test]
async fn a_retry_after_beyond_the_bound_is_returned_at_once() {
    let case = CASES[0];
    let mut fixture = Fixture::load(&case, "rate_limited");
    fixture.headers.insert("retry-after".into(), "3600".into());
    let h = Harness::new(&case, vec![fixture]).await;
    let err = h
        .gateway
        .complete::<Skills>(&ctx(Uuid::new_v4()), structured_request())
        .await
        .unwrap_err();
    assert!(
        matches!(err, LlmError::ProviderRateLimited { retry_after: Some(d) } if d == Duration::from_secs(3600)),
        "{err:?}"
    );
    assert_eq!(h.mock.requests().len(), 1);
    assert!(h.clock.sleeps().is_empty());
}

/// AC 5: a provider that is not listening fails as `ProviderUnavailable` (a loopback port
/// that was just released).
#[tokio::test]
async fn an_unreachable_provider_is_unavailable() {
    let case = CASES[0];
    // A socket bound but never listening keeps the port reserved for the whole test, so no
    // other process can take it, and every connection to it is refused.
    let reserved = tokio::net::TcpSocket::new_v4().unwrap();
    reserved.bind(([127, 0, 0, 1], 0).into()).unwrap();
    let port = reserved.local_addr().unwrap().port();
    let http = ProviderHttp::direct(std::sync::Arc::new(SystemClock)).unwrap();
    let adapter = ats_core::ai::adapter_for(case.kind, &http);
    let config = ats_core::ai::ProviderConfig {
        endpoint_source: ats_core::ai::EndpointSource::Operator,
        provider: case.kind,
        base_url: Some(format!("http://127.0.0.1:{port}/v1")),
        model: MODEL.into(),
        api_key: ats_core::secret::Secret::new(TEST_KEY.into()),
        embedding_model: None,
        account_generation: None,
    };
    let request = ats_core::ai::provider::ProviderRequest {
        purpose: PURPOSE,
        model: MODEL.into(),
        instructions: INSTRUCTIONS.into(),
        content: RESUME.into(),
        image: None,
        schema: skills_schema().value().clone(),
        max_output_tokens: MAX_OUTPUT_TOKENS,
    };
    let err = adapter.complete(&config, &request).await.unwrap_err();
    assert!(
        matches!(err.error, LlmError::ProviderUnavailable),
        "{err:?}"
    );
    assert_eq!(err.billed, TokenUsage::default());
    drop(reserved);
}

/// The OpenAI-compatible adapter pairs vectors with inputs by `index`. Indices that are not
/// exactly `0..inputs.len()` (a duplicate, or a gap) would pair vectors with the wrong inputs
/// while the count still matches, so they are a `SchemaViolation`; the billed usage is kept.
#[tokio::test]
async fn openai_embedding_indices_must_be_exactly_the_input_positions() {
    let case = CASES
        .into_iter()
        .find(|case| case.kind == ProviderKind::OpenAiCompatible)
        .unwrap();
    for fixture in ["embeddings_duplicate_index", "embeddings_missing_index"] {
        let h = Harness::new(&case, vec![Fixture::load(&case, fixture)]).await;
        let org = Uuid::new_v4();
        let err = h
            .gateway
            .embed(&ctx(org), embed_request())
            .await
            .unwrap_err();
        assert!(
            matches!(err, LlmError::SchemaViolation),
            "{fixture}: {err:?}"
        );
        assert_eq!(h.mock.requests().len(), 1, "{fixture}: no retry");
        let records = h.store.records();
        assert_eq!(
            records[0].outcome,
            UsageOutcome::SchemaViolation,
            "{fixture}"
        );
        assert_eq!(records[0].input_tokens, 11, "{fixture}: billed usage kept");
        let counter = h
            .store
            .budget_counter(org, budget_window(start()).0)
            .await
            .unwrap();
        assert_eq!((counter.used, counter.reserved), (11, 0), "{fixture}");
    }
}

fn image_request() -> ats_core::ai::provider::ProviderRequest {
    ats_core::ai::provider::ProviderRequest {
        purpose: "resume.ocr",
        model: MODEL.into(),
        instructions: INSTRUCTIONS.into(),
        content: RESUME.into(),
        image: Some(ats_core::ai::ImagePayload {
            format: ats_core::ai::ImageFormat::Png,
            bytes: b"\x89PNG\r\n\x1a\nbytes".to_vec().into(),
        }),
        schema: skills_schema().value().clone(),
        max_output_tokens: MAX_OUTPUT_TOKENS,
    }
}

/// Resume matching spec §7.2: the OpenAI-compatible adapter sends the image as a data URL
/// content part after the delimited text.
#[test]
fn openai_sends_an_image_as_a_data_url_content_part() {
    let body = ats_core::ai::adapters::openai::completion_body(&image_request());
    assert_eq!(
        body["messages"],
        serde_json::json!([
            {"role": "system", "content": INSTRUCTIONS},
            {"role": "user", "content": [
                {"type": "text", "text": RESUME},
                {"type": "image_url",
                 "image_url": {"url": "data:image/png;base64,iVBORw0KGgpieXRlcw=="}},
            ]},
        ])
    );
}

/// Spec §7.2: the OpenAI-compatible adapter declares vision, which the gateway requires before
/// it sends an image, and the recorded OCR answer parses.
#[tokio::test]
async fn openai_accepts_an_image_and_its_ocr_fixture_parses() {
    let case = CASES
        .iter()
        .find(|case| case.kind == ProviderKind::OpenAiCompatible)
        .unwrap();
    let mock = MockProvider::start(vec![Fixture::load(case, "ocr_success")]).await;
    let http = ProviderHttp::direct(std::sync::Arc::new(SystemClock)).unwrap();
    let adapter = ats_core::ai::adapter_for(case.kind, &http);
    assert!(adapter.supports_images());
    let config = ats_core::ai::ProviderConfig {
        endpoint_source: ats_core::ai::EndpointSource::Operator,
        provider: case.kind,
        base_url: Some(mock.url("/v1")),
        model: MODEL.into(),
        api_key: ats_core::secret::Secret::new(TEST_KEY.into()),
        embedding_model: None,
        account_generation: None,
    };
    let answer = adapter.complete(&config, &image_request()).await.unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&answer.output).unwrap(),
        serde_json::json!({"text": "Backend Engineer at Example Ltda", "pages": 1})
    );
    let body = String::from_utf8(mock.requests()[0].body.clone()).unwrap();
    assert!(body.contains(r#""type":"image_url""#), "{body}");
}

/// Spec §7.2: the other adapters refuse an image without a network call. A call would answer
/// `ProviderUnavailable` here, for nothing listens on the port.
#[tokio::test]
async fn adapters_without_vision_refuse_an_image_without_a_request() {
    let reserved = tokio::net::TcpSocket::new_v4().unwrap();
    reserved.bind(([127, 0, 0, 1], 0).into()).unwrap();
    let port = reserved.local_addr().unwrap().port();
    let http = ProviderHttp::direct(std::sync::Arc::new(SystemClock)).unwrap();
    for case in CASES {
        if case.kind == ProviderKind::OpenAiCompatible {
            continue;
        }
        let adapter = ats_core::ai::adapter_for(case.kind, &http);
        assert!(!adapter.supports_images(), "{}", case.dir);
        let config = ats_core::ai::ProviderConfig {
            endpoint_source: ats_core::ai::EndpointSource::Operator,
            provider: case.kind,
            base_url: Some(format!("http://127.0.0.1:{port}")),
            model: MODEL.into(),
            api_key: ats_core::secret::Secret::new(TEST_KEY.into()),
            embedding_model: None,
            account_generation: None,
        };
        let error = adapter
            .complete(&config, &image_request())
            .await
            .unwrap_err();
        assert!(
            matches!(
                error.error,
                LlmError::Unsupported {
                    capability: "vision"
                }
            ),
            "{}: {:?}",
            case.dir,
            error.error
        );
    }
}
