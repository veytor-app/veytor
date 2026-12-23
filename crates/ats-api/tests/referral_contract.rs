//! Referral link operations published for fixture-backed clients before they are served.

use ats_api::openapi;
use serde_json::{Value, json};

fn document() -> Value {
    serde_json::from_str(&openapi::to_json()).unwrap()
}

#[test]
fn referral_link_operations_are_documented_without_being_served() {
    let doc = document();
    let served = serde_json::to_value(openapi::served_document()).unwrap();
    let unit = "/v1/business-units/{business_unit_id}";
    for (path, method, statuses) in [
        (
            format!("{unit}/jobs/{{job_id}}/referral-links"),
            "post",
            &["200", "201", "401", "403", "404", "409"][..],
        ),
        (
            format!("{unit}/referral-links"),
            "get",
            &["200", "400", "401", "403", "404"][..],
        ),
    ] {
        let operation = &doc["paths"][&path][method];
        for status in statuses {
            assert!(
                operation["responses"][status].is_object(),
                "{method} {path} {status}"
            );
        }
        assert_eq!(operation["x-contract-only"], true, "{method} {path}");
        assert!(served["paths"][&path].is_null(), "{method} {path}");
    }
}

#[test]
fn a_referral_link_carries_no_candidate_data() {
    let doc = document();
    let members = |schema: &str| -> Vec<String> {
        let mut names: Vec<String> = doc["components"]["schemas"][schema]["properties"]
            .as_object()
            .unwrap_or_else(|| panic!("{schema}"))
            .keys()
            .cloned()
            .collect();
        names.sort();
        names
    };
    assert_eq!(
        members("ReferralLink"),
        ["created_at", "id", "job_id", "url"]
    );
    assert_eq!(
        members("ReferralLinkItem"),
        ["applications", "id", "job", "url"]
    );
    assert_eq!(members("ReferralLinkJob"), ["id", "status", "title"]);
    assert_eq!(members("ReferralLinkList"), ["items", "next_cursor"]);
}

#[test]
fn the_public_job_serves_its_job_posting() {
    let served = serde_json::to_value(openapi::served_document()).unwrap();
    let body = &served["components"]["schemas"]["PublicJobBody"];
    let own = body["allOf"]
        .as_array()
        .unwrap()
        .iter()
        .find(|part| part["properties"]["posting_json_ld"].is_object())
        .expect("posting_json_ld");
    assert!(
        own["required"]
            .as_array()
            .unwrap()
            .contains(&json!("posting_json_ld"))
    );
}
