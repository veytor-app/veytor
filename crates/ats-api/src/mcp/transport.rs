//! The HTTP rules of `POST /mcp` (MCP spec §6.1, §6.2). The endpoint is stateless: it issues no
//! session ID, and `tools/call` needs no prior `initialize`.
//!
//! Tool arguments and results are untrusted text: logs carry the method and the tool name only
//! when the server knows them (otherwise `unknown`), the key's display prefix, the outcome, and
//! the duration.

use std::time::Instant;

use ats_core::auth::throttle::{McpCallLimit, McpCaller};
use axum::body::Body;
use axum::extract::{FromRequestParts, State};
use axum::http::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use utoipa::ToSchema;

use crate::app::AppState;
use crate::auth::{AuthContext, McpBearer, ResolvedMcpBearer};
use crate::error::{ApiError, ProblemDetails};
use crate::mcp::envelope::{self, Message};
use crate::mcp::registry;
use crate::request_id::RequestId;
use crate::routes::auth::trace_id;
use crate::safe_cause::SafeCause;

/// The protocol versions the server speaks, oldest first. A request without an
/// `MCP-Protocol-Version` header is taken as the oldest: the MCP default, `2025-03-26`, is not
/// supported, which is a recorded deviation.
const VERSIONS: [&str; 2] = ["2025-06-18", "2025-11-25"];
const VERSION_HEADER: &str = "mcp-protocol-version";
/// The largest body of `/mcp`.
const MAX_BODY_BYTES: usize = 1024 * 1024;
const INSTRUCTIONS: &str = "Tools of the Veytor applicant tracking system: \
    ats_list_open_jobs and ats_create_job_draft. You act as the person whose key you use. A \
    decision at a human gate is recorded as that person, so only the person makes it.";

/// A JSON-RPC 2.0 message from the client.
#[derive(Deserialize, ToSchema)]
pub struct JsonRpcMessage {
    /// `2.0`.
    pub jsonrpc: String,
    /// A string of at most 128 characters or a 64-bit integer; absent on a notification.
    #[schema(value_type = Option<Object>)]
    pub id: Option<Value>,
    /// Absent on a response of the client.
    pub method: Option<String>,
    #[schema(value_type = Option<Object>)]
    pub params: Option<Value>,
}

/// A JSON-RPC 2.0 response: `result` or `error`, never both.
#[derive(Serialize, ToSchema)]
pub struct JsonRpcResponse {
    pub jsonrpc: String,
    #[schema(value_type = Option<Object>)]
    pub id: Value,
    #[schema(value_type = Option<Object>)]
    pub result: Option<Value>,
    pub error: Option<JsonRpcError>,
}

#[derive(Serialize, ToSchema)]
pub struct JsonRpcError {
    pub code: i64,
    pub message: String,
    #[schema(value_type = Option<Object>)]
    pub data: Option<Value>,
}

/// The caller of `/mcp` (§6.1): an MCP key, or a signed-in person.
pub struct McpPrincipal {
    ctx: AuthContext,
    /// `tlv_<key_id>` of the key, for logs.
    key_prefix: Option<String>,
}

impl McpPrincipal {
    fn caller(&self) -> Option<McpCaller> {
        match self.ctx.mcp_key_id() {
            Some(key) => Some(McpCaller::Key(key)),
            None => self.ctx.user_id().map(McpCaller::Session),
        }
    }
}

impl FromRequestParts<AppState> for McpPrincipal {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        if !parts.headers.contains_key(AUTHORIZATION) {
            let ctx = AuthContext::from_request_parts(parts, state).await?;
            return Ok(Self {
                ctx: ctx.through_mcp(),
                key_prefix: None,
            });
        }
        // The `Origin` check resolved the key; it runs before every request of this route.
        match parts.extensions.get::<ResolvedMcpBearer>() {
            Some(ResolvedMcpBearer(Some(McpBearer::Mcp(key)))) => {
                let key = key.clone();
                if let Err(err) =
                    ats_core::auth::mcp_keys::record_use(&state.pool, &key, state.clock.now()).await
                {
                    tracing::warn!(
                        error = ?SafeCause::of(&err),
                        api_key_id = %key.api_key_id,
                        "the key's use was not recorded"
                    );
                }
                let key_prefix = Some(key.display_prefix.clone());
                Ok(Self {
                    ctx: {
                        let license = state.license_status(key.organization_id());
                        AuthContext::for_mcp_key(key, state.pool.clone(), license).await?
                    },
                    key_prefix,
                })
            }
            Some(ResolvedMcpBearer(Some(McpBearer::Organization))) => Err(ApiError::ScopeRequired),
            _ => Err(ApiError::Unauthenticated),
        }
    }
}

