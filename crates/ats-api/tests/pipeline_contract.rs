//! Pipeline wire-level fixtures and validation against the published schema.

use ats_api::openapi;
use ats_api::pipeline_contract::{
    PipelineApplication, PipelineAutomationRun, StageEntryAutomation, StageEntryAutomationInput,
    UpdatePipelineStage,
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
        json!({"type": "send_assessment", "template_id": Uuid::nil()}),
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
    let principal = &schemas["PipelinePrincipal"];
    assert!(
        principal["required"]
            .as_array()
            .unwrap()
            .contains(&json!("id"))
    );
    assert_eq!(
        principal["properties"]["id"]["type"],
        json!(["string", "null"])
    );
    let kinds = schemas["PipelinePrincipalKind"]["enum"].as_array().unwrap();
    for kind in ["user", "candidate", "api_key", "assessment", "automated"] {
        assert!(kinds.contains(&json!(kind)));
    }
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

#[test]
fn automated_history_is_identical_without_unit_assessment_access() {
    use ats_api::pipeline_contract::PipelinePrincipal;
    use ats_core::auth::{
        OrgRole,
        permissions::{BusinessUnitRole, Permissions},
    };
    use ats_core::ids::BusinessUnitId;

    let unit = BusinessUnitId::new();
    let other = BusinessUnitId::new();
    let submission = Uuid::new_v4();
    let key = Uuid::new_v4();
    let principals = [
        json!({"kind":"assessment","id":submission}),
        json!({"kind":"api_key","id":key}),
    ];
    for (role, grant) in [
        (BusinessUnitRole::Interviewer, unit),
        (BusinessUnitRole::ClientReviewer, unit),
        (BusinessUnitRole::Recruiter, other),
        (BusinessUnitRole::Recruiter, unit),
    ] {
        let permissions = Permissions::for_user(OrgRole::Member, &[(grant, role)].into());
        let projected = principals.clone().map(|raw| {
            let principal: PipelinePrincipal = serde_json::from_value(raw).unwrap();
            serde_json::to_vec(&principal.for_reader(&permissions, unit)).unwrap()
        });
        if role == BusinessUnitRole::Recruiter && grant == unit {
            for (bytes, expected) in projected.iter().zip(&principals) {
                assert_eq!(&serde_json::from_slice::<Value>(bytes).unwrap(), expected);
            }
        } else {
            assert_eq!(projected[0], projected[1]);
            assert_eq!(projected[0], br#"{"kind":"automated","id":null}"#);
        }
    }
}

#[test]
fn assessment_stage_patch_and_read_contracts_preserve_automation_identity() {
    let schemas: Value = serde_json::from_str(&openapi::to_json()).unwrap();
    let schemas = &schemas["components"]["schemas"];
    let input = JsonSchema::new(schemas["StageEntryAutomationInput"].clone()).unwrap();
    let output = JsonSchema::new(schemas["StageEntryAutomation"].clone()).unwrap();
    let id = Uuid::new_v4();
    for mut automation in [
        json!({"type":"send_assessment", "template_id":id}),
        json!({"type":"send_assessment", "template_id":id, "passing_score":0,
            "advance_to_stage_id":Uuid::new_v4(), "expires_in_days":30}),
    ] {
        assert!(input.is_valid(&automation));
        assert!(!output.is_valid(&automation));
        automation["id"] = json!(Uuid::new_v4());
        assert!(input.is_valid(&automation));
        assert!(output.is_valid(&automation));
        let wire =
            json!({"entry_automations":[automation], "expected_entry_automations":[automation]});
        let patch: UpdatePipelineStage = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(serde_json::to_value(patch).unwrap(), wire);
    }
    for mut automation in [
        json!({"type":"notify_users", "user_ids":[id]}),
        json!({"type":"send_candidate_email", "subject":"Hello", "body":"Example"}),
    ] {
        automation["id"] = json!(id);
        let stored: StageEntryAutomation = serde_json::from_value(automation.clone()).unwrap();
        assert_eq!(serde_json::to_value(stored).unwrap(), automation);
    }
    for outcome in [
        "already_sent",
        "template_archived",
        "compliance_blocked",
        "result_voided",
    ] {
        let wire = json!({"id":id, "transition_id":id, "automation_id":id, "type":"send_assessment",
            "status":"skipped", "outcome_code":outcome, "completed_at":"2026-01-01T00:00:00Z"});
        let run: PipelineAutomationRun = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(serde_json::to_value(run).unwrap(), wire);
    }
}

#[test]
fn assessment_stage_storage_defaults_expiry_and_preserves_optional_progression() {
    use ats_core::pipeline::stages::Automation;
    let wire = json!({"type":"send_assessment", "id":Uuid::new_v4(), "template_id":Uuid::new_v4()});
    let saved: Automation = serde_json::from_value(wire.clone()).unwrap();
    let mut expected = wire;
    expected["expires_in_days"] = json!(7);
    assert_eq!(serde_json::to_value(&saved).unwrap(), expected);
    let response = StageEntryAutomation::from(saved);
    assert_eq!(serde_json::to_value(&response).unwrap(), expected);
    let stored = Automation::from(response);
    assert_eq!(serde_json::to_value(stored).unwrap(), expected);
}

proptest::proptest! {
    #[test]
    fn assessment_stage_round_trip_preserves_progression_and_effective_expiry(
        score in proptest::option::of(0..=100_i64),
        expiry in proptest::option::of(1..=30_i64),
    ) {
        use ats_core::pipeline::stages::Automation;
        let mut wire = json!({"type":"send_assessment","id":Uuid::new_v4(),"template_id":Uuid::new_v4()});
        if let Some(score) = score {
            wire["passing_score"] = json!(score);
            wire["advance_to_stage_id"] = json!(Uuid::new_v4());
        }
        if let Some(days) = expiry {
            wire["expires_in_days"] = json!(days);
        }
        let response: StageEntryAutomation = serde_json::from_value(wire.clone()).unwrap();
        let saved = Automation::from(response);
        wire["expires_in_days"] = json!(expiry.unwrap_or(7));
        proptest::prop_assert_eq!(serde_json::to_value(StageEntryAutomation::from(saved)).unwrap(), wire);
    }
}
