//! The OpenAPI document: content, determinism, serving, drift, and route coverage (spec §5.4).

mod common;

use std::process::Command;

use ats_api::app::{self, LayerConfig};
use ats_api::openapi;
use axum::body::Body;
use axum::http::{Method, Request};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::Value;

const PROBLEM_DETAILS_REF: &str = "#/components/schemas/ProblemDetails";
const METHODS: [&str; 8] = [
    "get", "put", "post", "delete", "options", "head", "patch", "trace",
];

fn document() -> Value {
    serde_json::from_str(&openapi::to_json()).expect("the document is JSON")
}

/// Every `(path, method, operation)` in the document.
fn operations(doc: &Value) -> Vec<(String, String, Value)> {
    let mut found = Vec::new();
    for (path, item) in doc["paths"].as_object().expect("paths") {
        for method in METHODS {
            if let Some(operation) = item.get(method) {
                found.push((path.clone(), method.to_owned(), operation.clone()));
            }
        }
    }
    found
}

#[test]
fn organization_settings_document_optional_non_null_fields_and_the_cap_range() {
    let doc = document();
    let schemas = &doc["components"]["schemas"];
    let patch = &schemas["UpdateOrganization"];
    assert_eq!(patch["additionalProperties"], false);
    assert_eq!(patch["minProperties"], 1);
    for schema in [&schemas["Organization"], patch] {
        let cap = &schema["properties"]["outreach_daily_cap"];
        assert_eq!(cap["type"], "integer");
        assert_eq!(cap["minimum"], 1);
        assert_eq!(cap["maximum"], 200);
        assert!(
            !schema["required"]
                .as_array()
                .is_some_and(|fields| fields.contains(&"outreach_daily_cap".into()))
        );
    }
    assert_eq!(patch["properties"]["name"]["type"], "string");
    assert!(patch["required"].as_array().is_none_or(Vec::is_empty));
}

#[test]
fn the_document_is_openapi_3_1_with_the_health_routes_and_the_problem_details_schema() {
    let doc = document();

    assert!(
        doc["openapi"]
            .as_str()
            .is_some_and(|v| v.starts_with("3.1.")),
        "{}",
        doc["openapi"]
    );
    assert!(doc["info"]["title"].is_string());
    assert!(doc["info"]["version"].is_string());
    assert!(doc["paths"]["/healthz"]["get"].is_object());
    assert!(doc["paths"]["/readyz"]["get"].is_object());
    assert!(doc["paths"]["/openapi.json"]["get"].is_object());
    let schema = &doc["components"]["schemas"]["ProblemDetails"];
    assert!(schema.is_object(), "no ProblemDetails schema");
    let mut required: Vec<&str> = schema["required"]
        .as_array()
        .expect("required")
        .iter()
        .map(|v| v.as_str().expect("string"))
        .collect();
    required.sort_unstable();
    assert_eq!(required, ["detail", "status", "title", "type"]);
    for member in ["instance", "trace_id", "errors", "checks"] {
        assert!(
            schema["properties"][member].is_object(),
            "ProblemDetails lacks {member}"
        );
    }
}

