//! Pipeline wire-level fixtures and validation against the published schema.

use ats_api::openapi;
use ats_api::pipeline_contract::{
    PipelineApplication, StageEntryAutomationInput, UpdatePipelineStage,
};
use ats_core::ai::JsonSchema;
use serde_json::{Value, json};
use uuid::Uuid;

#[test]
fn patch_preserves_the_difference_between_omitting_and_clearing_a_field() {
    let absent: UpdatePipelineStage = serde_json::from_value(json!({})).unwrap();
    assert_eq!(absent.name, None);
    assert_eq!(absent.after_stage_id, None);
    assert_eq!(serde_json::to_value(absent).unwrap(), json!({}));

    let wire = json!({"name": null, "after_stage_id": null, "entry_automations": []});
    let clear: UpdatePipelineStage = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(clear.name, Some(None));
    assert_eq!(clear.after_stage_id, Some(None));
    assert_eq!(serde_json::to_value(clear).unwrap(), wire);
    assert!(
        serde_json::from_value::<UpdatePipelineStage>(json!({"entry_automations": null})).is_err()
    );

    let wire = json!({"name": "Screening", "after_stage_id": Uuid::nil()});
    let set: UpdatePipelineStage = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(set.after_stage_id, Some(Some(Uuid::nil())));
    assert_eq!(serde_json::to_value(set).unwrap(), wire);
}

#[test]
fn entry_automation_input_names_and_ids_match_the_wire_contract() {
    let notification = json!({"type": "notify_users", "user_ids": [Uuid::nil()]});
    let input: StageEntryAutomationInput = serde_json::from_value(notification.clone()).unwrap();
    assert_eq!(serde_json::to_value(input).unwrap(), notification);

    for rejected in [
        json!({"type": "notify_users", "user_ids": [Uuid::nil()], "id": null}),
        json!({"type": "notify_users", "user_ids": [Uuid::nil()], "unknown": true}),
        json!({"type": "send_email", "subject": "Hello", "body": "Example"}),
    ] {
        assert!(serde_json::from_value::<StageEntryAutomationInput>(rejected).is_err());
    }
}

#[test]
fn automation_patch_schema_and_serde_reject_unknown_members() {
    let doc: Value = serde_json::from_str(&openapi::to_json()).unwrap();
    let schema =
        JsonSchema::new(doc["components"]["schemas"]["StageEntryAutomationInput"].clone()).unwrap();

    for mut automation in [
        json!({"type": "notify_users", "user_ids": [Uuid::nil()]}),
        json!({"type": "send_candidate_email", "subject": "Hello", "body": "Example"}),
    ] {
        assert!(schema.is_valid(&automation));
        assert!(
            serde_json::from_value::<UpdatePipelineStage>(json!({
                "entry_automations": [automation.clone()]
            }))
            .is_ok()
        );

        automation["unknown"] = json!(true);
        assert!(!schema.is_valid(&automation));
        assert!(
            serde_json::from_value::<UpdatePipelineStage>(json!({
                "entry_automations": [automation]
            }))
            .is_err()
        );
    }
}

#[test]
fn application_history_and_masked_candidate_round_trip_in_both_editions() {
    let id = Uuid::nil();
    let timestamp = "2026-01-01T00:00:00Z";
    let wire = json!({
        "id": id,
        "job_id": id,
        "candidate": {"id": id, "full_name": null, "email": null, "anonymized": true},
        "stage_id": id,
        "stage_entered_at": timestamp,
        "revision": 0,
        "created_at": timestamp,
        "scorecards": {"requested": 1, "submitted": 0},
        "fit": {"status": "not_scored", "score": null, "score_100": null, "tier": null,
            "reason": "no_consent"},
        "unconfirmed": false,
        "confirmed_after_move": false,
        "authenticity_warning": true,
        "source": "staff",
        "resume_document_id": null,
        "intake": null,
        "distance": null,
        "masked_fields": [],
        "automation_runs": [{ "id": id, "transition_id": id, "automation_id": id, "type": "send_candidate_email",
            "status": "skipped", "outcome_code": "candidate_erased", "completed_at": timestamp }],
        "history": [{
            "id": id, "from_stage_id": null, "to_stage_id": id,
            "moved_by": {"kind": "api_key", "id": id}, "moved_at": timestamp, "bulk_move_id": null,
        }]
    });
    let application: PipelineApplication = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(serde_json::to_value(application).unwrap(), wire);

    let doc: Value = serde_json::from_str(&openapi::to_json()).unwrap();
    let schemas = &doc["components"]["schemas"];
    assert_eq!(
        schemas["PipelineApplication"]["allOf"][0]["$ref"],
        "#/components/schemas/PipelineApplicationCard"
    );
    let candidate = &schemas["PipelineCandidate"];
    assert!(
        candidate["required"]
            .as_array()
            .unwrap()
            .contains(&json!("email"))
    );
    assert_eq!(
        candidate["properties"]["email"]["type"],
        json!(["string", "null"])
    );
    assert_eq!(
        schemas["PipelineTransition"]["properties"]["from_stage_id"]["type"],
        json!(["string", "null"])
    );
}
