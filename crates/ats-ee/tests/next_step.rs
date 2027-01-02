#![cfg(feature = "enterprise")]

use ats_core::ai::provider::ProviderRequest;
use ats_core::ai::{EndpointSource, FakeProvider, LlmProvider, ProviderConfig, ProviderKind};
use ats_core::country_packs::{
    CountryCode, CountryPackRegistry, FieldKind, NoticeLocale, follow_up_questions,
};
use ats_core::jobs::{JobLanguage, guardrail::JobGuardrail};
use ats_ee::interviewer::next_step::{
    NextStepOutput, PURPOSE, StarElement, fixed_follow_up, instructions, output_schema,
    register_fixtures, select,
};
use serde_json::{Value, json};

const CANARY: &str = "private-canary";
const ELEMENTS: [(StarElement, &str); 4] = [
    (StarElement::Situation, "situation"),
    (StarElement::Task, "task"),
    (StarElement::Action, "action"),
    (StarElement::Result, "result"),
];

fn output(element: &str) -> Value {
    json!({"follow_up": element})
}

fn parsed(element: &str) -> NextStepOutput {
    serde_json::from_value(output(element)).unwrap()
}

fn assert_rejected(value: &Value) {
    let violations = output_schema().violations(value);
    assert!(!violations.is_empty(), "{value}");
    assert!(violations.iter().all(|note| !note.contains(CANARY)));
}

#[test]
fn the_schema_accepts_no_follow_up_and_each_element() {
    assert_eq!(PURPOSE, "interviews.next_step");
    let schema = output_schema();
    let none = json!({"follow_up": null});
    assert!(schema.is_valid(&none));
    assert!(
        serde_json::from_value::<NextStepOutput>(none)
            .unwrap()
            .follow_up
            .is_none()
    );
    for (element, name) in ELEMENTS {
        let value = output(name);
        assert!(schema.is_valid(&value));
        let parsed: NextStepOutput = serde_json::from_value(value).unwrap();
        assert_eq!(parsed.follow_up, Some(element));
    }
}

#[test]
fn the_schema_and_the_type_are_closed() {
    let mut invalid = vec![
        json!({}),
        json!({"follow_up": {}}),
        json!({"follow_up": null, "private-canary": true}),
        output("private-canary"),
        output(""),
        output("Result"),
    ];
    for extra in [
        "private-canary",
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
        let mut value = output("task");
        value[extra] = json!(CANARY);
        invalid.push(value);
    }
    for value in invalid {
        assert_rejected(&value);
        assert!(serde_json::from_value::<NextStepOutput>(value).is_err());
    }
}

/// A question written by the model is refused in either language, whatever the room's.
#[test]
fn the_schema_and_the_type_refuse_any_text_from_the_model() {
    for question in [
        "Are you pregnant?",
        "Você está grávida?",
        "What did you do?",
    ] {
        for value in [
            output(question),
            json!({"follow_up": {"element": "result", "text": question}}),
        ] {
            assert_rejected(&value);
            assert!(serde_json::from_value::<NextStepOutput>(value).is_err());
        }
    }
}

#[test]
fn each_element_selects_its_own_fixed_question_in_each_locale() {
    let table = [
        (
            NoticeLocale::EnUs,
            [
                "What was the situation when this happened?",
                "What task were you responsible for?",
                "What did you do yourself?",
                "What was the result?",
            ],
        ),
        (
            NoticeLocale::PtBr,
            [
                "Qual era a situação quando isso aconteceu?",
                "Qual era a tarefa sob a sua responsabilidade?",
                "O que você fez pessoalmente?",
                "Qual foi o resultado?",
            ],
        ),
    ];
    for (locale, questions) in table {
        for ((element, name), question) in ELEMENTS.into_iter().zip(questions) {
            assert_eq!(fixed_follow_up(element, locale), question);
            assert_eq!(select(&parsed(name), locale), Some(question));
        }
        let none: NextStepOutput = serde_json::from_value(json!({"follow_up": null})).unwrap();
        assert!(select(&none, locale).is_none());
    }
}

#[test]
fn every_fixed_follow_up_passes_every_pack_and_the_schema() {
    let countries: Vec<CountryCode> = CountryCode::all().collect();
    assert!(CountryPackRegistry::packs().iter().all(|pack| {
        countries
            .iter()
            .any(|&c| CountryPackRegistry::for_country(c).id() == pack.id())
    }));
    for locale in NoticeLocale::ALL {
        assert_eq!(follow_up_questions(locale).lines().count(), ELEMENTS.len());
        let language = JobLanguage::parse(locale.as_str()).unwrap();
        for (element, _) in ELEMENTS {
            let text = fixed_follow_up(element, locale);
            for &code in &countries {
                let findings =
                    JobGuardrail::check_text(text, code, FieldKind::KnockoutQuestion, language);
                assert!(findings.is_empty(), "{text}: {findings:?}");
            }
        }
    }
}

#[tokio::test]
async fn the_fake_always_asks_the_same_valid_follow_up() {
    let fake = FakeProvider::non_recording();
    register_fixtures(&fake);
    let config = ProviderConfig {
        provider: ProviderKind::Fake,
        endpoint_source: EndpointSource::Operator,
        model: "fixture".into(),
        api_key: Default::default(),
        base_url: None,
        embedding_model: None,
        account_generation: None,
    };
    for locale in NoticeLocale::ALL {
        let schema = output_schema();
        let request = ProviderRequest {
            purpose: PURPOSE,
            model: config.model.clone(),
            instructions: instructions(locale),
            content: CANARY.into(),
            image: None,
            schema: schema.value().clone(),
            max_output_tokens: 512,
        };
        let first = fake.complete(&config, &request).await.unwrap().output;
        let second = fake.complete(&config, &request).await.unwrap().output;
        assert_eq!(first, second);
        let value: Value = serde_json::from_str(&first).unwrap();
        assert!(schema.is_valid(&value));
        let parsed: NextStepOutput = serde_json::from_value(value).unwrap();
        assert_eq!(
            select(&parsed, locale),
            Some(fixed_follow_up(StarElement::Result, locale))
        );
    }
}

#[test]
fn instructions_are_fixed_text_per_locale() {
    for locale in NoticeLocale::ALL {
        let text = instructions(locale);
        assert!(text.contains(&format!("Output language: {}", locale.as_str())));
    }
}
