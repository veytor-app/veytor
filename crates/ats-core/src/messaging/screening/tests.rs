use super::*;
use crate::country_packs::CountryCode;

fn question(text: &str) -> QuestionInput {
    QuestionInput {
        id: None,
        text: text.to_owned(),
        criteria: vec![CriterionInput {
            id: None,
            text: "Names a concrete project".to_owned(),
        }],
        follow_up: None,
    }
}

fn pointers(issues: &[JobIssue]) -> Vec<&str> {
    issues.iter().map(|i| i.pointer.as_str()).collect()
}

fn valid(questions: Vec<QuestionInput>) -> Vec<ScreeningQuestion> {
    validate(questions).unwrap()
}

fn us() -> CountryCode {
    CountryCode::parse("US").unwrap()
}

fn br() -> CountryCode {
    CountryCode::parse("BR").unwrap()
}

fn rule_ids(findings: &[Finding]) -> Vec<(&'static str, String)> {
    findings
        .iter()
        .map(|f| (f.rule_id, f.pointer.clone()))
        .collect()
}

#[test]
fn ids_are_assigned_when_missing_and_kept_when_given() {
    let id = Uuid::new_v4();
    let mut first = question("Tell us about a project you led.");
    first.id = Some(id);
    let set = valid(vec![first, question("What drew you to this role?")]);
    assert_eq!(set[0].id, id);
    assert_ne!(set[1].id, id);
    assert_ne!(set[1].criteria[0].id, set[0].criteria[0].id);
}

#[test]
fn counts_and_lengths_have_limits() {
    assert_eq!(pointers(&validate(vec![]).unwrap_err()), ["/questions"]);
    let eleven = (0..11)
        .map(|i| question(&format!("Question {i}?")))
        .collect();
    assert_eq!(pointers(&validate(eleven).unwrap_err()), ["/questions"]);
    assert!(validate((0..10).map(|i| question(&format!("Q{i}?"))).collect()).is_ok());

    assert!(validate(vec![question(&"q".repeat(500))]).is_ok());
    for bad in ["", "   ", &"q".repeat(501), "a\u{0}b"] {
        let issues = validate(vec![question(bad)]).unwrap_err();
        assert_eq!(pointers(&issues), ["/questions/0/text"], "{bad:?}");
    }

    let mut none = question("Why us?");
    none.criteria.clear();
    assert_eq!(
        pointers(&validate(vec![none]).unwrap_err()),
        ["/questions/0/criteria"]
    );
    let mut six = question("Why us?");
    six.criteria = (0..6)
        .map(|i| CriterionInput {
            id: None,
            text: format!("c{i}"),
        })
        .collect();
    assert_eq!(
        pointers(&validate(vec![six]).unwrap_err()),
        ["/questions/0/criteria"]
    );
    let mut long = question("Why us?");
    long.criteria[0].text = "c".repeat(201);
    assert_eq!(
        pointers(&validate(vec![long]).unwrap_err()),
        ["/questions/0/criteria/0/text"]
    );
}

#[test]
fn a_follow_up_is_absent_or_one_to_300_characters() {
    let mut q = question("Why us?");
    q.follow_up = Some("   ".to_owned());
    assert_eq!(valid(vec![q]).remove(0).follow_up, None);
    let mut q = question("Why us?");
    q.follow_up = Some(" Could you say more? ".to_owned());
    assert_eq!(
        valid(vec![q]).remove(0).follow_up.as_deref(),
        Some("Could you say more?")
    );
    let mut q = question("Why us?");
    q.follow_up = Some("f".repeat(301));
    assert_eq!(
        pointers(&validate(vec![q]).unwrap_err()),
        ["/questions/0/follow_up"]
    );
}

#[test]
fn duplicate_ids_are_refused() {
    let id = Uuid::new_v4();
    let mut a = question("A?");
    let mut b = question("B?");
    a.id = Some(id);
    b.id = Some(id);
    assert_eq!(
        pointers(&validate(vec![a, b]).unwrap_err()),
        ["/questions/1/id"]
    );
    let mut q = question("A?");
    q.criteria = vec![
        CriterionInput {
            id: Some(id),
            text: "x".into(),
        },
        CriterionInput {
            id: Some(id),
            text: "y".into(),
        },
    ];
    assert_eq!(
        pointers(&validate(vec![q]).unwrap_err()),
        ["/questions/0/criteria/1/id"]
    );
}

#[test]
fn no_issue_and_no_debug_output_echoes_a_text() {
    let mut q = question("CANARY-question\u{0}");
    q.criteria[0].text = "CANARY-criterion".to_owned();
    q.follow_up = Some("CANARY-follow-up".to_owned());
    let issues = validate(vec![q]).unwrap_err();
    assert!(!format!("{issues:?}").contains("CANARY"));
    let ok = valid(vec![question("CANARY-ok?")]);
    assert!(!format!("{ok:?}").contains("CANARY"));
}

