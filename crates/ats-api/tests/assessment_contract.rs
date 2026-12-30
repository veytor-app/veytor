//! The live routes must preserve the assessment consumer contract.

use ats_api::assessment_contract;
use serde_json::Value;

#[test]
fn runner_requests_accept_only_the_documented_shapes() {
    use assessment_contract::{StartAssessment, SubmitAssessment};
    use serde_json::json;

    let start = json!({"notice_version":1, "notice_sha256":"a".repeat(64)});
    assert!(serde_json::from_value::<StartAssessment>(start).is_ok());
    let submit: SubmitAssessment = serde_json::from_value(json!({})).unwrap();
    assert!(submit.answers.is_none());
    let submit: SubmitAssessment = serde_json::from_value(json!({
        "answers": {"b01":{"revision":2,"most":"b01s1","least":"b01s2"}}
    }))
    .unwrap();
    assert_eq!(submit.answers.unwrap().get("b01").unwrap().revision(), 2);
    for body in [
        json!({"server_now":"2026-12-30T00:00:00Z"}),
        json!({"answers":{"b01":{"revision":1,"most":"b01s1","least":"b01s2","correct":true}}}),
        json!({"answers":{"b01":{"revision":1,"most":"b01s1"}}}),
    ] {
        assert!(serde_json::from_value::<SubmitAssessment>(body).is_err());
    }
}

#[test]
fn progression_contract_preserves_the_send_target_and_all_staff_outcomes() {
    use assessment_contract::SendAssessment;
    use serde_json::json;
    use uuid::Uuid;

    let target = Uuid::new_v4();
    let send: SendAssessment = serde_json::from_value(json!({
        "template_id": Uuid::new_v4(),
        "passing_score": 0,
        "advance_to_stage_id": target
    }))
    .unwrap();
    assert_eq!(send.passing_score, Some(0));
    assert_eq!(send.advance_to_stage_id, Some(target));

    let preview = serde_json::to_value(assessment_contract::document()).unwrap();
    let schemas = &preview["components"]["schemas"];
    assert_eq!(
        schemas["AssessmentCancellation"]["enum"],
        json!([
            "staff",
            "candidate_erased",
            "recipient_changed",
            "staff_voided"
        ])
    );
    assert_eq!(
        schemas["AssessmentProgression"]["properties"]["outcome"]["$ref"],
        "#/components/schemas/ProgressionOutcome"
    );
    assert_eq!(
        schemas["ProgressionOutcome"]["enum"],
        json!([
            "advanced",
            "incomplete",
            "not_passed",
            "knockout",
            "stage_left",
            "target_unavailable",
            "job_not_open",
            "held",
            "erased",
            "voided"
        ])
    );
}

#[tokio::test]
async fn a_configured_key_requires_a_runner_credential() {
    use ats_api::app::{AppState, LayerConfig, router};
    use ats_core::assessments::credential::AssessmentLinkKey;
    use ats_core::testing;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    let pool = sqlx::postgres::PgPoolOptions::new()
        .connect_lazy("postgres://localhost/unused")
        .unwrap();
    let mut state = AppState::new(pool, testing::digest_keys());
    state.assessment_link_key =
        Some(AssessmentLinkKey::parse(testing::TEST_OFFER_LINK_KEY).unwrap());
    let app = router(state, LayerConfig::default());
    let request = Request::get("/v1/assessments/current")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.oneshot(request).await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
}

#[test]
fn every_assessment_operation_is_live_and_has_a_typed_contract() {
    let live = serde_json::to_value(ats_api::openapi::document()).unwrap();
    let preview = serde_json::to_value(assessment_contract::document()).unwrap();
    let paths = preview["paths"].as_object().unwrap();
    assert_eq!(paths.len(), 11);
    for (path, item) in paths {
        assert!(live["paths"].get(path).is_some(), "{path}");
        for (method, operation) in item.as_object().unwrap() {
            assert!(operation["operationId"].is_string(), "{method} {path}");
            assert_eq!(operation["x-contract-only"], true);
            let served = &live["paths"][path][method];
            assert_eq!(served["operationId"], operation["operationId"]);
            assert!(served.get("x-contract-only").is_none());
            for (status, expected) in operation["responses"].as_object().unwrap() {
                let response = &served["responses"][status];
                assert_eq!(
                    response["content"], expected["content"],
                    "{method} {path} {status}"
                );
                assert_eq!(
                    response["headers"], expected["headers"],
                    "{method} {path} {status}"
                );
            }
            let responses = operation["responses"].as_object().unwrap();
            for (status, response) in responses {
                let policy = match (operation["operationId"].as_str().unwrap(), status.as_str()) {
                    _ if path.starts_with("/v1/assessments/") => "private, no-store",
                    ("shareAssessment", "200") => "no-store",
                    ("sendAssessment" | "resendAssessment" | "shareAssessment", "503") => {
                        "private, no-store"
                    }
                    _ => continue,
                };
                assert_eq!(
                    response["headers"]["Cache-Control"]["schema"]["enum"],
                    serde_json::json!([policy]),
                    "{method} {path} {status}"
                );
                if status == "503" || status == "429" {
                    assert!(response["headers"]["Retry-After"].is_object());
                }
            }
            if path.starts_with("/v1/assessments/") {
                for status in ["401", "429", "503"] {
                    let response = &operation["responses"][status];
                    assert_eq!(
                        response["content"]["application/problem+json"]["schema"]["$ref"],
                        "#/components/schemas/ProblemDetails"
                    );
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
fn save_and_start_conflict_expose_only_public_fields() {
    let preview = include_str!("../src/assessment_contract.rs");
    for (name, public_fields) in [
        (
            "SavedAnswer",
            &["saved_at", "deadline_at", "server_now", "revision"][..],
        ),
        ("StartConflict", &["problem", "notice"][..]),
    ] {
        let source = if name == "SavedAnswer" {
            include_str!("../../ats-core/src/assessments/runner.rs")
        } else {
            preview
        };
        let declaration = source.split_once(&format!("pub struct {name}")).unwrap().1;
        let fields: Vec<_> = declaration
            .split_once("\n}")
            .unwrap()
            .0
            .lines()
            .filter_map(|line| line.trim().strip_prefix("pub "))
            .map(|field| field.split_once(':').unwrap().0)
            .collect();
        assert_eq!(fields, public_fields, "{name}");
    }
}

#[test]
fn conflicts_only_carry_the_extension_for_the_matching_problem() {
    let preview = serde_json::to_value(assessment_contract::document()).unwrap();
    let paths = &preview["paths"];
    let schemas = &preview["components"]["schemas"];
    for (path, schema, field) in [
        (
            "/v1/business-units/{business_unit_id}/applications/{application_id}/assessments",
            "SendConflict",
            "submission_id",
        ),
        ("/v1/assessments/current/start", "StartConflict", "notice"),
    ] {
        let conflict = &paths[path]["post"]["responses"]["409"]["content"]["application/problem+json"]
            ["schema"];
        assert_eq!(conflict["$ref"], format!("#/components/schemas/{schema}"));
        let parts = &schemas[schema]["allOf"];
        assert_eq!(parts[0]["$ref"], "#/components/schemas/ProblemDetails");
        assert!(parts[1]["properties"].get(field).is_some());
        assert!(parts[1].get("required").is_none());
        assert!(
            paths[path]["post"]["responses"]["409"]["description"]
                .as_str()
                .unwrap()
                .contains("assessment-")
        );
    }
    assert_eq!(
        schemas["StartConflict"]["allOf"][1]["properties"]["notice"]["$ref"],
        "#/components/schemas/RunnerNotice"
    );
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
