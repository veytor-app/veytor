use ats_api::openapi;
use serde_json::Value;

#[test]
fn outreach_contract_keeps_notice_fields_out_of_client_writes() {
    let doc: Value = serde_json::from_str(&openapi::to_json()).unwrap();
    let paths = &doc["paths"];
    let unit = "/v1/business-units/{business_unit_id}";
    for (path, method) in [
        ("/crm/import-profile", "post"),
        ("/candidates/{candidate_id}/sourcing-profile", "put"),
    ] {
        let operation = &paths[format!("{unit}{path}")][method];
        let schema = &operation["requestBody"]["content"]["application/json"]["schema"];
        let reference = schema["$ref"].as_str().expect("documented request body");
        let body = doc.pointer(&reference[1..]).unwrap();
        assert_eq!(body["additionalProperties"], false);
        let fields = body["properties"].as_object().unwrap();
        assert!(fields.contains_key("headline"));
        assert!(!fields.contains_key("lawful_basis"));
        assert!(fields.keys().all(|key| !key.starts_with("privacy_notice_")));
    }
}

mod common;

#[path = "common/fast_apply.rs"]
mod fast_apply;

use common::{AuthApp, call};
use fast_apply::open_job;
use serde_json::json;

#[tokio::test]
async fn outreach_import_preserves_the_person_and_notice_on_a_repeat() {
    let app = AuthApp::new().await;
    let opened = open_job(&app, "sourcing").await;
    let root = format!("/v1/business-units/{}", opened.unit);
    let uri = format!("{root}/crm/import-profile");
    let import = json!({
        "job_id": opened.job, "full_name": "Ada Lovelace", "email": "ada@example.com",
        "phone": "+14155550123", "headline": "Private headline", "skills": ["Rust", "rust"],
        "current_title": "Private title", "current_company": "Private company",
        "profile_url": "https://example.com/private-profile", "source_label": "private_source",
        "timezone": "America/New_York"
    });
    let first = call(
        &app.router,
        "POST",
        &uri,
        &opened.owner,
        Some(import.clone()),
    )
    .await;
    assert_eq!(first.status, 201, "{}", first.text);
    let first = first.json();
    let second = call(
        &app.router,
        "POST",
        &uri,
        &opened.owner,
        Some(json!({
            "job_id": opened.job, "full_name": "Different name", "email": " ADA@EXAMPLE.COM ",
            "phone": "+14155550199", "headline": null
        })),
    )
    .await;
    assert_eq!(second.status, 200, "{}", second.text);
    let second = second.json();
    assert_eq!(first["candidate_id"], second["candidate_id"]);
    assert_eq!(first["prospect"]["id"], second["prospect"]["id"]);
    let candidate = &second["prospect"]["candidate"];
    assert_eq!(candidate["full_name"], "Ada Lovelace");
    assert_eq!(candidate["phone"], "+14155550123");
    assert_eq!(candidate["privacy_notice"]["status"], "pending");
    assert_eq!(
        candidate["privacy_notice"]["due_at"],
        first["prospect"]["candidate"]["privacy_notice"]["due_at"]
    );
    assert_eq!(
        second["prospect"]["sourcing_profile"]["skills"],
        json!(["Rust"])
    );
    assert!(second["prospect"]["sourcing_profile"]["headline"].is_null());

    let profile = format!(
        "{root}/candidates/{}/sourcing-profile",
        first["candidate_id"].as_str().unwrap()
    );
    for key in [
        "lawful_basis",
        "privacy_notice_due_at",
        "privacy_notice_given_at",
        "privacy_notice_via",
        "privacy_notice_version",
        "privacy_notice_message_id",
        "privacy_notice_address_kind",
        "privacy_notice_address_hash",
        "privacy_notice_backstop",
    ] {
        let mut attempted_import = import.clone();
        attempted_import[key] = Value::Null;
        for (method, path, body) in [
            ("PUT", &profile, json!({(key): null})),
            ("POST", &uri, attempted_import),
        ] {
            let denied = call(&app.router, method, path, &opened.owner, Some(body)).await;
            assert_eq!(denied.status, 422, "{method} {key}: {}", denied.text);
            assert_eq!(denied.json()["errors"][0]["pointer"], format!("/{key}"));
        }
    }
    let got = call(&app.router, "GET", &profile, &opened.owner, None).await;
    assert_eq!(got.status, 200, "{}", got.text);
    assert_eq!(
        got.json()["privacy_notice_due_at"],
        candidate["privacy_notice"]["due_at"]
    );

    let export = format!(
        "{root}/candidates/{}/export",
        first["candidate_id"].as_str().unwrap()
    );
    let response = call(&app.router, "POST", &export, &opened.owner, None).await;
    assert_eq!(response.status, 200, "{}", response.text);
    let document = response.json();
    let outreach = &document["outreach"];
    assert_eq!(outreach["sourcing_profile"]["skills"], json!(["Rust"]));
    assert_eq!(
        outreach["privacy_notice_due_at"],
        candidate["privacy_notice"]["due_at"]
    );
    assert_eq!(outreach["prospects"][0]["job_title"], "Platform Engineer");
    assert_eq!(outreach["prospects"][0]["status"], "sourced");
    let audit = ats_core::testing::snapshot(&app.pool, "audit_logs").await;
    assert_eq!(
        audit
            .iter()
            .filter(|row| row.contains("outreach.profile_imported"))
            .count(),
        2
    );
    for value in [
        "Ada Lovelace",
        "ada@example.com",
        "+14155550123",
        "Private headline",
        "Private title",
        "Private company",
        "private-profile",
        "private_source",
        "America/New_York",
        "Rust",
    ] {
        assert!(
            audit.iter().all(|row| !row.contains(value)),
            "audit exposed {value}"
        );
    }
}