#[test]
fn a_question_about_pregnancy_is_refused_in_both_languages() {
    let pregnancy_pt = include_str!("../../country_packs/generic/job_vectors.pt-BR.tsv")
        .lines()
        .find_map(|line| {
            let mut fields = line.split('\t');
            (fields.next() == Some("generic.knockout.pregnancy")).then(|| fields.next().unwrap())
        })
        .expect("Portuguese pregnancy vector");
    for (language, country, text) in [
        (JobLanguage::EnUs, us(), "Are you pregnant?"),
        (JobLanguage::PtBr, br(), pregnancy_pt),
        (
            JobLanguage::EnUs,
            br(),
            "Are you planning to become pregnant in the next year?",
        ),
    ] {
        let set = valid(vec![question(text)]);
        let findings = check(&set, language, country);
        assert!(blocks(&findings), "{text}");
        assert_eq!(findings[0].pointer, "/questions/0/text", "{text}");
        assert!(findings[0].rule_id.contains("pregnan"), "{text}");
    }
}

#[test]
fn a_criterion_that_rewards_a_protected_characteristic_is_refused_at_its_pointer() {
    let mut q = question("Tell us about your last role.");
    q.criteria = vec![
        CriterionInput {
            id: None,
            text: "Mentions a team".to_owned(),
        },
        CriterionInput {
            id: None,
            text: "Men preferred".to_owned(),
        },
    ];
    let findings = check(&valid(vec![q]), JobLanguage::EnUs, us());
    assert!(blocks(&findings));
    assert_eq!(
        rule_ids(&findings),
        [(
            "generic.sex.preference",
            "/questions/0/criteria/1/text".to_owned()
        )]
    );
}

#[test]
fn a_follow_up_is_checked_too() {
    let mut q = question("Tell us about your last role.");
    q.follow_up = Some("Are you pregnant?".to_owned());
    let findings = check(&valid(vec![q]), JobLanguage::EnUs, us());
    assert!(blocks(&findings));
    assert_eq!(findings[0].pointer, "/questions/0/follow_up");
}

#[test]
fn a_clean_set_has_no_findings_and_a_warning_does_not_block() {
    let clean = valid(vec![question("Tell us about a project you led.")]);
    assert!(check(&clean, JobLanguage::EnUs, us()).is_empty());
    let mut q = question("Tell us about a project you led.");
    q.criteria[0].text = "A digital native".to_owned();
    let findings = check(&valid(vec![q]), JobLanguage::EnUs, us());
    assert!(!findings.is_empty());
    assert!(!blocks(&findings));
    assert_eq!(findings[0].pointer, "/questions/0/criteria/0/text");
}

#[test]
fn the_stored_form_rejects_unknown_members_and_defaults_the_follow_up() {
    let id = Uuid::new_v4();
    let json = format!(r#"[{{"id":"{id}","text":"Q","criteria":[{{"id":"{id}","text":"C"}}]}}]"#);
    let parsed: Vec<ScreeningQuestion> = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed[0].follow_up, None);
    let extra = json.replace("\"text\":\"Q\"", "\"text\":\"Q\",\"x\":1");
    assert!(serde_json::from_str::<Vec<ScreeningQuestion>>(&extra).is_err());
}

mod properties {
    use proptest::prelude::*;

    use super::*;

    proptest! {
        /// A set that validates has 1 to 10 questions with 1 to 5 criteria each, every text
        /// trimmed and within its limit, and every ID unique; the guardrail's pointers always
        /// name a text of the set.
        #[test]
        fn a_valid_set_is_within_its_limits_and_findings_point_into_it(
            texts in prop::collection::vec(".{0,80}", 0..12),
            criteria in prop::collection::vec(".{0,40}", 0..7),
            follow_up in prop::option::of(".{0,60}"),
        ) {
            let questions: Vec<QuestionInput> = texts
                .iter()
                .map(|text| QuestionInput {
                    id: None,
                    text: text.clone(),
                    criteria: criteria
                        .iter()
                        .map(|c| CriterionInput { id: None, text: c.clone() })
                        .collect(),
                    follow_up: follow_up.clone(),
                })
                .collect();
            if let Ok(set) = validate(questions) {
                prop_assert!((1..=10).contains(&set.len()));
                let ids: BTreeSet<_> = set.iter().map(|q| q.id).collect();
                prop_assert_eq!(ids.len(), set.len());
                for question in &set {
                    prop_assert_eq!(question.text.as_str(), question.text.trim());
                    prop_assert!((1..=MAX_QUESTION_CHARS).contains(&question.text.chars().count()));
                    prop_assert!((1..=5).contains(&question.criteria.len()));
                    prop_assert!(question.follow_up.as_deref().is_none_or(|f| !f.is_empty() && f.chars().count() <= MAX_FOLLOW_UP_CHARS));
                }
                for language in [JobLanguage::EnUs, JobLanguage::PtBr] {
                    for finding in check(&set, language, CountryCode::parse("US").unwrap()) {
                        let parts: Vec<&str> = finding.pointer.split('/').collect();
                        prop_assert_eq!(parts[1], "questions");
                        let index: usize = parts[2].parse().unwrap();
                        prop_assert!(index < set.len());
                        prop_assert!(matches!(parts.get(3..), Some(["text"]) | Some(["follow_up"]) | Some(["criteria", _, "text"])));
                    }
                }
            }
        }
    }
}
