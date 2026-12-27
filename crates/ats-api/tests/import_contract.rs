//! The importer operations answer privately, the ones not built yet are served by nobody, and
//! their names are the stored names.

use ats_api::import_contract as contract;
use ats_api::openapi;
use ats_core::imports::{
    Target, model,
    reader::{Delimiter, FileError},
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

const BASE: &str = "/v1/business-units/{business_unit_id}/imports";

#[test]
fn every_import_operation_is_private_and_only_the_unbuilt_ones_are_not_served() {
    let doc: Value = serde_json::from_str(&openapi::to_json()).unwrap();
    let served = serde_json::to_value(openapi::served_document()).unwrap();
    for (path, method, is_served) in [
        ("", "post", true),
        ("", "get", true),
        ("/{import_id}", "get", true),
        ("/{import_id}/values", "get", true),
        ("/{import_id}/mapping", "put", true),
        ("/{import_id}/cancel", "post", true),
        ("/{import_id}/rows", "get", false),
        ("/{import_id}/errors.csv", "get", false),
        ("/{import_id}/commit", "post", false),
    ] {
        let path = format!("{BASE}{path}");
        let operation = &doc["paths"][&path][method];
        assert_eq!(
            operation["x-contract-only"] == true,
            !is_served,
            "{method} {path}"
        );
        assert_eq!(
            !served["paths"][&path][method].is_null(),
            is_served,
            "{method} {path}"
        );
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

/// The values the document lists for `schema` are the values serde writes. A rename that does
/// not reach the document publishes the Rust names.
fn publishes(document: &Value, schema: &str, stored: impl IntoIterator<Item = &'static str>) {
    let published = document["components"]["schemas"][schema]["enum"]
        .as_array()
        .unwrap_or_else(|| panic!("{schema} has no enum"));
    let stored: Vec<Value> = stored.into_iter().map(|name| json!(name)).collect();
    assert_eq!(published, &stored, "{schema}");
}

#[test]
fn published_enums_are_the_values_on_the_wire() {
    let document: Value = serde_json::from_str(&openapi::to_json()).unwrap();
    macro_rules! check {
        ($($wire:ident = $stored:ident,)*) => {$(
            publishes(
                &document,
                stringify!($wire),
                model::$stored::ALL.iter().map(|value| value.as_str()),
            );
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
    publishes(
        &document,
        "ImportTarget",
        Target::ALL.iter().map(|target| target.as_str()),
    );
    let files = [
        FileError::Unreadable,
        FileError::NotAnArray,
        FileError::DuplicateMember,
        FileError::JsonMemberLimit,
        FileError::NoHeader,
        FileError::TooManyRows,
        FileError::TooManyColumns,
        FileError::CellTooLong,
        FileError::NestedTooDeep,
    ];
    publishes(
        &document,
        "ImportFailureCode",
        files
            .map(FileError::code)
            .into_iter()
            .chain(["permission_revoked", "job_failed"]),
    );
    publishes(&document, "ImportFormat", ["csv", "json"]);
    publishes(&document, "ImportEncoding", ["utf-8", "windows-1252"]);
    publishes(
        &document,
        "ImportDelimiter",
        Delimiter::ALL.map(Delimiter::as_str),
    );
}

#[test]
fn debug_output_holds_no_file_value() {
    let mapping: contract::ImportMapping = serde_json::from_value(json!({
        "fields": {},
        "values": {
            "job": { "MARKER": null },
            "stage": { "job": { "MARKER": "00000000-0000-4000-8000-000000000001" } },
        },
    }))
    .unwrap();
    let shown = format!("{mapping:?} {:?}", mapping.values);
    assert!(!shown.contains("MARKER"), "{shown}");
}
