//! The consumer contract is separate from the served OpenAPI until the runner is enabled.

use ats_api::assessment_contract;
use serde_json::Value;

#[test]
fn every_assessment_operation_is_dormant_and_has_a_typed_contract() {
    let live = serde_json::to_value(ats_api::openapi::served_document()).unwrap();
    let preview = serde_json::to_value(assessment_contract::document()).unwrap();
    let paths = preview["paths"].as_object().unwrap();
    assert_eq!(paths.len(), 11);
    for (path, item) in paths {
        assert!(live["paths"].get(path).is_none(), "{path}");
        for (method, operation) in item.as_object().unwrap() {
            assert!(operation["operationId"].is_string(), "{method} {path}");
            assert_eq!(operation["x-contract-only"], true);
            if path.starts_with("/v1/assessments/") {
                for status in ["401", "429", "503"] {
                    let response = &operation["responses"][status];
                    assert_eq!(
                        response["content"]["application/problem+json"]["schema"]["$ref"],
                        "#/components/schemas/ProblemDetails"
                    );
                    if status != "401" {
                        assert!(response["headers"]["Retry-After"].is_object());
                    }
                }
            }
        }
    }
    let schemas = &preview["components"]["schemas"];
    let state = &schemas["RunnerState"]["properties"];
    assert!(state.get("items").is_some() && state.get("answers").is_some());
    let status = schemas["SubmitStatus"]["properties"].as_object().unwrap();
    assert_eq!(status.len(), 3);
    for name in ["status", "server_now", "deadline_at"] {
        assert!(status.contains_key(name));
    }
    let send = &schemas["SendAssessment"]["properties"];
    for name in [
        "template_id",
        "passing_score",
        "advance_to_stage_id",
        "expires_in_days",
        "time_limit_minutes",
    ] {
        assert!(send.get(name).is_some(), "{name}");
    }
}

#[test]
fn the_preview_fixture_matches_the_typed_contract() {
    let fixture = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../openapi/assessment-contract.json"
    );
    let current = serde_json::to_value(assessment_contract::document()).unwrap();
    if std::env::var("UPDATE_ASSESSMENT_CONTRACT").as_deref() == Ok("1") {
        std::fs::write(
            fixture,
            format!("{}\n", serde_json::to_string_pretty(&current).unwrap()),
        )
        .unwrap();
    }
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(fixture).unwrap()).unwrap();
    assert_eq!(saved, current);
}