#[test]
fn every_operation_lists_its_error_responses_with_the_problem_details_schema() {
    let doc = document();
    let operations = operations(&doc);
    assert!(!operations.is_empty());

    for (path, method, operation) in operations {
        let responses = operation["responses"].as_object().expect("responses");
        let errors: Vec<_> = responses
            .iter()
            .filter(|(status, _)| status.starts_with('4') || status.starts_with('5'))
            .collect();
        assert!(
            errors.iter().any(|(status, _)| *status == "500"),
            "{method} {path} does not list 500"
        );
        for (status, response) in errors {
            let content = response["content"].as_object().expect("content");
            assert_eq!(
                content.keys().collect::<Vec<_>>(),
                ["application/problem+json"],
                "{method} {path} {status}"
            );
            let schema = &content["application/problem+json"]["schema"]["$ref"];
            let problem_details = match (operation["operationId"].as_str(), status.as_str()) {
                (Some("publishCareerSiteRevision"), "409") => {
                    assert_eq!(schema, "#/components/schemas/CareerSitePublishConflict");
                    &doc["components"]["schemas"]["CareerSitePublishConflict"]["allOf"][0]["$ref"]
                }
                (Some("startScreening"), "409") => {
                    assert_eq!(schema, "#/components/schemas/ScreeningStartConflict");
                    &doc["components"]["schemas"]["ScreeningStartConflict"]["allOf"][0]["$ref"]
                }
                (Some("createPipelineApplication"), "409") => {
                    assert_eq!(schema, "#/components/schemas/PipelineIntakeConflict");
                    let conflict = &doc["components"]["schemas"]["PipelineIntakeConflict"];
                    let application_id = &conflict["allOf"][1]["properties"]["application_id"];
                    assert_eq!(application_id["type"], "string");
                    assert_eq!(application_id["format"], "uuid");
                    &conflict["allOf"][0]["$ref"]
                }
                (Some("movePipelineApplication"), "409") => {
                    assert_eq!(schema, "#/components/schemas/PipelineMoveConflict");
                    &doc["components"]["schemas"]["PipelineMoveConflict"]["allOf"][0]["$ref"]
                }
                (Some("movePipelineApplications"), "409") => {
                    assert_eq!(schema, "#/components/schemas/BulkPipelineMoveConflict");
                    &doc["components"]["schemas"]["BulkPipelineMoveConflict"]["allOf"][0]["$ref"]
                }
                (Some("reviewSpamCluster"), "409") => {
                    assert_eq!(schema, "#/components/schemas/SpamClusterReviewConflict");
                    let conflict = &doc["components"]["schemas"]["SpamClusterReviewConflict"];
                    let fields = &conflict["allOf"][1]["properties"];
                    assert_eq!(fields["revision"]["type"], "integer");
                    assert_eq!(
                        fields["items"]["items"]["$ref"],
                        "#/components/schemas/StalePipelineApplication"
                    );
                    assert_eq!(
                        fields["offers"]["items"]["$ref"],
                        "#/components/schemas/LiveOfferApplication"
                    );
                    &conflict["allOf"][0]["$ref"]
                }
                (Some("createOffer"), "409") => {
                    assert_eq!(schema, "#/components/schemas/OfferProblem");
                    &doc["components"]["schemas"]["OfferProblem"]["allOf"][0]["$ref"]
                }
                (Some("addRediscoverySuggestion"), "409") => {
                    assert_eq!(schema, "#/components/schemas/RediscoveryAddConflict");
                    &doc["components"]["schemas"]["RediscoveryAddConflict"]["allOf"][0]["$ref"]
                }
                (Some("sendAssessment"), "409") => {
                    assert_eq!(schema, "#/components/schemas/SendConflict");
                    &doc["components"]["schemas"]["SendConflict"]["allOf"][0]["$ref"]
                }
                (Some("startAssessment"), "409") => {
                    assert_eq!(schema, "#/components/schemas/StartConflict");
                    &doc["components"]["schemas"]["StartConflict"]["allOf"][0]["$ref"]
                }
                (Some("createSchedulingLink"), "409") => {
                    assert_eq!(schema, "#/components/schemas/SchedulingLinkCreateConflict");
                    &doc["components"]["schemas"]["SchedulingLinkCreateConflict"]["allOf"][0]["$ref"]
                }
                (Some("createSchedulingLink"), "422") => {
                    assert_eq!(schema, "#/components/schemas/SchedulingLinkCreateRefusal");
                    &doc["components"]["schemas"]["SchedulingLinkCreateRefusal"]["allOf"][0]["$ref"]
                }
                (
                    Some(
                        "bookSchedulingSlot"
                        | "rescheduleSchedulingBooking"
                        | "cancelSchedulingBooking",
                    ),
                    "409",
                ) => {
                    assert_eq!(schema, "#/components/schemas/SchedulingConflict");
                    &doc["components"]["schemas"]["SchedulingConflict"]["allOf"][0]["$ref"]
                }
                _ => schema,
            };
            assert_eq!(
                problem_details, PROBLEM_DETAILS_REF,
                "{method} {path} {status}"
            );
        }
    }
}

