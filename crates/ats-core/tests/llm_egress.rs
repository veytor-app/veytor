//! `LLM_PRIVATE_ENDPOINTS=deny` (ADR 0005 §5): an endpoint an organization stored never
//! connects to a non-public address, while the operator's `LLM_BASE_URL` stays exempt.
//! Each case listens on a loopback port and checks whether anything connected to it.

mod common;

use std::sync::Arc;

use ats_core::ai::provider::{ProviderKind, ProviderRequest};
use ats_core::ai::{EndpointSource, LlmError, ProviderConfig, ProviderHttp, SystemClock};
use common::*;
use tokio::net::TcpListener;

fn config(kind: ProviderKind, base_url: String, source: EndpointSource) -> ProviderConfig {
    ProviderConfig {
        endpoint_source: source,
        provider: kind,
        base_url: Some(base_url),
        model: MODEL.into(),
        api_key: ats_core::secret::Secret::new(TEST_KEY.into()),
        embedding_model: None,
        account_generation: None,
    }
}

fn request() -> ProviderRequest {
    ProviderRequest {
        purpose: PURPOSE,
        model: MODEL.into(),
        instructions: INSTRUCTIONS.into(),
        content: RESUME.into(),
        image: None,
        schema: skills_schema().value().clone(),
        max_output_tokens: MAX_OUTPUT_TOKENS,
    }
}

async fn listener() -> (TcpListener, u16) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    (listener, port)
}

/// Runs one call to `base_url` and reports whether anything connected to `listener`.
async fn call(http: &ProviderHttp, listener: &TcpListener, base_url: String) -> (LlmError, bool) {
    call_as(
        http,
        listener,
        ProviderKind::OpenAiCompatible,
        base_url,
        EndpointSource::Stored,
    )
    .await
}

async fn call_as(
    http: &ProviderHttp,
    listener: &TcpListener,
    kind: ProviderKind,
    base_url: String,
    source: EndpointSource,
) -> (LlmError, bool) {
    let adapter = ats_core::ai::adapter_for(kind, http);
    let config = config(kind, base_url, source);
    let request = request();
    let attempt = adapter.complete(&config, &request);
    let accept = async {
        let (socket, _) = listener.accept().await.unwrap();
        drop(socket);
    };
    tokio::pin!(attempt);
    tokio::pin!(accept);
    let mut connected = false;
    let error = loop {
        tokio::select! {
            result = &mut attempt => break result.unwrap_err().error,
            () = &mut accept, if !connected => connected = true,
        }
    };
    (error, connected)
}

fn denying() -> ProviderHttp {
    ProviderHttp::direct(Arc::new(SystemClock))
        .unwrap()
        .deny_private_endpoints()
        .unwrap()
}

#[tokio::test]
async fn deny_refuses_stored_non_public_endpoints_without_connecting() {
    let (listener, port) = listener().await;
    let http = denying();
    for host in [
        "127.0.0.1",
        "10.0.0.1",
        "169.254.169.254",
        "100.64.0.1",
        "192.168.1.1",
        "[::1]",
        "[::ffff:127.0.0.1]",
        "[fc00::1]",
        "[fe80::1]",
        "localhost",
    ] {
        let (error, connected) = call(&http, &listener, format!("http://{host}:{port}/v1")).await;
        assert!(!connected, "{host} connected");
        assert!(
            matches!(error, LlmError::ProviderUnavailable),
            "{host}: {error:?}"
        );
    }
}

#[tokio::test]
async fn the_operator_base_url_stays_reachable_under_deny() {
    let (listener, port) = listener().await;
    let url = format!("http://127.0.0.1:{port}/v1");
    let (_, connected) = call_as(
        &denying(),
        &listener,
        ProviderKind::OpenAiCompatible,
        url,
        EndpointSource::Operator,
    )
    .await;
    assert!(connected);
}

#[tokio::test]
async fn a_stored_url_on_a_provider_default_origin_is_refused() {
    // Ollama's documented endpoint is `http://localhost:11434`: stored by an organization, it
    // is a stored endpoint like any other.
    let listener = TcpListener::bind("127.0.0.1:11434").await.unwrap();
    let (error, connected) = call_as(
        &denying(),
        &listener,
        ProviderKind::OpenAiCompatible,
        "http://localhost:11434".into(),
        EndpointSource::Stored,
    )
    .await;
    assert!(!connected);
    assert!(matches!(error, LlmError::ProviderUnavailable), "{error:?}");
}

#[tokio::test]
async fn a_stored_url_on_the_operator_origin_is_refused() {
    let (listener, port) = listener().await;
    let operator = format!("http://127.0.0.1:{port}/v1");
    let (_, operator_connected) = call_as(
        &denying(),
        &listener,
        ProviderKind::OpenAiCompatible,
        operator,
        EndpointSource::Operator,
    )
    .await;
    assert!(operator_connected);
    let (error, connected) = call_as(
        &denying(),
        &listener,
        ProviderKind::OpenAiCompatible,
        format!("http://127.0.0.1:{port}/other"),
        EndpointSource::Stored,
    )
    .await;
    assert!(!connected);
    assert!(matches!(error, LlmError::ProviderUnavailable), "{error:?}");
}

#[tokio::test]
async fn without_the_policy_a_stored_loopback_endpoint_connects() {
    let (listener, port) = listener().await;
    let http = ProviderHttp::direct(Arc::new(SystemClock)).unwrap();
    let (_, connected) = call(&http, &listener, format!("http://127.0.0.1:{port}/v1")).await;
    assert!(connected);
}

#[test]
fn private_endpoints_parse_deny_by_default() {
    use ats_core::llm_credentials::PrivateEndpoints;
    let parse =
        |value: Option<&'static str>| PrivateEndpoints::from_lookup(|_| value.map(str::to_owned));
    assert_eq!(parse(None).unwrap(), PrivateEndpoints::Deny);
    assert_eq!(parse(Some("deny")).unwrap(), PrivateEndpoints::Deny);
    assert_eq!(parse(Some("allow")).unwrap(), PrivateEndpoints::Allow);
    assert!(parse(Some("yes")).is_err());
}
