//! The talent pool operations and schemas of the API contract.

use ats_api::error::FieldError;
use ats_api::openapi;
use ats_api::talent_pool_contract as contract;
use ats_core::jobs::SalaryPeriod;
use serde_json::{Value, json};

#[test]
fn the_talent_search_operations_are_served() {
    let doc: Value = serde_json::from_str(&openapi::to_json()).unwrap();
    let served = serde_json::to_value(openapi::served_document()).unwrap();
    for operation in ["search", "lookup", "natural-search"] {
        let path = format!("/v1/business-units/{{business_unit_id}}/talent-pool/{operation}");
        assert!(
            served["paths"][&path]["post"]["responses"]["200"].is_object(),
            "{path}"
        );
        assert!(
            doc["paths"][&path]["post"]["x-contract-only"].is_null(),
            "{path}"
        );
    }
    for schema in [
        "StructuredSearchFilter",
        "TalentSearchResult",
        "MatchJustification",
        "NaturalSearchResult",
        "TalentRediscoveryRun",
        "RediscoverySuggestion",
        "JobPreferences",
        "CandidateContact",
        "TalentKeyLookupResult",
    ] {
        assert!(doc["components"]["schemas"][schema].is_object(), "{schema}");
    }
}

#[test]
fn the_rediscovery_operations_are_published_as_contract_only() {
    let doc: Value = serde_json::from_str(&openapi::to_json()).unwrap();
    let unit = "/v1/business-units/{business_unit_id}";
    let suggestion = format!("{unit}/rediscovery-suggestions/{{suggestion_id}}");
    for (method, path, success, body) in [
        (
            "get",
            format!("{unit}/jobs/{{job_id}}/rediscovery"),
            "200",
            "JobRediscovery",
        ),
        ("get", format!("{suggestion}/add-plan"), "200", "AddPlan"),
        (
            "post",
            format!("{suggestion}/add"),
            "201",
            "PipelineApplication",
        ),
        (
            "post",
            format!("{suggestion}/dismiss"),
            "200",
            "RediscoverySuggestion",
        ),
    ] {
        let operation = &doc["paths"][&path][method];
        assert_eq!(operation["x-contract-only"], true, "{method} {path}");
        assert_eq!(
            operation["responses"][success]["content"]["application/json"]["schema"]["$ref"],
            format!("#/components/schemas/{body}"),
            "{method} {path}"
        );
    }
    let add = &doc["paths"][format!("{suggestion}/add")]["post"];
    assert_eq!(
        add["requestBody"]["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/AddRediscoverySuggestion"
    );
    let conflict = &add["responses"]["409"]["content"]["application/problem+json"]["schema"];
    assert_eq!(
        conflict["$ref"],
        "#/components/schemas/RediscoveryAddConflict"
    );
}

#[test]
fn write_bodies_reject_unknown_members_and_default_the_optional_ones() {
    let empty: contract::StructuredSearchFilter = serde_json::from_value(json!({})).unwrap();
    assert!(empty.skills.is_empty() && empty.location.is_none());
    for filter in [
        json!({ "gender": "female" }),
        json!({ "experience": { "min_age": 30 } }),
        json!({ "location": { "country_code": "US", "nationality": "US" } }),
        json!({ "skills": [{ "name": "Rust", "weight": 2 }] }),
    ] {
        let parsed = serde_json::from_value::<contract::StructuredSearchFilter>(filter.clone());
        assert!(parsed.is_err(), "{filter}");
    }
    let search = json!({ "semantic_text": "", "filter": {}, "weights": {} });
    assert!(serde_json::from_value::<contract::TalentSearchRequest>(search).is_err());
    let lookup = json!({ "key": "a@example.test", "kind": "email" });
    assert!(serde_json::from_value::<contract::TalentKeyLookup>(lookup).is_err());
}

#[test]
fn pay_periods_are_the_stored_names() {
    for period in SalaryPeriod::ALL {
        let pay = json!({ "min_cents": 1, "currency": "USD", "period": period.as_str() });
        let wire: contract::DesiredPay = serde_json::from_value(pay.clone()).unwrap();
        assert_eq!(serde_json::to_value(wire).unwrap(), pay);
    }
}

#[test]
fn a_field_error_locates_a_refused_query_and_stays_as_before_elsewhere() {
    let plain = FieldError::new("/name", "Enter a name.");
    assert_eq!(
        serde_json::to_value(plain).unwrap(),
        json!({ "pointer": "/name", "message": "Enter a name." })
    );
    let coded = FieldError::with_code("/name", "name.required", "Enter a name.");
    assert_eq!(
        serde_json::to_value(&coded).unwrap(),
        json!({ "pointer": "/name", "message": "Enter a name.", "code": "name.required" })
    );
    let located = FieldError {
        start: Some(5),
        end: Some(21),
        key_kind: Some(contract::TalentKeyKind::Phone),
        rule_id: Some("us.age.limit".to_owned()),
        ..coded
    };
    let wire = serde_json::to_value(located).unwrap();
    assert_eq!(
        (
            &wire["start"],
            &wire["end"],
            &wire["key_kind"],
            &wire["rule_id"]
        ),
        (
            &json!(5),
            &json!(21),
            &json!("phone"),
            &json!("us.age.limit")
        )
    );

    let doc: Value = serde_json::from_str(&openapi::to_json()).unwrap();
    let schema = &doc["components"]["schemas"]["FieldError"];
    for member in ["start", "end", "key_kind", "rule_id"] {
        assert!(!schema["properties"][member].is_null(), "{member}");
        let required = schema["required"].as_array().unwrap();
        assert!(!required.contains(&json!(member)), "{member}");
    }
}

#[test]
fn a_search_finding_can_quote_its_source_and_follow_no_law() {
    let doc: Value = serde_json::from_str(&openapi::to_json()).unwrap();
    let schemas = &doc["components"]["schemas"];
    assert_eq!(
        schemas["TalentSearchResult"]["properties"]["findings"]["items"]["$ref"],
        "#/components/schemas/TalentSearchFinding"
    );
    let finding = &schemas["TalentSearchFinding"];
    let required = finding["required"].as_array().unwrap();
    for member in ["legal_reference", "source_text"] {
        assert!(!finding["properties"][member].is_null(), "{member}");
        assert!(!required.contains(&json!(member)), "{member}");
    }
    // Every member of a job's finding is here too, and the job's finding is unchanged.
    let job = schemas["FindingBody"]["properties"].as_object().unwrap();
    for member in job.keys() {
        assert!(!finding["properties"][member].is_null(), "{member}");
    }
    assert!(!job.contains_key("source_text"));
    let job_required = schemas["FindingBody"]["required"].as_array().unwrap();
    assert!(job_required.contains(&json!("legal_reference")));
}

#[test]
fn the_pay_ceiling_of_a_search_has_the_bounds_of_desired_pay() {
    let doc: Value = serde_json::from_str(&openapi::to_json()).unwrap();
    let schemas = &doc["components"]["schemas"];
    let ceiling = &schemas["TalentCompensationFilter"]["properties"]["max_cents"];
    let desired = &schemas["DesiredPay"]["properties"]["min_cents"];
    assert_eq!(ceiling["minimum"], desired["minimum"]);
    assert_eq!(ceiling["maximum"], desired["maximum"]);
    assert!(!ceiling["maximum"].is_null());
}