#[test]
fn readyz_documents_its_503() {
    let doc = document();
    let response = &doc["paths"]["/readyz"]["get"]["responses"]["503"];
    assert_eq!(
        response["content"]["application/problem+json"]["schema"]["$ref"],
        PROBLEM_DETAILS_REF
    );
}

#[test]
fn rendering_is_byte_identical_and_carries_nothing_from_the_environment() {
    let first = openapi::to_json();
    let second = openapi::to_json();

    assert_eq!(first, second);
    assert!(first.ends_with("}\n"), "no trailing newline");
    assert!(!first.ends_with("\n\n"));
    let doc: Value = serde_json::from_str(&first).expect("JSON");
    assert!(
        doc.get("servers").is_none(),
        "servers come from a deployment"
    );
    // Keys are sorted at every level, so the bytes never depend on map insertion order.
    assert_eq!(first, canonical(&doc));
}

fn canonical(value: &Value) -> String {
    fn sort(value: &Value) -> Value {
        match value {
            Value::Object(map) => {
                let mut keys: Vec<_> = map.keys().collect();
                keys.sort();
                Value::Object(
                    keys.into_iter()
                        .map(|k| (k.clone(), sort(&map[k])))
                        .collect(),
                )
            }
            Value::Array(items) => Value::Array(items.iter().map(sort).collect()),
            other => other.clone(),
        }
    }
    let mut text = serde_json::to_string_pretty(&sort(value)).expect("serialize");
    text.push('\n');
    text
}

#[test]
fn the_openapi_command_prints_the_document_without_any_configuration() {
    // No DATABASE_URL, no other variable: the command must not load configuration or a pool.
    let output = Command::new(env!("CARGO_BIN_EXE_ats-api"))
        .env_clear()
        .arg("openapi")
        .output()
        .expect("run ats-api openapi");

    assert!(
        output.status.success(),
        "exit {:?}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).expect("utf-8"),
        openapi::to_json()
    );
}

#[tokio::test]
async fn get_openapi_json_serves_the_same_document() {
    let router = app::router(
        common::state(common::unreachable_pool()),
        LayerConfig::default(),
    );

    let response = common::get(&router, "/openapi.json").await;

    assert_eq!(response.status, 200, "{}", response.text);
    assert_eq!(response.content_type(), "application/json");
    assert_eq!(response.text, openapi::to_json());
}

#[test]
fn the_committed_document_is_up_to_date() {
    let committed = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../openapi/openapi.json"
    ))
    .unwrap_or_default();

    if committed != openapi::to_json() {
        panic!("run \"cargo run -p ats-api -- openapi > openapi/openapi.json\"");
    }
}

#[test]
fn the_committed_mcp_tool_catalog_is_up_to_date() {
    let committed = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../openapi/mcp-tools.json"
    ))
    .unwrap_or_default();

    if committed != openapi::mcp_tools_json() {
        panic!("run \"cargo run -p ats-api -- mcp-tools > openapi/mcp-tools.json\"");
    }
}

#[tokio::test]
async fn runtime_routes_match_documented_operation_availability() {
    let router = app::router(
        common::state(common::unreachable_pool()),
        LayerConfig::default(),
    );
    let doc = document();
    let served: std::collections::HashSet<String> = operations(&doc)
        .into_iter()
        .filter(|(_, _, operation)| operation["x-contract-only"] != true)
        .map(|(path, _, _)| path)
        .collect();

    for (path, method, operation) in operations(&doc) {
        let uri = concrete_path(&path);
        let method = Method::from_bytes(method.to_uppercase().as_bytes()).expect("method");
        let request = Request::builder()
            .method(method.clone())
            .uri(&uri)
            .body(Body::empty())
            .expect("request");

        let response = common::send(&router, request).await;

        if operation["x-contract-only"] == true {
            // A path that already serves another method refuses this one with 405.
            let not_served = if served.contains(&path) { 405 } else { 404 };
            assert_eq!(
                response.status, not_served,
                "{method} {path} is a preview operation"
            );
            continue;
        }
        assert_ne!(
            response.status, 404,
            "{method} {path} is documented but not served"
        );
        assert_ne!(
            response.status, 405,
            "{method} {path} is documented but not served"
        );
    }
}

