//! Every error leaves the API as complete RFC 7807 Problem Details (spec §5.3).

mod common;

use std::time::Duration;

use ats_api::app::{self, LayerConfig};
use ats_api::error::{ApiError, ApiJson, FieldError};
use ats_core::db::{self, DbError};
use ats_core::testing::TestDatabase;
use axum::Router;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::Request;
use axum::routing::{get, post};
use common::{CapturedLogs, get as get_uri, send};
use serde::Deserialize;
use sqlx::PgPool;

const CAUSE: &str = "cause text from host db.internal for user admin";

#[derive(Debug, Deserialize)]
struct Candidate {
    name: String,
    #[allow(dead_code)]
    years: u8,
}

async fn create(ApiJson(body): ApiJson<Candidate>) -> Result<&'static str, ApiError> {
    if body.name.trim().is_empty() {
        return Err(ApiError::Validation(vec![FieldError::new(
            "/name",
            "Enter a name.",
        )]));
    }
    Ok("created")
}

async fn variant(Path(name): Path<String>) -> Result<(), ApiError> {
    Err(match name.as_str() {
        "not-found" => ApiError::NotFound,
        "method-not-allowed" => ApiError::MethodNotAllowed,
        "malformed-request" => ApiError::MalformedRequest,
        "unsupported-media-type" => ApiError::UnsupportedMediaType,
        "payload-too-large" => ApiError::PayloadTooLarge,
        "validation-failed" => ApiError::Validation(vec![
            FieldError::new("/x", "Bad."),
            FieldError::with_code("/tax_id", "tax_id.invalid_checksum", "Wrong check digits."),
        ]),
        "forbidden" => ApiError::Forbidden,
        "enterprise-feature" => ApiError::EnterpriseFeature,
        "invalid-token" => ApiError::InvalidToken,
        "conflict" => ApiError::Conflict {
            detail: "Archiving the last active business unit is not allowed.",
        },
        "candidate-anonymized" => ApiError::CandidateAnonymized,
        "match-settings-changed" => ApiError::MatchSettingsChanged,
        "notice-changed" => ApiError::NoticeChanged,
        "llm-credentials-changed" => ApiError::LlmCredentialsChanged,
        "sso-configuration-changed" => ApiError::SsoConfigurationChanged,
        "erasure-scheduled" => ApiError::ErasureScheduled,
        "user-access-changed" => ApiError::UserAccessChanged,
        "recent-sign-in-required" => ApiError::RecentSignInRequired,
        "job-state-conflict" => ApiError::JobStateConflict {
            status: ats_core::jobs::JobStatus::Open,
        },
        "job-not-ready" => ApiError::JobNotReady(vec![FieldError::with_code(
            "/contract_type",
            "job.contract_type_required",
            "The job needs a contract type.",
        )]),
        "self-approval-not-allowed" => ApiError::SelfApprovalNotAllowed,
        "rate-limited" => ApiError::RateLimited {
            retry_after: Duration::from_secs(30),
        },
        "budget-exhausted" => ApiError::BudgetExhausted {
            retry_after: Duration::from_secs(3600),
        },
        "not-ready" => ApiError::NotReady { checks: vec![] },
        "encryption-not-configured" => ApiError::EncryptionNotConfigured,
        "service-unavailable" => ApiError::service_unavailable(CAUSE),
        "upstream-failed" => ApiError::upstream_failed(CAUSE),
        "internal-error" => ApiError::internal(CAUSE),
        other => panic!("unknown variant {other}"),
    })
}

async fn boom() -> &'static str {
    panic!("{CAUSE}")
}

fn test_router() -> Router {
    let routes = Router::new()
        .route("/candidates", post(create))
        .route("/variant/{name}", get(variant))
        .route("/panic", get(boom));
    app::with_layers(routes, LayerConfig { max_body_bytes: 64 })
}

fn post_json(uri: &str, body: &'static str) -> Request<Body> {
    Request::post(uri)
        .header("content-type", "application/json")
        .body(Body::from(body))
        .unwrap()
}

