#![cfg(feature = "enterprise")]

use ats_core::ai::gateway::CONTROL_CHARACTER;
use ats_core::ai::provider::ProviderRequest;
use ats_core::ai::{EndpointSource, FakeProvider, LlmProvider, ProviderConfig, ProviderKind};
use ats_core::country_packs::{
    CountryCode, CountryPackRegistry, FieldKind, NoticeLocale, follow_up_questions,
};
use ats_core::jobs::{JobLanguage, guardrail::JobGuardrail};
use ats_ee::interviewer::next_step::{
    FollowUp, MAX_FOLLOW_UP_CHARS, NextStepOutput, PURPOSE, StarElement, fixed_follow_up,
    instructions, output_schema, register_fixtures, select,
};
use serde_json::{Value, json};

const CANARY: &str = "private-canary";
const ELEMENTS: [(StarElement, &str); 4] = [
    (StarElement::Situation, "situation"),
    (StarElement::Task, "task"),
    (StarElement::Action, "action"),
    (StarElement::Result, "result"),
];

fn country(code: &str) -> CountryCode {
    CountryCode::parse(code).expect(code)
}

fn output(element: &str, text: &str) -> Value {
    json!({"follow_up": {"element": element, "text": text}})
}

fn parsed(element: &str, text: &str) -> NextStepOutput {
    serde_json::from_value(output(element, text)).unwrap()
}

fn assert_rejected(value: &Value) {
    let violations = output_schema().violations(value);
    assert!(!violations.is_empty(), "{value}");
    assert!(violations.iter().all(|note| !note.contains(CANARY)));
}

#[test]
fn the_schema_accepts_no_follow_up_and_each_element() {
    assert_eq!(PURPOSE, "interviews.next_step");
    assert_eq!(MAX_FOLLOW_UP_CHARS, 300);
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
        let value = output(name, "What did you do?");
        assert!(schema.is_valid(&value));
        let follow_up = serde_json::from_value::<NextStepOutput>(value)
            .unwrap()
            .follow_up
            .unwrap();
        assert!(follow_up.element == element);
    }
    assert!(schema.is_valid(&output("task", &"é".repeat(MAX_FOLLOW_UP_CHARS))));
}

#[test]
fn the_schema_and_the_type_are_closed() {
    let mut invalid = vec![
        json!({}),
        json!({"follow_up": {}}),
        json!({"follow_up": {"element": "task"}}),
        json!({"follow_up": {"text": CANARY}}),
        json!({"follow_up": null, "private-canary": true}),
        output("private-canary", "Why?"),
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
        let mut outer = output("task", "Why?");
        outer[extra] = json!(CANARY);
        invalid.push(outer);
        let mut inner = output("task", "Why?");
        inner["follow_up"][extra] = json!(CANARY);
        invalid.push(inner);
    }
    for value in invalid {
        assert_rejected(&value);
        assert!(serde_json::from_value::<NextStepOutput>(value).is_err());
    }
}

#[test]
fn the_schema_bounds_the_text() {
    for text in [
        String::new(),
        format!("{CANARY}{}", "é".repeat(MAX_FOLLOW_UP_CHARS)),
        "é".repeat(MAX_FOLLOW_UP_CHARS + 1),
    ] {
        assert_rejected(&output("task", &text));
    }
    let schema = output_schema();
    let text = &schema.value()["properties"]["follow_up"]["anyOf"][1]["properties"]["text"];
    assert!(text.get("pattern").is_none());
}

#[test]
fn decoding_refuses_a_blank_text_or_a_control_character() {
    let error = |text: &str| {
        serde_json::from_value::<NextStepOutput>(output("task", text))
            .expect_err("the decoding refuses the text")
            .to_string()
    };
    for blank in [" ", "\u{a0}\u{3000}"] {
        assert_eq!(error(blank), "a blank text");
    }
    for control in ["\0", "\nsecond line", "\u{85}"] {
        assert_eq!(error(&format!("{CANARY}{control}")), CONTROL_CHARACTER);
    }
}

#[test]
fn a_protected_question_becomes_the_fixed_follow_up_of_its_element() {
    for (locale, code, question) in [
        (NoticeLocale::PtBr, "BR", "Você está grávida?"),
        (NoticeLocale::EnUs, "US", "Are you pregnant?"),
    ] {
        for (element, name) in ELEMENTS {
            assert_eq!(
                select(&parsed(name, question), country(code), locale).as_deref(),
                Some(fixed_follow_up(element, locale)),
                "{question}"
            );
        }
    }
}

#[test]
fn an_allowed_follow_up_is_only_trimmed() {
    for locale in NoticeLocale::ALL {
        let text = "  What did  you change?  ";
        assert_eq!(
            select(&parsed("action", text), country("US"), locale).as_deref(),
            Some("What did  you change?")
        );
    }
    let none: NextStepOutput = serde_json::from_value(json!({"follow_up": null})).unwrap();
    assert!(select(&none, country("US"), NoticeLocale::EnUs).is_none());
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
        for (element, name) in ELEMENTS {
            let text = fixed_follow_up(element, locale);
            assert!(output_schema().is_valid(&output(name, text)), "{text}");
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
            select(&parsed, country("US"), locale).as_deref(),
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

#[test]
fn debug_output_never_holds_the_follow_up() {
    let value = parsed("task", CANARY);
    assert!(!format!("{value:?}").contains(CANARY));
    let follow_up: &FollowUp = value.follow_up.as_ref().unwrap();
    assert!(!format!("{follow_up:?}").contains(CANARY));
}

proptest::proptest! {
    #[test]
    fn any_schema_valid_text_yields_a_schema_valid_follow_up(
        text in "\\PC{1,300}",
        index in 0..ELEMENTS.len(),
    ) {
        let (_, name) = ELEMENTS[index];
        let value = output(name, &text);
        proptest::prop_assume!(output_schema().is_valid(&value));
        let parsed = serde_json::from_value::<NextStepOutput>(value);
        proptest::prop_assume!(parsed.is_ok());
        let parsed = parsed.unwrap();
        let selected = select(&parsed, country("US"), NoticeLocale::EnUs).unwrap();
        proptest::prop_assert!(output_schema().is_valid(&output(name, &selected)));
    }
}