/// Fills every `{parameter}` with a placeholder segment. A parameter whose route answers `404`
/// for any value but a valid one gets a valid sample, so that `404` still means "not served".
fn concrete_path(template: &str) -> String {
    if template == "/v1/export-files/interview-recording/{token}" {
        // Three UUIDs and a 32-byte MAC. The unreachable pool stops the lookup.
        return template.replace("{token}", &URL_SAFE_NO_PAD.encode([0; 80]));
    }
    template
        .split('/')
        .map(|segment| match segment {
            "{country_code}" => "US",
            "{career_site_slug}" => "careers",
            "{job_id}" => "00000000-0000-4000-8000-000000000001",
            _ if segment.starts_with('{') && segment.ends_with('}') => "x",
            _ => segment,
        })
        .collect::<Vec<_>>()
        .join("/")
}

#[tokio::test]
async fn malformed_recording_export_links_return_not_found() {
    let router = app::router(
        common::state(common::unreachable_pool()),
        LayerConfig::default(),
    );
    for token in ["x".to_owned(), "!".repeat(107)] {
        let response = common::get(
            &router,
            &format!("/v1/export-files/interview-recording/{token}"),
        )
        .await;
        response.assert_problem(
            "urn:talvoro:problem:not-found",
            "Not Found",
            404,
            "/v1/export-files/interview-recording/{token}",
        );
    }
}

#[tokio::test]
async fn unknown_routes_and_methods_still_get_problem_details() {
    let router = app::router(
        common::state(common::unreachable_pool()),
        LayerConfig::default(),
    );

    common::get(&router, "/nope").await.assert_problem(
        "urn:talvoro:problem:not-found",
        "Not Found",
        404,
        "/nope",
    );
    let request = Request::post("/openapi.json")
        .body(Body::empty())
        .expect("request");
    common::send(&router, request).await.assert_problem(
        "urn:talvoro:problem:method-not-allowed",
        "Method Not Allowed",
        405,
        "/openapi.json",
    );
}

/// The request body schema of an operation, resolved through `$ref`.
fn request_schema<'a>(doc: &'a Value, operation: &'a Value) -> &'a Value {
    resolve_schema(
        doc,
        &operation["requestBody"]["content"]["application/json"]["schema"],
    )
}

#[test]
fn both_evaluation_schemas_allow_only_the_recipient_warning_for_hidden_transcriptions() {
    let doc = document();
    let schemas = &doc["components"]["schemas"];
    for name in ["ExportEvaluation", "PortalAiEvaluation"] {
        let variants = schemas[name]["oneOf"]
            .as_array()
            .expect("visible and hidden rows");
        assert_eq!(variants.len(), 2);
        let hidden = variants
            .iter()
            .map(|variant| resolve_schema(&doc, variant))
            .find(|schema| schema["properties"].get("recipient_unverified").is_some())
            .expect("recipient warning");
        assert_eq!(
            hidden["required"],
            serde_json::json!(["id", "feature", "occurred_at", "recipient_unverified"])
        );
        assert_eq!(hidden["properties"].as_object().unwrap().len(), 4);
        assert_eq!(
            hidden["properties"]["recipient_unverified"]["enum"],
            serde_json::json!([true])
        );
    }
}