#[tokio::test]
async fn outreach_sequences_reject_unknown_placeholders_and_preview_without_delivery() {
    let app = AuthApp::new().await;
    let opened = open_job(&app, "sequence").await;
    let root = format!("/v1/business-units/{}", opened.unit);
    let uri = format!("{root}/jobs/{}/outreach-sequences", opened.job);
    let mut request = json!({
        "name": "Introduction", "locale": "en-US",
        "steps": [{"channel":"email","subject":"Hello {first_name}","body":"{unknown}","wait_days":0}]
    });
    let denied = call(
        &app.router,
        "POST",
        &uri,
        &opened.owner,
        Some(request.clone()),
    )
    .await;
    assert_eq!(denied.status, 422, "{}", denied.text);
    assert_eq!(denied.json()["errors"][0]["pointer"], "/steps/0/body");
    request["steps"][0]["body"] = json!("Hello from {current_company|our team}");
    let created = call(&app.router, "POST", &uri, &opened.owner, Some(request)).await;
    assert_eq!(created.status, 201, "{}", created.text);
    let created = created.json();
    let id = created["id"].as_str().unwrap();
    let prospect = call(
        &app.router,
        "POST",
        &format!("{root}/crm/import-profile"),
        &opened.owner,
        Some(json!({"job_id":opened.job,"full_name":"Ada Lovelace","email":"ada@example.com"})),
    )
    .await;
    assert_eq!(prospect.status, 201, "{}", prospect.text);
    let preview = call(
        &app.router,
        "POST",
        &format!("{root}/outreach-sequences/{id}/preview"),
        &opened.owner,
        Some(json!({"prospect_id":prospect.json()["prospect"]["id"]})),
    )
    .await;
    assert_eq!(preview.status, 200, "{}", preview.text);
    let preview = preview.json();
    let step = &preview["steps"][0];
    assert_eq!(step["subject"], "Hello Ada");
    assert_eq!(step["facts_used"], json!(["first_name", "fallback"]));
    assert!(
        step["body"]
            .as_str()
            .unwrap()
            .contains("https://example.invalid/notice")
    );
    assert_eq!(step["footer_included"], true);
    let audit = ats_core::testing::snapshot(&app.pool, "audit_logs").await;
    assert!(
        audit
            .iter()
            .any(|row| row.contains("outreach.sequence_created"))
    );
    for text in [
        "Hello {first_name}",
        "Hello from {current_company|our team}",
    ] {
        assert!(
            audit.iter().all(|row| !row.contains(text)),
            "audit exposed template text"
        );
    }
}
