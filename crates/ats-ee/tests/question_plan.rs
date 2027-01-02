#![cfg(feature = "enterprise")]

use ats_core::ai::gateway::CONTROL_CHARACTER;
use ats_core::ai::provider::ProviderRequest;
use ats_core::ai::{EndpointSource, FakeProvider, LlmProvider, ProviderConfig, ProviderKind};
use ats_ee::interviewer::question_plan::{
    Anchor, MAX_QUESTION_CHARS, MAX_QUESTIONS, MAX_SKILL_NAME_CHARS, PURPOSE, PlannedQuestion,
    QuestionPlan, QuestionPlanOutput, output_schema,
};
use serde_json::{Value, json};
use uuid::Uuid;

const CRITERION: Uuid = Uuid::from_u128(1);

#[tokio::test]
async fn fake_proposals_become_an_ordered_plan_with_server_ids() {
    let fake = FakeProvider::non_recording();
    fake.respond_for(
        "interviews.question_plan",
        json!({"questions": [
            {"text": "What changed in that role?", "criterion_id": CRITERION,
             "anchor": {"kind": "position", "index": 0}},
            {"text": "When did you use Rust?", "criterion_id": CRITERION,
             "anchor": {"kind": "skill", "name": "Rust"}},
            {"text": "How did you resolve a conflict?", "criterion_id": CRITERION,
             "anchor": {"kind": "criterion"}}
        ]}),
    );
    let config = ProviderConfig {
        provider: ProviderKind::Fake,
        endpoint_source: EndpointSource::Operator,
        model: "fixture".into(),
        api_key: Default::default(),
        base_url: None,
        embedding_model: None,
        account_generation: None,
    };
    let schema = output_schema();
    let request = ProviderRequest {
        purpose: PURPOSE,
        model: config.model.clone(),
        instructions: String::new(),
        content: String::new(),
        image: None,
        schema: schema.value().clone(),
        max_output_tokens: 512,
    };
    let response = fake.complete(&config, &request).await.unwrap();
    let value: Value = serde_json::from_str(&response.output).unwrap();
    assert!(schema.is_valid(&value));
    let output: QuestionPlanOutput = serde_json::from_value(value).unwrap();
    let plan: QuestionPlan = output
        .questions
        .into_iter()
        .map(|question| {
            PlannedQuestion::new(question.text, Some(question.criterion_id), question.anchor)
        })
        .collect();

    let stored = serde_json::to_value(&plan).unwrap();
    assert_eq!(
        stored,
        json!([
            {"question_id": plan[0].question_id, "text": "What changed in that role?",
             "criterion_id": CRITERION, "anchor": {"kind": "position", "index": 0}},
            {"question_id": plan[1].question_id, "text": "When did you use Rust?",
             "criterion_id": CRITERION, "anchor": {"kind": "skill", "name": "Rust"}},
            {"question_id": plan[2].question_id, "text": "How did you resolve a conflict?",
             "criterion_id": CRITERION, "anchor": {"kind": "criterion"}},
        ])
    );
    for (index, question) in plan.iter().enumerate() {
        assert_eq!(question.question_id.get_version_num(), 4);
        assert!(
            plan[..index]
                .iter()
                .all(|other| other.question_id != question.question_id)
        );
    }
    assert!(serde_json::from_value::<QuestionPlan>(stored).unwrap() == plan);
    assert!(fake.requests().is_empty());
}

#[test]
fn general_star_fallback_round_trips_without_job_criteria() {
    let plan = vec![PlannedQuestion::new(
        "What did you achieve?".into(),
        None,
        Anchor::Criterion {},
    )];
    let stored = serde_json::to_value(&plan).unwrap();
    assert_eq!(
        stored,
        json!([{
            "question_id": plan[0].question_id,
            "text": "What did you achieve?",
            "criterion_id": null,
            "anchor": {"kind": "criterion"}
        }])
    );
    assert!(serde_json::from_value::<QuestionPlan>(stored).unwrap() == plan);
}

#[test]
fn provider_cannot_choose_the_question_id_or_add_delivery_traits() {
    let schema = output_schema();
    let valid = json!({"questions": [{
        "text": "What was the result?",
        "criterion_id": CRITERION,
        "anchor": {"kind": "criterion"}
    }]});
    assert!(schema.is_valid(&valid));
    let mut supplied_id = valid.clone();
    supplied_id["questions"][0]["question_id"] = json!(Uuid::new_v4());
    assert_rejected(&schema, supplied_id);

    for trait_name in [
        "tone",
        "emotion",
        "sentiment",
        "confidence",
        "fluency",
        "pace",
        "accent",
        "pronunciation",
        "appearance",
        "gaze",
    ] {
        let mut with_trait = valid.clone();
        with_trait["questions"][0][trait_name] = json!("private-canary");
        assert_rejected(&schema, with_trait);
    }
    let mut extra = valid.clone();
    extra["private-canary"] = json!(true);
    assert_rejected(&schema, extra);

    let mut extra = valid.clone();
    extra["questions"][0]["private-canary"] = json!(true);
    assert_rejected(&schema, extra);

    for anchor in [
        json!({"kind": "resume"}),
        json!({"kind": "position"}),
        json!({"kind": "skill"}),
        json!({"kind": "position", "index": -1}),
        json!({"kind": "position", "index": 0, "name": "private-canary"}),
        json!({"kind": "skill", "name": "Rust", "accent": "private-canary"}),
        json!({"kind": "criterion", "index": 0}),
    ] {
        let mut invalid = valid.clone();
        invalid["questions"][0]["anchor"] = anchor;
        assert_rejected(&schema, invalid);
    }
    for id in [json!("private-canary"), Value::Null, json!(42)] {
        let mut invalid = valid.clone();
        invalid["questions"][0]["criterion_id"] = id;
        assert_rejected(&schema, invalid);
    }
}