#[tokio::test]
async fn every_api_error_variant_has_its_documented_type_title_and_status() {
    let router = test_router();
    let table = [
        ("not-found", "Not Found", 404),
        ("method-not-allowed", "Method Not Allowed", 405),
        ("malformed-request", "Malformed Request", 400),
        ("unsupported-media-type", "Unsupported Media Type", 415),
        ("payload-too-large", "Payload Too Large", 413),
        ("validation-failed", "Validation Failed", 422),
        ("forbidden", "Forbidden", 403),
        ("enterprise-feature", "Enterprise Feature", 403),
        ("invalid-token", "Invalid Token", 400),
        ("conflict", "Conflict", 409),
        ("candidate-anonymized", "Candidate Anonymized", 410),
        ("match-settings-changed", "Match Settings Changed", 409),
        ("notice-changed", "Notice Changed", 409),
        ("llm-credentials-changed", "LLM Credentials Changed", 409),
        (
            "sso-configuration-changed",
            "SSO Configuration Changed",
            409,
        ),
        ("erasure-scheduled", "Erasure Scheduled", 409),
        ("user-access-changed", "User Access Changed", 409),
        ("recent-sign-in-required", "Recent Sign-In Required", 403),
        ("job-state-conflict", "Job State Conflict", 409),
        ("job-not-ready", "Job Not Ready", 422),
        (
            "self-approval-not-allowed",
            "Self Approval Not Allowed",
            403,
        ),
        ("rate-limited", "Rate Limited", 429),
        ("budget-exhausted", "Budget Exhausted", 429),
        ("not-ready", "Not Ready", 503),
        (
            "encryption-not-configured",
            "Encryption Not Configured",
            503,
        ),
        ("service-unavailable", "Service Unavailable", 503),
        ("upstream-failed", "Upstream Failed", 502),
        ("internal-error", "Internal Error", 500),
    ];
    for (slug, title, status) in table {
        let path = format!("/variant/{slug}");
        let response = get_uri(&router, &path).await;
        response.assert_problem(&format!("urn:talvoro:problem:{slug}"), title, status, &path);
        if status >= 500 {
            assert!(!response.text.contains("db.internal"), "{}", response.text);
            assert!(!response.text.contains("admin"), "{}", response.text);
        }
    }

    let limited = get_uri(&router, "/variant/rate-limited").await;
    assert_eq!(limited.headers["retry-after"], "30");
    let budget = get_uri(&router, "/variant/budget-exhausted").await;
    assert_eq!(budget.headers["retry-after"], "3600");
    let validation = get_uri(&router, "/variant/validation-failed").await.json();
    assert_eq!(validation["errors"][0]["pointer"], "/x");
    // `code` is optional and additive (spec §4).
    assert!(
        validation["errors"][0].get("code").is_none(),
        "{validation}"
    );
    assert_eq!(validation["errors"][1]["code"], "tax_id.invalid_checksum");
    let conflict = get_uri(&router, "/variant/conflict").await.json();
    assert_eq!(
        conflict["detail"],
        "Archiving the last active business unit is not allowed."
    );
}

#[tokio::test]
async fn unknown_route_is_not_found() {
    let response = get_uri(&test_router(), "/no/such/route").await;
    response.assert_problem(
        "urn:talvoro:problem:not-found",
        "Not Found",
        404,
        "/no/such/route",
    );
}

#[tokio::test]
async fn wrong_method_is_method_not_allowed_and_keeps_allow() {
    let router = app::router(
        common::state(common::unreachable_pool()),
        LayerConfig::default(),
    );
    let response = send(
        &router,
        Request::delete("/healthz").body(Body::empty()).unwrap(),
    )
    .await;
    response.assert_problem(
        "urn:talvoro:problem:method-not-allowed",
        "Method Not Allowed",
        405,
        "/healthz",
    );
    assert!(response.headers.contains_key("allow"));
}

