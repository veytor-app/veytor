//! AC 12: one usage record per call, and no record or log line contains prompt or output text.
//!
//! This test is alone in its binary on purpose. `tracing` caches each log callsite's interest
//! process-wide; a test on another thread that reached the gateway's callsite while this test
//! installed its capturing subscriber could cache "never" and hide the lines this test reads.

use std::io::Write;
use std::sync::{Arc, Mutex};

use ats_core::ai::provider::ProviderKind;
use ats_core::ai::usage::Operation;
use ats_core::ai::{
    AiCallContext, EmbedRequest, FakeProvider, FakeStep, GatewaySettings, InMemoryUsageStore,
    JsonSchema, Label, LlmError, LlmGateway, ManualClock, ProviderConfig, StaticCredentialResolver,
    StructuredRequest, UntrustedInput, UsageOutcome,
};
use ats_core::secret::Secret;
use jiff::Timestamp;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

const PURPOSE: &str = "test.extract";
const INSTRUCTIONS: &str = "Extract the candidate's skills as JSON.";

#[derive(Debug, Deserialize, PartialEq)]
struct Skills {
    skills: Vec<String>,
}

fn start() -> Timestamp {
    "2026-11-30T10:15:30Z".parse().unwrap()
}

fn ctx(organization_id: Uuid) -> AiCallContext {
    AiCallContext {
        organization_id,
        purpose: PURPOSE,
        request_id: "req-1".to_owned(),
    }
}

fn input(label: &'static str, text: &str) -> UntrustedInput {
    UntrustedInput::new(Label::new(label).unwrap(), text)
}

fn request(inputs: Vec<UntrustedInput>) -> StructuredRequest {
    StructuredRequest {
        instructions: INSTRUCTIONS.to_owned(),
        untrusted: inputs,
        schema: JsonSchema::new(json!({
            "type": "object",
            "required": ["skills"],
            "properties": {"skills": {"type": "array", "items": {"type": "string"}}},
            "additionalProperties": false
        }))
        .unwrap(),
        max_output_tokens: 100,
    }
}

struct Harness {
    gateway: LlmGateway,
    fake: Arc<FakeProvider>,
    store: Arc<InMemoryUsageStore>,
}

fn harness() -> Harness {
    let fake = Arc::new(FakeProvider::new());
    let store = Arc::new(InMemoryUsageStore::new());
    let config = ProviderConfig {
        endpoint_source: ats_core::ai::EndpointSource::Operator,
        provider: ProviderKind::Fake,
        base_url: None,
        model: "fake-model".to_owned(),
        api_key: Secret::default(),
        embedding_model: Some("fake-embed".to_owned()),
        account_generation: None,
    };
    let gateway = LlmGateway::new(
        GatewaySettings::default(),
        Arc::new(StaticCredentialResolver::new(config)),
        store.clone(),
        Arc::new(ManualClock::new(start())),
    )
    .with_provider(fake.clone());
    Harness {
        gateway,
        fake,
        store,
    }
}

#[derive(Clone, Default)]
struct CapturedLogs(Arc<Mutex<Vec<u8>>>);

impl Write for CapturedLogs {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CapturedLogs {
    type Writer = Self;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

/// AC 12: one usage record per call with the §5.6 fields; no record and no log line holds the
/// prompt or the output.
#[tokio::test]
async fn usage_records_and_logs_never_contain_prompt_or_output_text() {
    const PROMPT_MARK: &str = "PROMPT-MARK-7f3a";
    const INPUT_MARK: &str = "ana.souza@example.com INPUT-MARK-91c2";
    const OUTPUT_MARK: &str = "OUTPUT-MARK-4d0e";
    let logs = CapturedLogs::default();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(logs.clone())
        .with_max_level(tracing::Level::TRACE)
        .with_ansi(false)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let h = harness();
    let org = Uuid::new_v4();
    h.fake
        .respond_for(PURPOSE, json!({"skills": [OUTPUT_MARK]}));
    let req = || StructuredRequest {
        instructions: format!("{INSTRUCTIONS} {PROMPT_MARK}"),
        ..request(vec![input("resume", INPUT_MARK)])
    };
    let answer = h
        .gateway
        .complete::<Skills>(&ctx(org), req())
        .await
        .unwrap();
    assert_eq!(answer.value.skills, vec![OUTPUT_MARK.to_owned()]);
    h.fake.script(FakeStep::Respond(format!(
        r#"{{"wrong": "{OUTPUT_MARK}"}}"#
    )));
    h.fake.script(FakeStep::Respond(format!(
        r#"{{"wrong": "{OUTPUT_MARK}"}}"#
    )));
    let err = h
        .gateway
        .complete::<Skills>(&ctx(org), req())
        .await
        .unwrap_err();
    h.fake
        .script(FakeStep::Fail(LlmError::ProviderRejected { status: 400 }));
    let rejected = h
        .gateway
        .complete::<Skills>(&ctx(org), req())
        .await
        .unwrap_err();
    h.gateway
        .embed(
            &ctx(org),
            EmbedRequest {
                inputs: vec![input("resume", INPUT_MARK)],
            },
        )
        .await
        .unwrap();

    let records = h.store.records();
    assert_eq!(records.len(), 4, "one record per call");
    let first = &records[0];
    assert_eq!(first.organization_id, org);
    assert_eq!(first.purpose, PURPOSE);
    assert_eq!(first.operation, Operation::Structured);
    assert_eq!(first.provider, Some(ProviderKind::Fake));
    assert_eq!(first.model.as_deref(), Some("fake-model"));
    assert_eq!(first.input_tokens, answer.usage.input);
    assert_eq!(first.output_tokens, answer.usage.output);
    assert_eq!(first.outcome, UsageOutcome::Success);
    assert_eq!(first.request_id, "req-1");
    assert_eq!(first.occurred_at, start());
    assert_eq!(records[1].outcome, UsageOutcome::SchemaViolation);
    assert_eq!(records[2].outcome, UsageOutcome::ProviderRejected);
    assert_eq!(records[3].operation, Operation::Embed);
    assert_eq!(records[3].model.as_deref(), Some("fake-embed"));

    let logged = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    assert_eq!(logged.matches("llm call finished").count(), 4, "{logged}");
    let everything = format!("{records:?}\n{logged}\n{err:?} {err}\n{rejected:?} {rejected}");
    for mark in [
        PROMPT_MARK,
        "INPUT-MARK",
        "ana.souza",
        OUTPUT_MARK,
        INSTRUCTIONS,
    ] {
        assert!(!everything.contains(mark), "{mark} leaked:\n{everything}");
    }
}