fn assert_rejected(schema: &ats_core::ai::JsonSchema, value: Value) {
    let violations = schema.violations(&value);
    assert!(!violations.is_empty());
    assert!(
        violations
            .iter()
            .all(|note| !note.contains("private-canary"))
    );
    assert!(serde_json::from_value::<QuestionPlanOutput>(value).is_err());
}

fn proposal(text: &str, skill: &str) -> Value {
    json!({
        "text": text,
        "criterion_id": CRITERION,
        "anchor": {"kind": "skill", "name": skill}
    })
}

/// The schema refuses the answer, and the repair notes do not repeat it.
fn assert_out_of_bounds(schema: &ats_core::ai::JsonSchema, value: &Value) {
    let violations = schema.violations(value);
    assert!(!violations.is_empty());
    assert!(
        violations
            .iter()
            .all(|note| !note.contains("private-canary"))
    );
}

fn decoding_error(text: &str, name: &str) -> String {
    let answer = json!({"questions": [proposal(text, name)]});
    serde_json::from_value::<QuestionPlanOutput>(answer)
        .err()
        .expect("the decoding refuses the answer")
        .to_string()
}

#[test]
fn provider_text_and_skill_names_are_bounded() {
    assert_eq!(MAX_QUESTION_CHARS, 300);
    assert_eq!(MAX_SKILL_NAME_CHARS, 120);
    let schema = output_schema();
    let too_long = |max: usize| {
        format!(
            "private-canary{}",
            "é".repeat(max - "private-canary".len() + 1)
        )
    };
    for text in [String::new(), too_long(MAX_QUESTION_CHARS)] {
        assert_out_of_bounds(&schema, &json!({"questions": [proposal(&text, "Rust")]}));
    }
    for name in [String::new(), too_long(MAX_SKILL_NAME_CHARS)] {
        assert_out_of_bounds(&schema, &json!({"questions": [proposal("Why?", &name)]}));
    }
    for (text, name) in [
        (
            "é".repeat(MAX_QUESTION_CHARS),
            "é".repeat(MAX_SKILL_NAME_CHARS),
        ),
        ("é".into(), "C".into()),
        (" Why Rust? ".into(), "Machine learning".into()),
    ] {
        let answer = json!({"questions": [proposal(&text, &name)]});
        assert!(schema.is_valid(&answer));
        assert!(serde_json::from_value::<QuestionPlanOutput>(answer).is_ok());
    }
}

#[test]
fn decoding_refuses_blank_texts_and_skill_names() {
    for blank in [" ", "\u{a0}\u{3000}"] {
        for error in [decoding_error(blank, "Rust"), decoding_error("Why?", blank)] {
            assert_eq!(error, "a blank text");
        }
    }
}

#[test]
fn decoding_names_the_control_character_rule_without_the_text() {
    for control in ["\0", "\nsecond line", "\u{85}"] {
        let bad = format!("private-canary{control}");
        for error in [decoding_error(&bad, "Rust"), decoding_error("Why?", &bad)] {
            assert_eq!(error, CONTROL_CHARACTER);
        }
    }
}

#[test]
fn no_provider_text_carries_a_pattern() {
    let schema = output_schema();
    let question = &schema.value()["properties"]["questions"]["items"]["properties"];
    assert!(question["text"].get("pattern").is_none());
    assert!(
        question["anchor"]["anyOf"][1]["properties"]["name"]
            .get("pattern")
            .is_none()
    );
}

#[test]
fn provider_cannot_propose_more_than_the_highest_question_count() {
    assert_eq!(MAX_QUESTIONS, 8);
    let schema = output_schema();
    let plan = |count| json!({"questions": vec![proposal("private-canary", "Rust"); count]});
    assert!(schema.is_valid(&plan(0)));
    assert!(schema.is_valid(&plan(MAX_QUESTIONS)));
    assert_out_of_bounds(&schema, &plan(MAX_QUESTIONS + 1));
}

#[test]
fn stored_plan_rejects_malformed_ids() {
    let valid = json!([{
        "question_id": Uuid::new_v4(),
        "text": "What was the result?",
        "criterion_id": CRITERION,
        "anchor": {"kind": "criterion"}
    }]);
    for field in ["question_id", "criterion_id"] {
        let mut invalid = valid.clone();
        invalid[0][field] = json!("invalid");
        assert!(serde_json::from_value::<QuestionPlan>(invalid).is_err());
    }
}

proptest::proptest! {
    #[test]
    fn arbitrary_position_questions_keep_their_ids_and_anchors(
        index in proptest::prelude::any::<u32>(),
        text in ".{0,128}",
        criterion in proptest::prelude::any::<u128>(),
    ) {
        let question = PlannedQuestion::new(text, Some(Uuid::from_u128(criterion)), Anchor::Position {index});
        let plan = vec![question];
        let stored = serde_json::to_value(&plan).unwrap();
        let restored: QuestionPlan = serde_json::from_value(stored).unwrap();
        proptest::prop_assert!(restored == plan);
    }
}