fn check_headers(headers: &HeaderMap) -> Result<(), ApiError> {
    let mut versions = headers.get_all(VERSION_HEADER).iter();
    let supported = match (versions.next(), versions.next()) {
        (None, _) => true,
        (Some(version), None) => VERSIONS.iter().any(|v| version.as_bytes() == v.as_bytes()),
        _ => false,
    };
    if !supported {
        return Err(ApiError::McpProtocolVersion);
    }
    if headers.contains_key(ACCEPT) && !accepts_json(headers) {
        return Err(ApiError::NotAcceptable);
    }
    let content_type = headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .unwrap_or_default();
    if !content_type.trim().eq_ignore_ascii_case("application/json") {
        return Err(ApiError::UnsupportedMediaType);
    }
    Ok(())
}

/// Whether a media range of `Accept` with a quality above zero covers `application/json`.
fn accepts_json(headers: &HeaderMap) -> bool {
    headers
        .get_all(ACCEPT)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|range| {
            let mut parts = range.split(';').map(str::trim);
            let essence = parts.next().unwrap_or_default();
            let refused = parts
                .filter_map(|parameter| parameter.strip_prefix("q="))
                .any(|q| q.parse::<f32>().is_ok_and(|q| q <= 0.0));
            !refused
                && ["application/json", "application/*", "*/*"]
                    .iter()
                    .any(|accepted| essence.eq_ignore_ascii_case(accepted))
        })
}

/// The method as a label that is safe to log.
fn method_label(method: &str) -> &'static str {
    [
        "initialize",
        "notifications/initialized",
        "ping",
        "tools/list",
        "tools/call",
    ]
    .into_iter()
    .find(|known| *known == method)
    .unwrap_or("unknown")
}

/// Why a request got no result: a JSON-RPC error with its code and, for invalid parameters,
/// the pointer.
struct Failure(i64, Option<&'static str>);

/// Call the MCP server.
///
/// One JSON-RPC 2.0 message per request (Streamable HTTP, stateless). Authenticate with an MCP
/// key in `Authorization: Bearer`, or with a session. Methods: `initialize`,
/// `notifications/initialized`, `ping`, `tools/list`, and `tools/call`. The tools are in
/// `openapi/mcp-tools.json`. At most 120 `tools/call` requests per minute per key or user.
#[utoipa::path(
    post,
    path = "/mcp",
    tag = "mcp",
    operation_id = "mcp",
    request_body = JsonRpcMessage,
    responses(
        (status = 200, description = "The JSON-RPC response. A tool's failure is a result with `isError`.", body = JsonRpcResponse),
        (status = 202, description = "A notification or a response of the client was accepted."),
        (status = 400, description = "MCP Protocol Version: the `MCP-Protocol-Version` header names an unsupported version.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated: no valid MCP key or session.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Scope Required: an API key without `mcp:invoke`; or CSRF Rejected: `Origin` is not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 406, description = "Not Acceptable: `Accept` does not allow `application/json`.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 413, description = "Payload Too Large: the body is over 1 MiB.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 415, description = "Unsupported Media Type: the body is not `application/json`.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, description = "Rate Limited: too many tool calls.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = u64, description = "Seconds until the next call."))),
    ),
)]
pub async fn mcp(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    principal: McpPrincipal,
    headers: HeaderMap,
    body: Body,
) -> Result<Response, ApiError> {
    let started = Instant::now();
    let caller = principal.caller().ok_or(ApiError::Unauthenticated)?;
    let limit = McpCallLimit::new(state.pool.clone());
    // A caller over the limit is refused before the body is read.
    if let Some(retry_after) = limit.exhausted(caller, state.clock.now()).await? {
        return Err(ApiError::RateLimited { retry_after });
    }
    check_headers(&headers)?;
    let body = axum::body::to_bytes(body, MAX_BODY_BYTES)
        .await
        .map_err(|_| ApiError::PayloadTooLarge)?;
    let (id, method, params) = match envelope::parse(&body) {
        Ok(Message::Request { id, method, params }) => (id, method, params),
        Ok(Message::Notification { .. } | Message::ClientResponse) => {
            return Ok(StatusCode::ACCEPTED.into_response());
        }
        Err(refusal) => {
            return Ok(
                Json(envelope::failure(refusal.id.as_ref(), refusal.code, None)).into_response(),
            );
        }
    };

    let trace_id = trace_id(&request_id);
    let mut tool = None;
    let outcome = match method.as_str() {
        "initialize" => initialize(&params),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(registry::catalog()),
        "tools/call" => {
            if let Err(retry_after) = limit
                .take(caller, state.clock.now())
                .await
                .map_err(ApiError::from)?
            {
                return Err(ApiError::RateLimited { retry_after });
            }
            tool = params
                .get("name")
                .and_then(Value::as_str)
                .and_then(registry::known);
            call_tool(&state, &principal.ctx, tool, params, trace_id).await
        }
        // A notification's name with an `id` is no request method.
        _ => Err(Failure(envelope::METHOD_NOT_FOUND, None)),
    };
    let (response, label) = match outcome {
        Ok(result) => {
            let label = if result["isError"] == true {
                "tool_error"
            } else {
                "success"
            };
            (envelope::success(&id, result), label)
        }
        Err(Failure(code, pointer)) => (envelope::failure(Some(&id), code, pointer), "rpc_error"),
    };
    tracing::info!(
        method = method_label(&method),
        tool = tool.unwrap_or(if method == "tools/call" {
            "unknown"
        } else {
            "-"
        }),
        api_key = principal.key_prefix.as_deref().unwrap_or("-"),
        outcome = label,
        duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        trace_id,
        "mcp request"
    );
    Ok(Json(response).into_response())
}