#[test]
fn interview_and_assessment_answers_keep_their_own_schemas() {
    let doc = document();
    let operation = |id: &str| {
        operations(&doc)
            .into_iter()
            .find(|(_, _, operation)| operation["operationId"] == id)
            .expect("documented operation")
            .2
    };

    let interview = operation("answerInterviewQuestion");
    let response = resolve_schema(
        &doc,
        &interview["responses"]["200"]["content"]["application/json"]["schema"],
    );
    let mut members: Vec<&str> = response["properties"]
        .as_object()
        .expect("properties")
        .keys()
        .map(String::as_str)
        .collect();
    members.sort_unstable();
    assert_eq!(members, ["attempt", "heard", "next"]);

    let assessment = operation("saveAssessmentAnswer");
    assert!(request_schema(&doc, &assessment)["oneOf"].is_array());
}

#[test]
fn portal_confirmation_returns_an_export_or_an_erasure_receipt() {
    let doc = document();
    let operation = &doc["paths"]["/v1/portal/requests/{id}/confirm"]["post"];
    assert_eq!(operation["operationId"], "confirmPortalPrivacyRequest");
    let schema = resolve_schema(
        &doc,
        &operation["responses"]["200"]["content"]["application/json"]["schema"],
    );
    let mut alternatives: Vec<_> = schema["oneOf"]
        .as_array()
        .expect("confirmation response oneOf")
        .iter()
        .map(|variant| variant["$ref"].as_str().expect("response reference"))
        .collect();
    alternatives.sort_unstable();
    assert_eq!(
        alternatives,
        [
            "#/components/schemas/CandidateExport",
            "#/components/schemas/ErasureBody"
        ]
    );
}

fn resolve_schema<'a>(doc: &'a Value, schema: &'a Value) -> &'a Value {
    match schema["$ref"].as_str() {
        Some(reference) => {
            let name = reference.trim_start_matches("#/components/schemas/");
            &doc["components"]["schemas"][name]
        }
        None => schema,
    }
}

