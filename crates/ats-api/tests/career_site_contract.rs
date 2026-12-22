//! Career site operations published for both fixture-backed and live clients.

use ats_api::career_site_contract::{CareerSiteJobDepartment, PublishCareerSiteRevision};
use ats_api::openapi;
use ats_core::ai::JsonSchema;
use ats_core::career_site::document::{CareerSiteDocument, generation_schema};
use ats_core::ids::CareerSiteRevisionId;
use proptest::prelude::*;
use serde_json::{Value, json};

#[test]
fn career_site_operations_are_documented_without_serving_preview_routes() {
    let doc: Value = serde_json::from_str(&openapi::to_json()).unwrap();
    let served = serde_json::to_value(openapi::served_document()).unwrap();
    let root = "/v1/business-units/{business_unit_id}/career-site";
    for (path, method, status, schema) in [
        (root.to_owned(), "get", "200", "CareerSiteSettings"),
        (root.to_owned(), "patch", "200", "CareerSiteSettings"),
        (
            format!("{root}/revisions"),
            "get",
            "200",
            "CareerSiteRevisionPage",
        ),
        (
            format!("{root}/revisions"),
            "post",
            "201",
            "CareerSiteRevision",
        ),
        (
            format!("{root}/revisions/generate"),
            "post",
            "201",
            "CareerSiteRevision",
        ),
        (
            format!(
                "{root}/revisions/{revision_id}",
                revision_id = "{revision_id}"
            ),
            "get",
            "200",
            "CareerSiteRevision",
        ),
        (
            format!(
                "{root}/revisions/{revision_id}/publish",
                revision_id = "{revision_id}"
            ),
            "post",
            "200",
            "CareerSiteRevision",
        ),
        (
            "/v1/public/organizations/{organization_slug}/career-sites".to_owned(),
            "get",
            "200",
            "PublicCareerSites",
        ),
        (
            "/v1/public/organizations/{organization_slug}/career-sites/{career_site_slug}"
                .to_owned(),
            "get",
            "200",
            "PublicCareerSite",
        ),
    ] {
        assert_eq!(
            doc["paths"][&path][method]["responses"][status]["content"]["application/json"]["schema"]
                ["$ref"],
            format!("#/components/schemas/{schema}"),
            "{method} {path}"
        );
        assert!(served["paths"][&path].is_null(), "{method} {path}");
    }
}

fn wire_document(headline: &str) -> Value {
    json!({
        "version": 1,
        "theme": {
            "theme_mode": "light", "brand_primary_color": "#244A92",
            "font_pair": "veytor", "logo_url": null
        },
        "blocks": [
            {"type": "hero", "headline": headline, "subheadline": "", "cta_label": "See roles"},
            {"type": "open_roles_board", "title": "Open roles", "filters": {"country": true, "department": true}}
        ]
    })
}

#[test]
fn gateway_schema_projects_out_only_the_logo_and_keeps_strict_objects() {
    let doc: Value = serde_json::from_str(&openapi::to_json()).unwrap();
    let schemas = &doc["components"]["schemas"];
    let manual = JsonSchema::new(json!({
        "$ref": "#/components/schemas/CareerSiteDocument",
        "components": doc["components"],
    }))
    .unwrap();
    let generated = generation_schema().unwrap();
    let mut base = wire_document("Build with us");
    assert!(manual.is_valid(&base));
    assert!(!generated.is_valid(&base));
    base["theme"].as_object_mut().unwrap().remove("logo_url");
    assert!(!manual.is_valid(&base));
    assert!(generated.is_valid(&base));

    let mut projection = resolve_references(&schemas["CareerSiteDocument"], schemas);
    let theme = &mut projection["properties"]["theme"];
    theme["properties"]
        .as_object_mut()
        .unwrap()
        .remove("logo_url");
    theme["required"]
        .as_array_mut()
        .unwrap()
        .retain(|field| field != "logo_url");
    assert_eq!(generated.value(), &projection);

    for (pointer, value) in [
        ("/blocks/0/id", Value::Null),
        ("/blocks/0/cta_label", json!("")),
        ("/blocks/1/type", json!("unlisted")),
        ("/theme/brand_primary_color", json!("red")),
        ("/theme/logo_url", json!("https://example.test/logo.png")),
        ("/blocks/0/url", json!("https://example.test/")),
    ] {
        let mut invalid = base.clone();
        let (parent, property) = pointer.rsplit_once('/').unwrap();
        invalid.pointer_mut(parent).unwrap()[property] = value;
        assert!(!generated.is_valid(&invalid), "{pointer}");
        if property != "logo_url" {
            invalid["theme"]["logo_url"] = Value::Null;
            assert!(!manual.is_valid(&invalid), "{pointer}");
            if matches!(property, "id" | "url" | "type") {
                assert!(
                    serde_json::from_value::<CareerSiteDocument>(invalid).is_err(),
                    "{pointer}"
                );
            }
        }
    }
}