#[tokio::test]
async fn malformed_json_is_malformed_request() {
    let response = send(&test_router(), post_json("/candidates", r#"{"name": "#)).await;
    response.assert_problem(
        "urn:talvoro:problem:malformed-request",
        "Malformed Request",
        400,
        "/candidates",
    );
}

#[tokio::test]
async fn json_of_the_wrong_shape_is_validation_failed_with_a_pointer() {
    let response = send(
        &test_router(),
        post_json("/candidates", r#"{"name": "Ana", "years": "many"}"#),
    )
    .await;
    response.assert_problem(
        "urn:talvoro:problem:validation-failed",
        "Validation Failed",
        422,
        "/candidates",
    );
    let body = response.json();
    assert_eq!(body["errors"][0]["pointer"], "/years");
    assert!(!response.text.contains("many"), "never echo the value");
}

#[tokio::test]
async fn handler_validation_failure_lists_its_errors() {
    let response = send(
        &test_router(),
        post_json("/candidates", r#"{"name": " ", "years": 3}"#),
    )
    .await;
    response.assert_problem(
        "urn:talvoro:problem:validation-failed",
        "Validation Failed",
        422,
        "/candidates",
    );
    assert_eq!(
        response.json()["errors"],
        serde_json::json!([{ "pointer": "/name", "message": "Enter a name." }])
    );
}

#[tokio::test]
async fn a_body_over_the_limit_is_payload_too_large() {
    let big: &'static str =
        Box::leak(format!(r#"{{"name": "{}", "years": 1}}"#, "a".repeat(200)).into_boxed_str());
    let response = send(&test_router(), post_json("/candidates", big)).await;
    response.assert_problem(
        "urn:talvoro:problem:payload-too-large",
        "Payload Too Large",
        413,
        "/candidates",
    );
}

#[tokio::test]
async fn a_body_without_a_json_content_type_is_unsupported() {
    let request = Request::post("/candidates")
        .header("content-type", "text/plain")
        .body(Body::from(r#"{"name":"Ana","years":1}"#))
        .unwrap();
    let response = send(&test_router(), request).await;
    response.assert_problem(
        "urn:talvoro:problem:unsupported-media-type",
        "Unsupported Media Type",
        415,
        "/candidates",
    );
}

#[tokio::test]
async fn a_handler_panic_is_internal_error_without_the_panic_text() {
    let logs = CapturedLogs::default();
    let _guard = logs.install();
    let response = get_uri(&test_router(), "/panic").await;
    response.assert_problem(
        "urn:talvoro:problem:internal-error",
        "Internal Error",
        500,
        "/panic",
    );
    assert!(!response.text.contains("db.internal"), "{}", response.text);
    // The panic payload stays out of the log too; `tests/panic_hook.rs` proves it with the
    // process-wide hook installed.
    assert!(
        !logs.contents().contains("db.internal"),
        "{}",
        logs.contents()
    );
}

#[tokio::test]
async fn a_5xx_body_hides_the_cause_and_its_log_line_has_the_trace_id() {
    let logs = CapturedLogs::default();
    let _guard = logs.install();
    let request = Request::get("/variant/internal-error")
        .header("x-request-id", "trace-5xx-check")
        .body(Body::empty())
        .unwrap();

    let response = send(&test_router(), request).await;

    assert_eq!(response.request_id(), "trace-5xx-check");
    assert!(!response.text.contains(CAUSE), "{}", response.text);
    let logs = logs.contents();
    let line = logs
        .lines()
        .find(|line| line.contains("request failed"))
        .unwrap_or_else(|| panic!("no error line in: {logs}"));
    assert!(line.contains("ERROR"), "{line}");
    assert!(line.contains("trace-5xx-check"), "{line}");
    assert!(
        line.contains("problem_type=\"urn:talvoro:problem:internal-error\""),
        "{line}"
    );
    assert!(line.contains("cause=internal error: <redacted>"), "{line}");
    for planted in ["db.internal", "admin", CAUSE] {
        assert!(!logs.contains(planted), "foreign cause text logged: {logs}");
    }
}

/// Fails with a real PostgreSQL error whose message and detail echo the input values.
async fn leaky_database_error(State(pool): State<PgPool>, Path(case): Path<String>) -> ApiError {
    let err = match case.as_str() {
        "cast" => sqlx::query("SELECT 'planted-secret-value'::int")
            .execute(&pool)
            .await
            .expect_err("the cast fails"),
        "unique" => {
            sqlx::query(
                "CREATE TABLE leak_probe (email text CONSTRAINT leak_probe_email_key UNIQUE)",
            )
            .execute(&pool)
            .await
            .expect("create table");
            for _ in 0..2 {
                if let Err(err) = sqlx::query("INSERT INTO leak_probe VALUES ('ana@example.com')")
                    .execute(&pool)
                    .await
                {
                    return ApiError::from(DbError::from(err));
                }
            }
            panic!("the second insert violates the constraint");
        }
        other => panic!("unknown case {other}"),
    };
    ApiError::from(DbError::from(err))
}

async fn database_error_log(case: &str) -> String {
    let test_db = TestDatabase::create().await;
    let pool = db::connect(&test_db.settings()).await.expect("connect");
    let routes = Router::new()
        .route("/db/{case}", get(leaky_database_error))
        .with_state(pool.clone());
    let router = app::with_layers(routes, LayerConfig::default());
    let logs = CapturedLogs::default();
    let guard = logs.install();
    let request = Request::get(format!("/db/{case}"))
        .header("x-request-id", "trace-db-check")
        .body(Body::empty())
        .unwrap();

    let response = send(&router, request).await;

    drop(guard);
    pool.close().await;
    response.assert_problem(
        "urn:talvoro:problem:internal-error",
        "Internal Error",
        500,
        &format!("/db/{case}"),
    );
    let logs = logs.contents();
    logs.lines()
        .find(|line| line.contains("request failed"))
        .unwrap_or_else(|| panic!("no error line in: {logs}"))
        .to_owned()
}

#[tokio::test]
async fn a_database_error_logs_its_classification_and_never_the_driver_message() {
    let line = database_error_log("cast").await;

    assert!(line.contains("trace-db-check"), "{line}");
    assert!(
        line.contains("cause=internal error: a database operation failed: database error"),
        "{line}"
    );
    assert!(line.contains("db_error=\"database\""), "{line}");
    assert!(line.contains("sqlstate=\"22P02\""), "{line}");
    assert!(!line.contains("planted-secret-value"), "{line}");
    assert!(!line.contains("invalid input syntax"), "{line}");
}

#[tokio::test]
async fn a_constraint_violation_logs_the_constraint_and_table_but_not_the_value() {
    let line = database_error_log("unique").await;

    assert!(line.contains("sqlstate=\"23505\""), "{line}");
    assert!(
        line.contains("db_error_kind=\"unique_violation\""),
        "{line}"
    );
    assert!(
        line.contains("constraint=\"leak_probe_email_key\""),
        "{line}"
    );
    assert!(line.contains("table=\"leak_probe\""), "{line}");
    assert!(!line.contains("ana@example.com"), "{line}");
    assert!(!line.contains("already exists"), "{line}");
}

#[tokio::test]
async fn a_valid_request_id_is_echoed() {
    let id = "a".repeat(128);
    let request = Request::get("/no/such/route")
        .header("x-request-id", id.as_str())
        .body(Body::empty())
        .unwrap();
    let response = send(&test_router(), request).await;
    assert_eq!(response.request_id(), id);
    assert_eq!(response.json()["trace_id"], id);
}

#[tokio::test]
async fn an_invalid_request_id_is_replaced_with_a_uuid() {
    let too_long = "b".repeat(129);
    for invalid in [too_long.as_str(), "has space", "tab\there", "caf\u{e9}"] {
        let request = Request::get("/no/such/route")
            .header("x-request-id", invalid.as_bytes())
            .body(Body::empty())
            .unwrap();
        let response = send(&test_router(), request).await;
        let echoed = response.request_id().to_owned();
        assert_ne!(echoed, invalid);
        assert!(uuid::Uuid::parse_str(&echoed).is_ok(), "{echoed}");
        assert_eq!(response.json()["trace_id"], echoed);
    }
}

#[tokio::test]
async fn successful_responses_also_carry_a_request_id() {
    let router = app::router(
        common::state(common::unreachable_pool()),
        LayerConfig::default(),
    );
    let response = get_uri(&router, "/healthz").await;
    assert!(uuid::Uuid::parse_str(response.request_id()).is_ok());
}
