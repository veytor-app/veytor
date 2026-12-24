//! Resume parsing and matching operations published for fixture-backed clients before they are
//! served.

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
fn matching_operations_are_documented_without_being_served() {
    let doc = document();
    let served = serde_json::to_value(openapi::served_document()).unwrap();
    let unit = "/v1/business-units/{business_unit_id}";
    let candidate = format!("{unit}/candidates/{{candidate_id}}");
    let application = format!("{unit}/applications/{{application_id}}");
    let job = format!("{unit}/jobs/{{job_id}}");
    for (path, method, status) in [
        (format!("{candidate}/documents"), "post", "201"),
        (
            format!("{candidate}/documents/{{document_id}}/review"),
            "post",
            "200",
        ),
        (format!("{application}/resume-document"), "put", "200"),
        (format!("{candidate}/resume-parses"), "get", "200"),
        (format!("{candidate}/resume-parses"), "post", "202"),
        (
            format!("{candidate}/resume-parses/{{parse_id}}"),
            "get",
            "200",
        ),
        (format!("{unit}/inbound-email"), "post", "201"),
        (format!("{job}/match-settings"), "get", "200"),
        (format!("{job}/match-settings"), "put", "200"),
        (format!("{job}/ranking"), "get", "200"),
    ] {
        let operation = &doc["paths"][&path][method];
        assert!(
            operation["responses"][status].is_object(),
            "{method} {path}"
        );
        assert_eq!(operation["x-contract-only"], true, "{method} {path}");
        assert!(served["paths"][&path][method].is_null(), "{method} {path}");
    }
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
    assert!(serde_json::from_value::<contract::MatchSettings>(settings).is_err());
    let review = json!({ "decision": "accept", "application_id": "x" });
    assert!(serde_json::from_value::<contract::ReviewResumeDocument>(review).is_err());
}