fn resolve_references(value: &Value, schemas: &Value) -> Value {
    if let Some(reference) = value["$ref"].as_str() {
        let name = reference.strip_prefix("#/components/schemas/").unwrap();
        return resolve_references(&schemas[name], schemas);
    }
    match value {
        Value::Object(fields) => Value::Object(
            fields
                .iter()
                .map(|(name, field)| (name.clone(), resolve_references(field, schemas)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| resolve_references(item, schemas))
                .collect(),
        ),
        value => value.clone(),
    }
}

#[test]
fn publish_requires_an_explicit_expectation_and_department_patch_preserves_null() {
    assert!(serde_json::from_value::<PublishCareerSiteRevision>(json!({})).is_err());
    let publish: PublishCareerSiteRevision =
        serde_json::from_value(json!({"expected_published_revision_id": null})).unwrap();
    assert_eq!(publish.expected_published_revision_id, None);
    let id = CareerSiteRevisionId::new();
    let wire = json!({ "expected_published_revision_id": id.to_string() });
    let publish: PublishCareerSiteRevision = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(publish.expected_published_revision_id, Some(id));
    assert_eq!(serde_json::to_value(publish).unwrap(), wire);

    for (wire, value) in [
        (json!({}), None),
        (json!({"department": null}), Some(None)),
        (
            json!({"department": "Design"}),
            Some(Some("Design".to_owned())),
        ),
    ] {
        let request: CareerSiteJobDepartment = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(request.department, value);
        assert_eq!(serde_json::to_value(request).unwrap(), wire);
    }
}

proptest! {
    #[test]
    fn structural_documents_round_trip_with_unicode_headlines(headline in "[a-zA-Z0-9 \u{00e9}]{1,120}") {
        let wire = wire_document(&headline);
        let document: CareerSiteDocument = serde_json::from_value(wire.clone()).unwrap();
        prop_assert_eq!(serde_json::to_value(document).unwrap(), wire);
    }
}

#[test]
fn job_writes_keep_the_live_schema_and_expose_department_only_in_the_preview() {
    let doc: Value = serde_json::from_str(&openapi::to_json()).unwrap();
    let schemas = &doc["components"]["schemas"];
    for (path, method, name, preview) in [
        (
            "/v1/business-units/{business_unit_id}/jobs",
            "post",
            "CreateJob",
            "CreateJobCareerSitePreview",
        ),
        (
            "/v1/business-units/{business_unit_id}/jobs/{job_id}",
            "patch",
            "UpdateJob",
            "UpdateJobCareerSitePreview",
        ),
    ] {
        let operation = &doc["paths"][path][method];
        assert_eq!(
            operation["requestBody"]["content"]["application/json"]["schema"]["$ref"],
            format!("#/components/schemas/{name}")
        );
        assert!(schemas[name]["properties"]["department"].is_null());
        assert!(
            operation["description"]
                .as_str()
                .unwrap()
                .contains(&format!(
                    "The live API returns 422 for `department` until S1. See `{preview}`"
                ))
        );
        assert_eq!(schemas[preview]["x-contract-only"], true);
        assert_eq!(
            schemas[preview]["properties"]["department"]["type"],
            json!(["string", "null"])
        );
        assert_eq!(
            schemas[preview]["properties"]["title"],
            schemas[name]["properties"]["title"]
        );
    }
}