/// ATS-001 S6 AC 7: no operation takes a token in a query string, where it would land in proxy
/// and access logs. Invitation and reset tokens travel in request bodies.
#[test]
fn no_operation_takes_a_token_in_a_query_string() {
    let doc = document();
    for (path, method, operation) in operations(&doc) {
        assert!(!path.contains('?'), "{method} {path}");
        for parameter in operation["parameters"].as_array().into_iter().flatten() {
            if parameter["in"] == "query" {
                let name = parameter["name"].as_str().unwrap().to_lowercase();
                // The one exception: Meta's subscription handshake sends the account's verify
                // token this way (async screening spec §7.6). It reads nothing and writes
                // nothing, and the request log records the route template only.
                let handshake = path == "/v1/webhooks/messaging/whatsapp_cloud/{account_id}"
                    && method == "get"
                    && name == "hub.verify_token";
                assert!(
                    handshake || !name.contains("token"),
                    "{method} {path} takes `{name}` in its query string"
                );
            }
        }
        if path.starts_with("/v1/invitations") || path.starts_with("/v1/auth/password-reset") {
            assert!(
                operation["parameters"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .all(|p| p["in"] != "query"),
                "{method} {path} has a query parameter"
            );
        }
    }
    for path in [
        "/v1/invitations/lookup",
        "/v1/invitations/accept",
        "/v1/auth/password-reset/confirm",
    ] {
        let operation = &doc["paths"][path]["post"];
        let schema = request_schema(&doc, operation);
        assert_eq!(
            schema["properties"]["token"]["type"], "string",
            "{path}: {schema}"
        );
        assert!(
            schema["required"]
                .as_array()
                .unwrap()
                .contains(&Value::from("token")),
            "{path}"
        );
    }
}

/// S8a2 item 9: `POST /v1/me/password` lists its `403` with the Problem Details body,
/// and the description names both cases — a request from an API key and a missing or
/// foreign `Origin`.
#[test]
fn password_change_documents_403_for_an_api_key_and_for_csrf() {
    let doc = document();
    let response = &doc["paths"]["/v1/me/password"]["post"]["responses"]["403"];
    let description = response["description"]
        .as_str()
        .unwrap_or_else(|| panic!("403 description: {response}"));
    assert!(description.contains("API key"), "{description}");
    assert!(description.contains("Origin"), "{description}");
    let content = response["content"].as_object().expect("content");
    assert_eq!(
        content.keys().collect::<Vec<_>>(),
        ["application/problem+json"]
    );
    assert_eq!(
        content["application/problem+json"]["schema"]["$ref"],
        PROBLEM_DETAILS_REF
    );
}

/// S8a3 item 9: the §7.5 operations state that only a user session issues or manages an
/// `owner` or `admin` invitation or changes or ends an owner or an admin, and that an API key
/// acts on `member` users and invitations only; resend, revoke, deactivate, and reactivate list
/// a `403` with the Problem Details body; the membership lists state their cap.
#[test]
fn team_operations_document_what_an_api_key_may_do() {
    let doc = document();
    let operations = [
        ("/v1/invitations", "post"),
        ("/v1/invitations/{invitation_id}/resend", "post"),
        ("/v1/invitations/{invitation_id}", "delete"),
        ("/v1/users/{user_id}", "patch"),
        ("/v1/users/{user_id}/memberships", "put"),
        ("/v1/users/{user_id}/deactivate", "post"),
        ("/v1/users/{user_id}/reactivate", "post"),
    ];
    for (path, method) in operations {
        let operation = &doc["paths"][path][method];
        let description = operation["description"]
            .as_str()
            .unwrap_or_else(|| panic!("{method} {path}: {operation}"));
        assert!(
            description.contains("Only a user session issues or manages an `owner` or `admin`"),
            "{method} {path}: {description}"
        );
        assert!(
            description.contains("an API key acts on `member` users and `member` invitations only"),
            "{method} {path}: {description}"
        );
        let forbidden = &operation["responses"]["403"];
        assert_eq!(
            forbidden["content"]["application/problem+json"]["schema"]["$ref"], PROBLEM_DETAILS_REF,
            "{method} {path}"
        );
        let text = forbidden["description"].as_str().unwrap();
        assert!(text.contains("users.manage"), "{method} {path}: {text}");
        assert_eq!(
            operation["responses"]["503"]["content"]["application/problem+json"]["schema"]["$ref"],
            PROBLEM_DETAILS_REF,
            "{method} {path}: a lock timeout is a documented 503"
        );
    }
    assert_eq!(
        doc["components"]["schemas"]["CreateInvitation"]["properties"]["memberships"]["maxItems"],
        100
    );
    assert_eq!(
        doc["paths"]["/v1/users/{user_id}/memberships"]["put"]["requestBody"]["content"]["application/json"]
            ["schema"]["maxItems"],
        100,
        "the replacement body states the same cap"
    );
}

#[test]
fn pipeline_contract_exposes_the_typed_live_operations() {
    let doc = document();
    let unit = "/v1/business-units/{business_unit_id}";
    let contract = [
        ("/jobs/{job_id}/stages", "get", "200", "PipelineStages"),
        ("/jobs/{job_id}/stages", "post", "201", "PipelineStage"),
        (
            "/jobs/{job_id}/stages/{stage_id}",
            "patch",
            "200",
            "PipelineStage",
        ),
        (
            "/jobs/{job_id}/stages/{stage_id}/archive",
            "post",
            "200",
            "PipelineStage",
        ),
        ("/jobs/{job_id}/pipeline", "get", "200", "PipelineBoard"),
        (
            "/jobs/{job_id}/applications",
            "get",
            "200",
            "PipelineApplicationPage",
        ),
        (
            "/jobs/{job_id}/applications",
            "post",
            "201",
            "PipelineApplication",
        ),
        (
            "/applications/{application_id}",
            "get",
            "200",
            "PipelineApplication",
        ),
        (
            "/candidates/{candidate_id}/applications",
            "get",
            "200",
            "CandidateApplications",
        ),
        (
            "/applications/{application_id}/move-stage",
            "post",
            "200",
            "PipelineApplication",
        ),
        (
            "/jobs/{job_id}/applications/move-stage",
            "post",
            "200",
            "BulkStageMove",
        ),
    ];
    for (path, verb, status, response) in contract {
        let operation = &doc["paths"][format!("{unit}{path}")][verb];
        assert!(operation.get("x-contract-only").is_none(), "{verb} {path}");
        assert_eq!(
            operation["responses"][status]["content"]["application/json"]["schema"]["$ref"],
            format!("#/components/schemas/{response}"),
            "{verb} {path}"
        );
    }
}

/// Consent spec §7.11: no staff route writes a consent grant. The only staff consent operation
/// is the withdrawal, and its request cannot name an action; the portal's decision body, which
/// can grant, is referenced by no staff operation.
#[test]
fn no_staff_operation_writes_a_consent_grant() {
    let doc = document();
    let mut consent = Vec::new();
    for (path, method, operation) in operations(&doc) {
        if !path.starts_with("/v1/business-units/") || !path.contains("/consents") {
            continue;
        }
        consent.push(format!("{method} {path}"));
        assert!(path.ends_with("/withdrawal"), "{method} {path}");
        let schema = request_schema(&doc, &operation);
        let mut fields: Vec<&str> = schema["properties"]
            .as_object()
            .expect("properties")
            .keys()
            .map(String::as_str)
            .collect();
        fields.sort_unstable();
        assert_eq!(
            fields,
            ["identity_checked", "received_on", "received_via"],
            "{method} {path}"
        );
    }
    assert_eq!(
        consent,
        [
            "post /v1/business-units/{business_unit_id}/candidates/{candidate_id}/consents/{purpose}/withdrawal"
        ]
    );
    for (path, method, operation) in operations(&doc) {
        if path.starts_with("/v1/business-units/") {
            assert!(
                !operation.to_string().contains("ConsentDecision"),
                "{method} {path}"
            );
        }
    }
}

/// Enums whose values on the wire have upper case: locale tags and date patterns.
const UPPER_CASE_ENUMS: [(&str, &[&str]); 4] = [
    ("CandidateLocale", &["en-US", "pt-BR"]),
    (
        "ImportDateFormat",
        &["YYYY-MM-DD", "DD/MM/YYYY", "MM/DD/YYYY"],
    ),
    ("JobLanguageName", &["en-US", "pt-BR"]),
    ("NoticeLocaleName", &["en-US", "pt-BR"]),
];

/// Every `enum` and `const` of the document, with where it is.
fn closed_sets<'a>(path: String, value: &'a Value, found: &mut Vec<(String, Vec<&'a Value>)>) {
    match value {
        Value::Object(members) => {
            for (name, member) in members {
                match (name.as_str(), member) {
                    ("enum", Value::Array(values)) => {
                        found.push((path.clone(), values.iter().collect()));
                    }
                    ("const", value) => found.push((path.clone(), vec![value])),
                    _ => closed_sets(format!("{path}/{name}"), member, found),
                }
            }
        }
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                closed_sets(format!("{path}/{index}"), item, found);
            }
        }
        _ => {}
    }
}

/// A Rust variant name in the document means a serde rename did not reach it.
#[test]
fn no_published_value_has_an_upper_case_letter() {
    let doc = document();
    let mut found = Vec::new();
    closed_sets(String::new(), &doc, &mut found);
    let mut unused: Vec<&str> = UPPER_CASE_ENUMS.map(|(name, _)| name).to_vec();
    let mut wrong = Vec::new();
    for (path, values) in found {
        let exception = UPPER_CASE_ENUMS.iter().find(|(name, allowed)| {
            path == format!("/components/schemas/{name}")
                && values
                    .iter()
                    .map(|value| value.as_str())
                    .eq(allowed.iter().copied().map(Some))
        });
        if let Some((name, _)) = exception {
            unused.retain(|unused| unused != name);
            continue;
        }
        for value in values.iter().filter_map(|value| value.as_str()) {
            if value.chars().any(char::is_uppercase) {
                wrong.push(format!("{path}: {value}"));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "the serde rename did not reach the document (`#[schema(rename = …)]`): {wrong:#?}"
    );
    assert!(
        unused.is_empty(),
        "exceptions that match nothing: {unused:?}"
    );
}
