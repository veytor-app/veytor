//! Resume parsing and matching operations published for fixture-backed clients before they are
//! served.

use std::collections::BTreeSet;

use ats_api::openapi;
use ats_api::resume_matching_contract as contract;
use ats_core::{fit, resumes};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

fn document() -> Value {
    serde_json::from_str(&openapi::to_json()).unwrap()
}

#[test]
fn the_fit_detail_and_the_manual_evaluation_are_served() {
    let served = serde_json::to_value(openapi::served_document()).unwrap();
    let fit = "/v1/business-units/{business_unit_id}/applications/{application_id}/fit";
    for (path, method, status) in [
        (fit.to_owned(), "get", "200"),
        (format!("{fit}/evaluate"), "post", "202"),
    ] {
        let operation = &served["paths"][&path][method];
        assert!(
            operation["responses"][status].is_object(),
            "{method} {path}"
        );
        assert!(operation["x-contract-only"].is_null(), "{method} {path}");
    }
}

#[test]
fn matching_and_intake_operations_are_served() {
    let served = serde_json::to_value(openapi::served_document()).unwrap();
    let unit = "/v1/business-units/{business_unit_id}";
    let job = format!("{unit}/jobs/{{job_id}}");
    let candidate = format!("{unit}/candidates/{{candidate_id}}");
    for (path, method, status) in [
        (format!("{job}/match-settings"), "get", "200"),
        (format!("{job}/match-settings"), "put", "200"),
        (format!("{job}/ranking"), "get", "200"),
        (
            format!("{candidate}/documents/{{document_id}}/review"),
            "post",
            "200",
        ),
        (format!("{unit}/inbound-email"), "post", "201"),
    ] {
        let operation = &served["paths"][&path][method];
        assert!(
            operation["responses"][status].is_object(),
            "{method} {path}"
        );
        assert!(operation["x-contract-only"].is_null(), "{method} {path}");
    }
}

#[test]
fn the_shared_schemas_are_published() {
    let doc = document();
    for schema in [
        "ParsedProfile",
        "FitSummary",
        "FitEvaluation",
        "FitExplanation",
        "ExplanationItem",
        "Citation",
        "MatchSettings",
        "CandidateResumeSummary",
        "Distance",
    ] {
        assert!(doc["components"]["schemas"][schema].is_object(), "{schema}");
    }
}

/// The property names of a schema and of every schema it refers to.
fn properties(doc: &Value, schema: &Value, names: &mut BTreeSet<String>) {
    match schema {
        Value::Object(members) => {
            if let Some(reference) = members.get("$ref").and_then(Value::as_str) {
                let target = reference.trim_start_matches('#');
                properties(doc, doc.pointer(target).expect(reference), names);
            }
            if let Some(Value::Object(fields)) = members.get("properties") {
                names.extend(fields.keys().cloned());
            }
            for member in members.values() {
                properties(doc, member, names);
            }
        }
        Value::Array(entries) => {
            for entry in entries {
                properties(doc, entry, names);
            }
        }
        _ => {}
    }
}

#[test]
fn the_portal_applications_hold_the_members_of_the_spec_and_no_score() {
    let doc = document();
    let body = &doc["paths"]["/v1/portal/applications"]["get"]["responses"]["200"];
    let mut names = BTreeSet::new();
    properties(&doc, body, &mut names);
    // An exact list, so no score, tier, subscore, weight or rank can be added unseen (spec §7.10).
    let expected = [
        "ai_audit_entry_id",
        "business_unit_name",
        "count",
        "created_at",
        "criteria",
        "dimension",
        "evaluated_at",
        "evaluation",
        "human_review",
        "id",
        "items",
        "job",
        "name",
        "omitted",
        "polarity",
        "quote",
        "reason",
        "request_id",
        "section",
        "statement",
        "status",
        "title",
    ];
    assert_eq!(names, expected.map(str::to_owned).into());
}

/// Every stored name reads as a name of the contract, and writes back unchanged.
fn same_names<T: DeserializeOwned + serde::Serialize>(
    stored: impl IntoIterator<Item = &'static str>,
) {
    for name in stored {
        let wire: T = serde_json::from_value(json!(name)).expect(name);
        assert_eq!(serde_json::to_value(wire).unwrap(), name);
    }
}

