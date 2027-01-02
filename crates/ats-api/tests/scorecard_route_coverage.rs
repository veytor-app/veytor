//! Review every response capable of carrying scorecard evaluation content.

use std::collections::BTreeSet;

use serde_json::{Value, json};

fn reaches_content(document: &Value, value: &Value, visited: &mut BTreeSet<String>) -> bool {
    match value {
        Value::Object(object) => {
            if let Some(reference) = object.get("$ref").and_then(Value::as_str) {
                if reference.ends_with("/InterviewSynthesis")
                    || reference.ends_with("/VisibleSubmission")
                    || reference.ends_with("/ExportedSubmission")
                {
                    return true;
                }
                if reference.strip_prefix('#').is_some_and(|pointer| {
                    visited.insert(reference.to_owned())
                        && document
                            .pointer(pointer)
                            .is_some_and(|schema| reaches_content(document, schema, visited))
                }) {
                    return true;
                }
            }
            object
                .values()
                .any(|child| reaches_content(document, child, visited))
        }
        Value::Array(items) => items
            .iter()
            .any(|child| reaches_content(document, child, visited)),
        _ => false,
    }
}

fn response_has_non_json(
    document: &Value,
    response: &Value,
    visited: &mut BTreeSet<String>,
) -> bool {
    if let Some(reference) = response["$ref"].as_str() {
        assert!(
            visited.insert(reference.to_owned()),
            "cyclic response reference {reference}"
        );
        let pointer = reference
            .strip_prefix('#')
            .expect("external response reference requires review");
        let target = document
            .pointer(pointer)
            .expect("unresolved response reference");
        return response_has_non_json(document, target, visited);
    }
    response["content"].as_object().is_some_and(|media| {
        media.keys().any(|media| {
            !matches!(
                media.as_str(),
                "application/json" | "application/problem+json"
            )
        })
    })
}

fn readers(document: &Value) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut content = BTreeSet::new();
    let mut other_media = BTreeSet::new();
    for (path, operations) in document["paths"].as_object().unwrap() {
        for (verb, operation) in operations.as_object().unwrap() {
            let Some(responses) = operation["responses"].as_object() else {
                continue;
            };
            let name = format!("{verb} {path}");
            if reaches_content(document, &operation["responses"], &mut BTreeSet::new()) {
                content.insert(name.clone());
            }
            for response in responses.values() {
                if response_has_non_json(document, response, &mut BTreeSet::new()) {
                    other_media.insert(name.clone());
                }
            }
        }
    }
    (content, other_media)
}

fn expected_readers() -> BTreeSet<String> {
    [
        "get /v1/business-units/{business_unit_id}/recorded-interviews/{interview_id}/synthesis",
        "get /v1/business-units/{business_unit_id}/applications/{application_id}/scorecards",
        "post /v1/business-units/{business_unit_id}/applications/{application_id}/stages/{stage_id}/scorecard",
        "post /v1/business-units/{business_unit_id}/candidates/{candidate_id}/export",
        "get /v1/portal/export",
        // A link session can download the same candidate export when confirming a waiting request.
        "post /v1/portal/requests/{id}/confirm",
    ].into_iter().map(str::to_owned).collect()
}

#[test]
fn only_reviewed_operations_can_return_evaluation_content() {
    let document = serde_json::to_value(ats_api::openapi::document()).unwrap();
    let (content, other_media) = readers(&document);
    assert_eq!(content, expected_readers());
    let reviewed_non_json = BTreeSet::from([
        "get /v1/files/{token}".to_owned(),
        "get /v1/export-files/interview-recording/{token}".to_owned(),
        // The calendar file of one booking holds the interview's times and links.
        "get /v1/scheduling/current/calendar.ics".to_owned(),
        // A recording is the interview media, with no scorecard evaluation attached.
        "get /v1/business-units/{business_unit_id}/recorded-interviews/{interview_id}/recording"
            .to_owned(),
        // Pipeline events carry IDs and control frames, never evaluation content.
        "get /v1/business-units/{business_unit_id}/jobs/{job_id}/pipeline/events".to_owned(),
        // The public XML job feed is built from published jobs alone.
        "get /v1/public/organizations/{organization_slug}/feeds/jobs.xml".to_owned(),
        // ScreeningRead and unmasked access are rechecked after storage I/O. Only
        // verified, live recipients' original Ogg audio is returned, never an AI evaluation.
        "get /v1/business-units/{business_unit_id}/screening-sessions/{session_id}/messages/{message_id}/audio".to_owned(),
        // Staff handover and the candidate's export link serve the same original Ogg audio,
        // rechecked at each use, never an AI evaluation.
        "get /v1/business-units/{business_unit_id}/privacy-requests/{request_id}/screening-audio/{message_id}".to_owned(),
        "get /v1/export-files/screening-audio/{token}".to_owned(),
        // Meta's handshake echoes the caller's own challenge as plain text.
        "get /v1/webhooks/messaging/whatsapp_cloud/{account_id}".to_owned(),
        // An import's error report holds its row errors and the file's own values.
        "get /v1/business-units/{business_unit_id}/imports/{import_id}/errors.csv".to_owned(),
    ]);
    let unreviewed: Vec<_> = other_media
        .difference(&reviewed_non_json)
        .filter(|operation| !content.contains(*operation))
        .collect();
    assert!(
        unreviewed.is_empty(),
        "unreviewed non-JSON responses: {unreviewed:?}"
    );
}

#[test]
fn an_unlisted_fixture_route_is_detected_through_nested_references() {
    let mut document = serde_json::to_value(ats_api::openapi::document()).unwrap();
    document["components"]["schemas"]["FixtureEnvelope"] = json!({
        "type": "object", "properties": {"values": {"type": "array", "items": {"$ref": "#/components/schemas/VisibleSubmission"}}}
    });
    document["paths"]["/fixture"] = json!({"get":{"responses":{"200":{"content":{
        "application/json":{"schema":{"$ref":"#/components/schemas/FixtureEnvelope"}}
    }}}}});
    let (content, _) = readers(&document);
    assert!(content.contains("get /fixture"));
    assert_ne!(content, expected_readers());
}

#[test]
fn unlisted_referenced_downloads_and_default_responses_are_detected() {
    let mut document = serde_json::to_value(ats_api::openapi::document()).unwrap();
    document["components"]["responses"] = json!({
        "Download": {"description": "download", "content": {"application/pdf": {}}},
        "Indirect": {"$ref": "#/components/responses/Download"}
    });
    document["paths"]["/fixture-download"] = json!({"get":{"responses":{
        "200":{"$ref":"#/components/responses/Indirect"}
    }}});
    document["paths"]["/fixture-default"] = json!({"get":{"responses":{
        "default":{"content":{"application/octet-stream":{}}}
    }}});
    document["paths"]["/fixture-error-download"] = json!({"get":{"responses":{
        "422":{"$ref":"#/components/responses/Download"}
    }}});
    document["paths"]["/fixture-problem"] = json!({"get":{"responses":{
        "422":{"content":{"application/problem+json":{}}}
    }}});
    let (_, media) = readers(&document);
    assert!(media.contains("get /fixture-error-download"));
    assert!(!media.contains("get /fixture-problem"));
    assert!(media.contains("get /fixture-download"));
    assert!(media.contains("get /fixture-default"));
}