fn initialize(params: &Map<String, Value>) -> Result<Value, Failure> {
    let requested = params
        .get("protocolVersion")
        .and_then(Value::as_str)
        .ok_or(Failure(
            envelope::INVALID_PARAMS,
            Some("/params/protocolVersion"),
        ))?;
    let version = VERSIONS
        .into_iter()
        .find(|version| *version == requested)
        .unwrap_or(VERSIONS[1]);
    Ok(json!({
        "protocolVersion": version,
        "capabilities": { "tools": { "listChanged": false } },
        "serverInfo": { "name": "veytor", "version": env!("CARGO_PKG_VERSION") },
        "instructions": INSTRUCTIONS,
    }))
}

/// Runs `tools/call`. The operation's `4xx` and `503` answers are tool errors that carry its
/// Problem Details; any other failure is `-32603` with no detail.
async fn call_tool(
    state: &AppState,
    ctx: &AuthContext,
    tool: Option<&'static str>,
    mut params: Map<String, Value>,
    trace_id: &str,
) -> Result<Value, Failure> {
    let tool = tool.ok_or(Failure(envelope::INVALID_PARAMS, Some("/params/name")))?;
    let arguments = match params.remove("arguments") {
        None => Map::new(),
        Some(Value::Object(arguments)) => arguments,
        Some(_) => {
            return Err(Failure(envelope::INVALID_PARAMS, Some("/params/arguments")));
        }
    };
    let (content, is_error) = match registry::call(state, ctx, tool, arguments, trace_id).await {
        Ok(content) => (content, false),
        Err(error)
            if error.status().is_client_error()
                || error.status() == StatusCode::SERVICE_UNAVAILABLE =>
        {
            (error.problem_value("/mcp", Some(trace_id)), true)
        }
        Err(error) => {
            let cause = SafeCause::of(&error);
            tracing::error!(
                trace_id,
                cause = %cause.summary,
                db_error = cause.db_error,
                sqlstate = cause.sqlstate.as_deref(),
                "tool call failed"
            );
            return Err(Failure(envelope::INTERNAL_ERROR, None));
        }
    };
    Ok(json!({
        "content": [{ "type": "text", "text": content.to_string() }],
        "structuredContent": content,
        "isError": is_error,
    }))
}
