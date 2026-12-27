//! The importer operations are published for clients and served by nobody yet, and their names
//! are the stored names.

use ats_api::import_contract as contract;
use ats_api::openapi;
use ats_core::imports::model;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

const BASE: &str = "/v1/business-units/{business_unit_id}/imports";

#[test]
fn every_import_operation_is_documented_without_being_served() {
    let doc: Value = serde_json::from_str(&openapi::to_json()).unwrap();
    let served = serde_json::to_value(openapi::served_document()).unwrap();
    for (path, method) in [
        ("", "post"),
        ("", "get"),
        ("/{import_id}", "get"),
        ("/{import_id}/values", "get"),
        ("/{import_id}/mapping", "put"),
        ("/{import_id}/cancel", "post"),
        ("/{import_id}/rows", "get"),
        ("/{import_id}/errors.csv", "get"),
        ("/{import_id}/commit", "post"),
    ] {
        let path = format!("{BASE}{path}");
        let operation = &doc["paths"][&path][method];
        assert_eq!(operation["x-contract-only"], true, "{method} {path}");
        assert!(served["paths"][&path][method].is_null(), "{method} {path}");
        for (status, response) in operation["responses"].as_object().unwrap() {
            assert!(
                response["headers"]["Cache-Control"].is_object(),
                "{method} {path} {status}"
            );
        }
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
        ($($wire:ident = $stored:ident,)*) => {$(
            same_names::<contract::$wire>(model::$stored::ALL.iter().map(|value| value.as_str()));
        )*};
    }
    check! {
        ImportStatus = BatchStatus,
        ImportRowAction = RowAction,
        ImportCommittedAction = CommittedAction,
        ImportSkipReason = SkipReason,
        ImportAvailableAction = AvailableAction,
        ImportDateFormat = DateFormat,
        ImportMappingCode = MappingCode,
        ImportCommitCode = CommitCode,
        ImportRowErrorCode = RowErrorCode,
        ImportRowWarningCode = RowWarningCode,
        ImportKey = KeyName,
    }
}

#[test]
fn a_mapping_of_the_contract_reads_as_the_stored_mapping() {
    let job = "00000000-0000-4000-8000-000000000001";
    let sent = json!({
        "delimiter": ";",
        "fields": { "email": 0, "full_name": 1, "job": 2, "stage": 3 },
        "defaults": { "country_code": "BR", "date_format": "DD/MM/YYYY" },
        "values": { "job": { "Dev": job, "Old": null }, "stage": { job: { "New": job } } },
    });
    let wire: contract::ImportMapping = serde_json::from_value(sent.clone()).unwrap();
    let stored: model::Mapping =
        serde_json::from_value(serde_json::to_value(wire).unwrap()).unwrap();
    assert_eq!(serde_json::to_value(stored).unwrap(), sent);
}
