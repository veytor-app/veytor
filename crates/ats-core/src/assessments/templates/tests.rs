use super::*;

const PREGNANCY: &str = "generic.knockout.pregnancy";
const LANGUAGES: [(JobLanguage, &str); 2] = [
    (JobLanguage::EnUs, "Are you pregnant?"),
    (JobLanguage::PtBr, "Você está grávida?"),
];
const NEUTRAL: &str = "Which HTTP method is idempotent?";

/// One country of each pack: `generic`, `us`, `eu`, and `br`.
fn countries() -> [CountryCode; 4] {
    ["CA", "US", "DE", "BR"].map(|code| CountryCode::parse(code).expect("a country"))
}

fn option(label: &str, correct: bool) -> ChoiceInput {
    ChoiceInput {
        id: None,
        label: label.to_owned(),
        correct,
    }
}

fn scored(prompt: &str) -> QuestionInput {
    QuestionInput {
        id: None,
        kind: QuestionType::SingleChoice,
        prompt: prompt.to_owned(),
        options: vec![option("PUT", true), option("POST", false)],
        points: 1,
        disqualifying_option_ids: None,
    }
}

fn unscored(prompt: &str) -> QuestionInput {
    QuestionInput {
        id: None,
        kind: QuestionType::FreeText,
        prompt: prompt.to_owned(),
        options: Vec::new(),
        points: 0,
        disqualifying_option_ids: None,
    }
}

fn knockout(prompt: &str) -> QuestionInput {
    let no = Uuid::new_v4();
    QuestionInput {
        id: None,
        kind: QuestionType::SingleChoice,
        prompt: prompt.to_owned(),
        options: vec![
            option("Yes", false),
            ChoiceInput {
                id: Some(no),
                label: "No".to_owned(),
                correct: false,
            },
        ],
        points: 0,
        disqualifying_option_ids: Some(vec![no]),
    }
}

fn input(questions: Vec<QuestionInput>) -> TemplateInput {
    TemplateInput {
        title: "Screening".to_owned(),
        language: JobLanguage::EnUs,
        instructions: String::new(),
        time_limit_minutes: None,
        questions,
    }
}

fn questionnaire(questions: Vec<QuestionInput>) -> Content {
    validate(TemplateKind::Questionnaire, input(questions)).expect("a valid questionnaire")
}

fn refusals(kind: TemplateKind, input: TemplateInput) -> Vec<(String, &'static str)> {
    match validate(kind, input) {
        Ok(_) => Vec::new(),
        Err(issues) => issues
            .into_iter()
            .map(|issue| (issue.pointer, issue.code))
            .collect(),
    }
}

/// Each finding of `rule` as `(pointer, start, end)`.
fn found(report: &ComplianceReport, rule: &str) -> Vec<(String, usize, usize)> {
    report
        .findings
        .iter()
        .filter(|finding| finding.rule_id == rule)
        .map(|finding| {
            let at = finding.text.as_ref().expect("a phrase finding");
            (finding.pointer.clone(), at.start, at.end)
        })
        .collect()
}

