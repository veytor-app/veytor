//! Talent pool operations published for fixture-backed clients before they are served.

use ats_api::openapi;
use ats_api::talent_pool_contract as contract;
use ats_core::jobs::SalaryPeriod;
use serde_json::{Value, json};

#[test]
fn talent_operations_are_documented_without_being_served() {
    let doc: Value = serde_json::from_str(&openapi::to_json()).unwrap();
    let served = serde_json::to_value(openapi::served_document()).unwrap();
    for operation in ["search", "lookup", "natural-search"] {
        let path = format!("/v1/business-units/{{business_unit_id}}/talent-pool/{operation}");
        assert!(
            doc["paths"][&path]["post"]["responses"]["200"].is_object(),
            "{path}"
        );
        assert_eq!(
            doc["paths"][&path]["post"]["x-contract-only"], true,
            "{path}"
        );
        assert!(served["paths"][&path].is_null(), "{path}");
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