#[test]
fn contract_names_are_the_stored_names() {
    macro_rules! check {
        ($($wire:ident = $stored:ty,)*) => {$(
            same_names::<contract::$wire>(<$stored>::ALL.iter().map(|value| value.as_str()));
        )*};
    }
    check! {
        ResumeParseStatus = resumes::ParseStatus,
        ResumeExtractor = resumes::Extractor,
        ResumeParseFailureCode = resumes::ParseFailureCode,
        AuthenticityWarningCode = resumes::WarningCode,
        HiddenTextLimitCode = resumes::HiddenTextLimit,
        ResumeDocumentChannel = resumes::DocumentChannel,
        ResumeDocumentReviewStatus = resumes::ReviewStatus,
        FitTierName = fit::FitTier,
        MatchSeniorityLevel = fit::SeniorityLevel,
    }
}

#[test]
fn a_stored_profile_and_settings_read_as_the_contract_bodies() {
    let profile: resumes::ParsedProfile = serde_json::from_value(json!({
        "version": 1,
        "location": { "city": "Austin" },
        "positions": [{ "title": "Engineer", "start": "2024-01" }],
        "skills": [{ "name": "Rust", "windows": [{ "start": "2024-01" }] }],
        "languages": [{ "language": "en" }]
    }))
    .unwrap();
    let stored = serde_json::to_value(profile).unwrap();
    let wire: contract::ParsedProfile = serde_json::from_value(stored.clone()).unwrap();
    assert_eq!(serde_json::to_value(wire).unwrap(), stored);

    let stored = serde_json::to_value(fit::MatchSettings::default()).unwrap();
    let wire: contract::MatchSettings = serde_json::from_value(stored.clone()).unwrap();
    assert_eq!(serde_json::to_value(wire).unwrap(), stored);
}

#[test]
fn write_bodies_reject_unknown_members() {
    let mut settings = serde_json::to_value(fit::MatchSettings::default()).unwrap();
    settings["candidate_explanation_visible"] = json!(true);
    assert!(serde_json::from_value::<contract::MatchSettings>(settings.clone()).is_ok());
    settings["similarity_floor"] = json!(0.1);
    assert!(serde_json::from_value::<contract::MatchSettings>(settings).is_err());
    let review = json!({ "decision": "accept", "application_id": "x" });
    assert!(serde_json::from_value::<contract::ReviewResumeDocument>(review).is_err());
}

/// What `ats_core::fit` stores is what the public type reads and writes back.
#[test]
fn the_stored_explanation_items_have_the_shape_of_the_public_types() {
    use ats_api::resume_matching_contract::{ExplanationItem, ExplanationStatus};
    use ats_core::fit;

    let citations = [
        None,
        Some(fit::Citation::Resume {
            page: 1,
            start: 2,
            end: 20,
            quote: "quote".to_owned(),
        }),
        Some(fit::Citation::Transcript {
            start_ms: 1,
            end_ms: 2,
            quote: "quote".to_owned(),
        }),
    ];
    for citation in citations {
        for &dimension in fit::ExplanationDimension::ALL {
            for &polarity in fit::ExplanationPolarity::ALL {
                for &evidence in fit::ExplanationEvidence::ALL {
                    let stored = serde_json::to_value(fit::ExplanationItem {
                        criterion_id: uuid::Uuid::nil(),
                        dimension,
                        polarity,
                        statement: "statement".to_owned(),
                        evidence,
                        citation: citation.clone(),
                    })
                    .unwrap();
                    let public: ExplanationItem = serde_json::from_value(stored.clone()).unwrap();
                    assert_eq!(serde_json::to_value(public).unwrap(), stored);
                }
            }
        }
    }
    for &status in fit::ExplanationStatus::ALL {
        let public: ExplanationStatus =
            serde_json::from_value(serde_json::json!(status.as_str())).unwrap();
        assert_eq!(serde_json::to_value(public).unwrap(), status.as_str());
    }
}