#[test]
fn each_question_rule_names_its_field() {
    use TemplateKind::{Questionnaire, Technical};
    let one = |question: QuestionInput| input(vec![question, scored(NEUTRAL)]);
    let edit = |change: fn(&mut QuestionInput)| {
        let mut question = scored(NEUTRAL);
        change(&mut question);
        one(question)
    };
    let edit_knockout = |change: fn(&mut QuestionInput)| {
        let mut question = knockout(NEUTRAL);
        change(&mut question);
        one(question)
    };
    let cases = [
        (
            edit(|q| q.options[1].correct = true),
            "/questions/0/options",
            "assessment.correct_count",
        ),
        (
            edit(|q| q.options[0].correct = false),
            "/questions/0/options",
            "assessment.correct_count",
        ),
        (
            edit(|q| {
                q.kind = QuestionType::MultipleChoice;
                q.options[0].correct = false;
            }),
            "/questions/0/options",
            "assessment.correct_count",
        ),
        (
            edit(|q| q.points = 0),
            "/questions/0/options",
            "assessment.unscored_correct",
        ),
        (
            edit(|q| q.points = 101),
            "/questions/0/points",
            "assessment.points_range",
        ),
        (
            edit(|q| q.options.truncate(1)),
            "/questions/0/options",
            "assessment.options_count",
        ),
        (
            edit(|q| {
                q.kind = QuestionType::FreeText;
                q.points = 0;
                q.options[0].correct = false;
            }),
            "/questions/0/options",
            "assessment.options_not_allowed",
        ),
        (
            edit(|q| {
                q.kind = QuestionType::FreeText;
                q.options.clear();
            }),
            "/questions/0/points",
            "assessment.scored_free_text",
        ),
        (
            edit(|q| q.prompt = "  ".into()),
            "/questions/0/prompt",
            "assessment.prompt_length",
        ),
        (
            edit(|q| q.options[0].label = "x".repeat(501)),
            "/questions/0/options/0/label",
            "assessment.option_label_length",
        ),
        (
            edit(|q| q.prompt = "a\u{0}b".into()),
            "/questions/0/prompt",
            "assessment.control_characters",
        ),
        (
            edit(|q| {
                let id = Some(Uuid::nil());
                q.options[0].id = id;
                q.options[1].id = id;
            }),
            "/questions/0/options/1/id",
            "assessment.duplicate_id",
        ),
        (
            edit_knockout(|q| q.disqualifying_option_ids = Some(Vec::new())),
            "/questions/0/knockout/disqualifying_option_ids",
            "assessment.knockout_options",
        ),
        (
            edit_knockout(|q| q.disqualifying_option_ids = Some(vec![Uuid::new_v4()])),
            "/questions/0/knockout/disqualifying_option_ids",
            "assessment.knockout_options",
        ),
        (
            edit_knockout(|q| q.points = 1),
            "/questions/0/points",
            "assessment.knockout_scored",
        ),
        (
            edit_knockout(|q| q.kind = QuestionType::MultipleChoice),
            "/questions/0/type",
            "assessment.knockout_type",
        ),
        (
            edit_knockout(|q| q.options[0].correct = true),
            "/questions/0/options",
            "assessment.knockout_correct",
        ),
    ];
    for (given, pointer, code) in cases {
        assert_eq!(
            refusals(Questionnaire, given),
            [(pointer.to_owned(), code)],
            "{code}"
        );
    }

    let mut technical = input(vec![knockout(NEUTRAL), scored(NEUTRAL)]);
    technical.time_limit_minutes = Some(30);
    assert_eq!(
        refusals(Technical, technical),
        [(
            "/questions/0/knockout".to_owned(),
            "assessment.knockout_not_allowed"
        )]
    );
    assert_eq!(
        refusals(Technical, input(vec![scored(NEUTRAL)])),
        [(
            "/time_limit_minutes".to_owned(),
            "assessment.time_limit_required"
        )]
    );
    let mut unscored_test = input(vec![unscored(NEUTRAL)]);
    unscored_test.time_limit_minutes = Some(240);
    assert_eq!(
        refusals(Technical, unscored_test),
        [(
            "/questions".to_owned(),
            "assessment.scored_question_required"
        )]
    );
    assert_eq!(
        refusals(Questionnaire, input(vec![unscored(NEUTRAL)])),
        [(
            "/questions".to_owned(),
            "assessment.scored_or_knockout_required"
        )]
    );
}

#[test]
fn the_template_rules_name_their_field() {
    let disc = TemplateKind::Disc;
    assert!(refusals(disc, input(Vec::new())).is_empty());
    assert_eq!(
        refusals(disc, input(vec![scored(NEUTRAL)])),
        [("/questions".to_owned(), "assessment.questions_not_allowed")]
    );
    for count in [0, MAX_QUESTIONS + 1] {
        assert_eq!(
            refusals(
                TemplateKind::Questionnaire,
                input(vec![scored(NEUTRAL); count])
            ),
            [("/questions".to_owned(), "assessment.questions_count")]
        );
    }
    let mut long = input(Vec::new());
    long.title = "t".repeat(121);
    long.instructions = "i".repeat(5_001);
    long.time_limit_minutes = Some(241);
    assert_eq!(
        refusals(disc, long),
        [
            ("/title".to_owned(), "assessment.title_length"),
            ("/instructions".to_owned(), "assessment.instructions_length"),
            (
                "/time_limit_minutes".to_owned(),
                "assessment.time_limit_range"
            ),
        ]
    );
}

