//! Fast Apply operations published for fixture-backed clients before they are served.

use ats_api::fast_apply_contract::{
    ApplicationFileType, ApplicationIdentityField, ApplicationInput, ApplicationSource,
    IntakeDropKind, SubmissionErasureRequest,
};
use ats_api::openapi;
use ats_core::fast_apply::{
    DocumentContentKind, IdentityField, IntakeDropReason, SubmissionSource,
};
use serde::Serialize;
use serde_json::{Value, json};

fn document() -> Value {
    serde_json::from_str(&openapi::to_json()).unwrap()
}

#[test]
fn fast_apply_operations_are_documented_without_being_served() {
    let doc = document();
    let served = serde_json::to_value(openapi::served_document()).unwrap();
    let public = "/v1/public/organizations/{organization_slug}";
    let unit = "/v1/business-units/{business_unit_id}";
    for (path, method, status) in [
        (
            format!("{public}/jobs/{{job_id}}/application-form"),
            "get",
            "200",
        ),
        (
            format!("{public}/jobs/{{job_id}}/applications"),
            "post",
            "202",
        ),
        (format!("{public}/application-codes"), "post", "202"),
        ("/v1/portal/application-confirmations".into(), "post", "200"),
        ("/v1/portal/application-submissions".into(), "get", "200"),
        (
            "/v1/portal/application-submissions/{submission_id}/confirmation".into(),
            "post",
            "200",
        ),
        (
            "/v1/privacy/application-submission-erasures".into(),
            "post",
            "200",
        ),
        ("/v1/privacy/confirmation-emails".into(), "get", "200"),
        ("/v1/privacy/confirmation-emails".into(), "put", "200"),
        (format!("{unit}/jobs/{{job_id}}/intake-drops"), "get", "200"),
        (
            format!("{unit}/candidates/{{candidate_id}}/documents"),
            "get",
            "200",
        ),
        (
            format!("{unit}/candidates/{{candidate_id}}/documents/{{document_id}}/download"),
            "post",
            "200",
        ),
    ] {
        let operation = &doc["paths"][&path][method];
        assert!(
            operation["responses"][status].is_object(),
            "{method} {path}"
        );
        assert_eq!(operation["x-contract-only"], true, "{method} {path}");
        assert!(served["paths"][&path].is_null(), "{method} {path}");
    }
}

#[test]
fn served_bodies_gain_only_optional_members() {
    let doc = document();
    let schemas = &doc["components"]["schemas"];
    for (body, member) in [
        ("PipelineApplication", "intake"),
        ("PublicJobBody", "form_revision"),
        ("RequestEntry", "completeness"),
        ("PortalPrivacyRequest", "completeness"),
    ] {
        let parts = match schemas[body]["allOf"].as_array() {
            Some(parts) => parts.clone(),
            None => vec![schemas[body].clone()],
        };
        assert!(
            parts
                .iter()
                .any(|part| part["properties"][member].is_object()),
            "{body}.{member}"
        );
        assert!(
            parts.iter().all(|part| part["required"]
                .as_array()
                .is_none_or(|required| !required.contains(&json!(member)))),
            "{body}.{member} must stay optional"
        );
    }
}

fn name(value: impl Serialize) -> Value {
    serde_json::to_value(value).unwrap()
}

#[test]
fn contract_names_are_the_stored_names() {
    for (wire, stored) in [
        (
            name(ApplicationFileType::Pdf),
            DocumentContentKind::Pdf.as_str(),
        ),
        (
            name(ApplicationFileType::Docx),
            DocumentContentKind::Docx.as_str(),
        ),
        (
            name(ApplicationFileType::Jpeg),
            DocumentContentKind::Jpeg.as_str(),
        ),
        (
            name(ApplicationFileType::Png),
            DocumentContentKind::Png.as_str(),
        ),
        (
            name(ApplicationIdentityField::FullName),
            IdentityField::FullName.as_str(),
        ),
        (
            name(ApplicationIdentityField::LinkedinUrl),
            IdentityField::LinkedinUrl.as_str(),
        ),
        (
            name(ApplicationIdentityField::TaxId),
            IdentityField::TaxId.as_str(),
        ),
        (
            name(ApplicationSource::CareerSite),
            SubmissionSource::CareerSite.as_str(),
        ),
        (
            name(ApplicationSource::JobBoard),
            SubmissionSource::JobBoard.as_str(),
        ),
        (
            name(ApplicationSource::Referral),
            SubmissionSource::Referral.as_str(),
        ),
        (
            name(IntakeDropKind::Limit),
            IntakeDropReason::Limit.as_str(),
        ),
        (name(IntakeDropKind::Cap), IntakeDropReason::Cap.as_str()),
        (
            name(IntakeDropKind::Expired),
            IntakeDropReason::Expired.as_str(),
        ),
    ] {
        assert_eq!(wire, stored);
    }
}

#[test]
fn write_bodies_reject_unknown_members() {
    let input = json!({
        "full_name": "Example Candidate", "locale": "en-US", "form_revision": "r",
        "knockout_answers": [], "consents": [],
        "privacy_notice": { "version": 1, "sha256": "s" }, "website": ""
    });
    assert!(serde_json::from_value::<ApplicationInput>(input.clone()).is_ok());
    let mut extended = input;
    extended["candidate_id"] = json!("x");
    assert!(serde_json::from_value::<ApplicationInput>(extended).is_err());

    // The erasure route takes an email only: a phone selector is never silently ignored.
    let phone = json!({ "email": "a@example.test", "identity_checked": true, "phone": "+1" });
    assert!(serde_json::from_value::<SubmissionErasureRequest>(phone).is_err());
}