/// Spec §9 S1 criterion 3: every pack, both languages, every question role, and an option label.
#[test]
fn a_pregnancy_question_blocks_in_every_role_pack_and_language() {
    for country in countries() {
        for (language, text) in LANGUAGES {
            let end = text.trim_end_matches('?').encode_utf16().count();
            let in_option = {
                let mut question = scored(NEUTRAL);
                question.options[1].label = text.to_owned();
                question
            };
            for (question, pointer) in [
                (knockout(text), "/questions/0/prompt"),
                (scored(text), "/questions/0/prompt"),
                (unscored(text), "/questions/0/prompt"),
                (in_option, "/questions/0/options/1/label"),
            ] {
                // Under either label: the `block` rules of both languages apply.
                for label in [JobLanguage::EnUs, JobLanguage::PtBr] {
                    let mut content = questionnaire(vec![question.clone(), scored(NEUTRAL)]);
                    content.language = label;
                    let report = check(&content, &[country]);
                    let at = found(&report, PREGNANCY);
                    assert_eq!(at.len(), 1, "{country:?} {language:?} {label:?}");
                    assert_eq!(at[0].0, pointer);
                    assert_eq!(at[0], (pointer.to_owned(), 0, end));
                    assert!(report.blocking);
                }
            }
        }
    }
}

#[test]
fn the_title_and_the_instructions_meet_the_knockout_rules() {
    let mut content = questionnaire(vec![scored(NEUTRAL)]);
    content.title = LANGUAGES[0].1.to_owned();
    content.instructions = format!("Read this. {}", LANGUAGES[0].1);
    let report = check(&content, &countries()[..1]);
    let at = found(&report, PREGNANCY);
    let pointers: Vec<&str> = at.iter().map(|at| at.0.as_str()).collect();
    assert_eq!(pointers, ["/title", "/instructions"]);
    assert_eq!(at[1].1, at[0].1 + "Read this. ".len());
}

#[test]
fn a_mixed_template_is_refused_at_the_text_of_the_other_language() {
    let mut question = scored(NEUTRAL);
    question.options[0].label = LANGUAGES[1].1.to_owned();
    let report = check(&questionnaire(vec![question]), &countries());
    assert_eq!(
        found(&report, PREGNANCY)
            .iter()
            .map(|at| at.0.as_str())
            .collect::<Vec<_>>(),
        ["/questions/0/options/0/label"],
        "one finding per rule, pointer, and range, also with four packs"
    );
}

#[test]
fn a_neutral_question_has_no_finding_and_a_warn_never_blocks() {
    let report = check(&questionnaire(vec![scored(NEUTRAL)]), &countries());
    assert!(report.findings.is_empty());
    let report = check(
        &questionnaire(vec![knockout("Are you at least 18 years old?")]),
        &countries()[..1],
    );
    assert_eq!(found(&report, "generic.knockout.age_bound").len(), 1);
    assert!(!report.blocking);
}

/// The job guardrail's committed knockout vectors, as prompts.
#[test]
fn every_committed_knockout_vector_is_found_at_its_prompt() {
    let packs = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/country_packs");
    let mut checked = 0;
    for (pack, country) in ["generic", "us", "eu", "br"].into_iter().zip(countries()) {
        for language in ["en-US", "pt-BR"] {
            let file = packs.join(pack).join(format!("job_vectors.{language}.tsv"));
            let vectors = std::fs::read_to_string(file).expect("the vectors");
            for line in vectors.lines().filter(|line| !line.starts_with('#')) {
                let mut columns = line.split('\t');
                let (Some(rule), Some(text), Some("knockout_question")) =
                    (columns.next(), columns.next(), columns.next())
                else {
                    continue;
                };
                // The escaped look-alike vectors are the matcher's own tests.
                if rule == "none" || text.contains("\\u{") {
                    continue;
                }
                let mut content = questionnaire(vec![knockout(text)]);
                content.language = JobLanguage::parse(language).expect("a language");
                let report = check(&content, &[country]);
                assert!(
                    found(&report, rule)
                        .iter()
                        .any(|at| at.0 == "/questions/0/prompt"),
                    "{pack} {language} {rule}: {text}"
                );
                checked += 1;
            }
        }
    }
    assert!(checked > 100, "{checked}");
}
