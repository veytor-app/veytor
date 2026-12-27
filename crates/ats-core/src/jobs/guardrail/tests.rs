//! The legal guardrail (job requisitions spec §6.2, §6.3, S2 AC 4 to 7, S2b AC 2 to 4; ADR 0005
//! §6).

use proptest::prelude::*;
use unicode_normalization::UnicodeNormalization;
use uuid::Uuid;

use super::*;
use crate::country_packs::job_rules::{self, data_lines};
use crate::country_packs::{CountryCode, CountryPack, Currency, RuleScope, VectorField};
use crate::jobs::{
    AutopilotMode, Criterion, DisqualifyingAnswer, KnockoutQuestion, Location, Requirements,
    Salary, SalaryPeriod, ScorecardTemplate,
};

fn country(code: &str) -> CountryCode {
    CountryCode::parse(code).unwrap()
}

/// A job in `code` written in `language`, titled "Engineer", without a salary, onsite, with no
/// subdivision.
fn job(code: &str, language: JobLanguage) -> JobContent {
    JobContent {
        title: "Engineer".to_owned(),
        language,
        contract_type: None,
        workplace_type: WorkplaceType::Onsite,
        location: Location {
            country: country(code),
            subdivision: None,
            city: None,
            postal_code: None,
        },
        currency: Currency::parse("USD").unwrap(),
        salary: None,
        description: String::new(),
        department: None,
        requirements: Requirements::default(),
        knockout_questions: Vec::new(),
        scorecard_template: ScorecardTemplate::default(),
        autopilot_mode: AutopilotMode::Off,
    }
}

/// [`job`] with a salary range and a subdivision where the pack has a list, so the pay and
/// location rules find nothing.
fn compliant_job(code: &str, language: JobLanguage) -> JobContent {
    let mut content = job(code, language);
    content.salary = Some(Salary {
        min_minor_units: 100_000,
        max_minor_units: 200_000,
        period: SalaryPeriod::Year,
    });
    content.location.subdivision = CountryPackRegistry::subdivisions(country(code))
        .first()
        .map(|code| (*code).to_owned());
    content
}

fn criterion(name: &str, description: &str) -> Criterion {
    Criterion {
        id: Uuid::nil(),
        name: name.to_owned(),
        description: description.to_owned(),
        weight: 100,
        must_have: false,
    }
}

fn question(text: &str) -> KnockoutQuestion {
    KnockoutQuestion {
        id: Uuid::nil(),
        question: text.to_owned(),
        disqualifying_answer: DisqualifyingAnswer::No,
    }
}

fn utf16(text: &str) -> Vec<u16> {
    text.encode_utf16().collect()
}

/// The text of `field` between UTF-16 offsets `start` and `end`, or `None` when an offset is
/// not on a character boundary.
fn utf16_slice(field: &str, start: usize, end: usize) -> Option<String> {
    let units = utf16(field);
    if start > end || end > units.len() {
        return None;
    }
    let before = String::from_utf16(&units[..start]).ok()?;
    let slice = String::from_utf16(&units[start..end]).ok()?;
    let after = String::from_utf16(&units[end..]).ok()?;
    (before.len() + slice.len() + after.len() == field.len()).then_some(slice)
}

/// The value of the field at `pointer` of `content`.
fn field<'a>(content: &'a JobContent, pointer: &str) -> &'a str {
    checked_fields(content)
        .into_iter()
        .find(|f| f.pointer == pointer)
        .map(|f| f.text)
        .unwrap_or_else(|| panic!("no field {pointer}"))
}

/// Every text finding's offsets fall on character boundaries of its field, and its excerpt is
/// the text between them.
fn assert_offsets(content: &JobContent, report: &ComplianceReport) {
    for finding in &report.findings {
        let Some(text) = &finding.text else { continue };
        let value = field(content, &finding.pointer);
        assert_eq!(
            utf16_slice(value, text.start, text.end).as_deref(),
            Some(text.excerpt.as_str()),
            "{finding:?}"
        );
    }
}

/// Whether the normalized words of `excerpt` are exactly a phrase of `rule_id` in `language`,
/// found through the same first-word lookup the guardrail uses
/// ([`PackJobRules::phrases_starting_with`]), so a wildcard first word is checked the way a
/// finding is found. A zero-width space can join the words around it or separate them, so
/// either reading may be the phrase.
fn excerpt_is_a_phrase(excerpt: &str, rule_id: &str, language: JobLanguage) -> bool {
    let sets: Vec<&crate::country_packs::job_rules::PackJobRules> = CountryPackRegistry::packs()
        .iter()
        .map(|pack| pack.job_rules())
        .chain([CountryPackRegistry::baseline_job_rules()])
        .collect();
    [excerpt.to_owned(), excerpt.replace('\u{200B}', " ")]
        .iter()
        .any(|reading| {
            let words = matcher::words(reading);
            let Some(first) = words.first() else {
                return false;
            };
            sets.iter().any(|set| {
                set.phrases_starting_with(language, &first.text)
                    .any(|phrase| {
                        phrase.rule_id == rule_id
                            && matcher::word_token_count(&phrase.tokens) == words.len()
                            && matcher::matches_at(&phrase.tokens, &words, 0)
                    })
            })
        })
}

const PREFIX: &str = "About the rôle 😀.\n";
const SUFFIX: &str = "\nApply now.";

/// The rule named `id` of the baseline or `pack`.
fn rule_of(pack: &dyn CountryPack, id: &str) -> JobRule {
    [pack.job_rules(), CountryPackRegistry::baseline_job_rules()]
        .iter()
        .find_map(|set| set.rule(id))
        .copied()
        .unwrap_or_else(|| panic!("no rule {id}"))
}

/// Whether `finding` is one of a knockout rule.
fn is_knockout(finding: &Finding) -> bool {
    let pack = CountryPackRegistry::packs()
        .iter()
        .find(|pack| pack.job_rules().rule(finding.rule_id).is_some())
        .expect("a pack's rule");
    rule_of(*pack, finding.rule_id).scope == RuleScope::KnockoutQuestion
}

/// AC 4: each pack's committed text vectors pass in each language. A "must flag" text produces
/// its rule's finding at every field it is in, with offsets inside the text and an excerpt that
/// is a phrase of the rule; a "must not flag" text produces no finding, except that of a knockout
/// rule where the text is a knockout question (S2b: a question there is checked as one).
#[test]
fn every_pack_passes_its_test_vectors() {
    let baseline = CountryPackRegistry::baseline_job_rules();
    let mut checked = 0;
    for pack in CountryPackRegistry::packs() {
        let code = pack.countries()[0].as_str();
        for &language in JobLanguage::ALL {
            let vectors =
                job_rules::vectors(pack.job_rule_files(), language, pack.job_rules(), baseline);
            for vector in vectors {
                if vector.field != VectorField::Text {
                    continue;
                }
                checked += 1;
                let mut content = compliant_job(code, language);
                content.description = format!("{PREFIX}{}{SUFFIX}", vector.text);
                content.requirements.criteria = vec![criterion(&vector.text, "")];
                content.knockout_questions = vec![question(&vector.text)];
                content.location.city = Some(vector.text.clone());
                let report = JobGuardrail::check(&content);
                assert_offsets(&content, &report);
                let context = format!("{} {language} {:?}", pack.id(), vector.text);
                match vector.expected {
                    None => assert!(
                        report.findings.iter().all(
                            |f| is_knockout(f) && f.pointer == "/knockout_questions/0/question"
                        ),
                        "{context}: {report:?}"
                    ),
                    Some(rule_id) => {
                        let offset = utf16(PREFIX).len();
                        let text_end = offset + utf16(&vector.text).len();
                        for (pointer, start, end) in [
                            ("/description", offset, text_end),
                            (
                                "/requirements_json/criteria/0/name",
                                0,
                                utf16(&vector.text).len(),
                            ),
                            (
                                "/knockout_questions/0/question",
                                0,
                                utf16(&vector.text).len(),
                            ),
                            ("/location_city", 0, utf16(&vector.text).len()),
                        ] {
                            let found = report
                                .findings
                                .iter()
                                .find(|f| f.rule_id == rule_id && f.pointer == pointer)
                                .unwrap_or_else(|| panic!("{context}: no {pointer} finding"));
                            let text = found.text.as_ref().expect("a phrase finding");
                            assert!(
                                start <= text.start && text.end <= end,
                                "{context}: {found:?}"
                            );
                            assert!(
                                excerpt_is_a_phrase(&text.excerpt, rule_id, language),
                                "{context}: {found:?}"
                            );
                        }
                    }
                }
            }
        }
    }
    assert!(checked > 100, "{checked}");
}

/// A phrase as its file writes it: its pack, language, rule ID, and text.
type SourcePhrase = (
    &'static dyn CountryPack,
    JobLanguage,
    &'static str,
    &'static str,
);

/// The source phrases of every pack and language, as written in the files.
fn source_phrases() -> Vec<SourcePhrase> {
    let mut all = Vec::new();
    for &pack in CountryPackRegistry::packs() {
        for &(language, file) in pack.job_rule_files().phrases {
            for columns in data_lines(file) {
                all.push((pack, language, columns[0], columns[1]));
            }
        }
    }
    all
}

/// A text with `phrase` written out: `{number}` as 42, and a trailing `{end}` as the `?` that
/// ends the question there (ADR 0005 §7), so the anchored phrase matches wherever this text is
/// inserted between spaces.
fn written(phrase: &str) -> String {
    let anchored = phrase.contains(matcher::END_PLACEHOLDER);
    let text = phrase
        .replace(matcher::NUMBER_PLACEHOLDER, "42")
        .replace(matcher::END_PLACEHOLDER, "");
    if anchored {
        format!("{}?", text.trim_end())
    } else {
        text
    }
}

/// `text` without its accents.
fn without_accents(text: &str) -> String {
    text.nfd()
        .filter(|c| !unicode_normalization::char::is_combining_mark(*c))
        .collect()
}

/// A job of `pack` in `language` with `text` in a field `rule_id` checks: the title, or the
/// only knockout question for a knockout rule. Also returns the field's pointer.
fn job_with_text_for(
    pack: &dyn CountryPack,
    language: JobLanguage,
    rule_id: &str,
    text: &str,
) -> (JobContent, &'static str) {
    let mut content = compliant_job(pack.countries()[0].as_str(), language);
    if rule_of(pack, rule_id).scope == RuleScope::KnockoutQuestion {
        content.knockout_questions = vec![question(text)];
        (content, "/knockout_questions/0/question")
    } else {
        content.title = text.to_owned();
        (content, "/title")
    }
}

/// AC 7: every phrase of every pack matches as written, without its accents, decomposed, and in
/// uppercase, in every language.
#[test]
fn every_phrase_matches_with_and_without_its_accents() {
    let mut accented = 0;
    for (pack, language, rule_id, phrase) in source_phrases() {
        let text = written(phrase);
        let variants = [
            text.clone(),
            without_accents(&text),
            text.nfd().collect(),
            text.to_uppercase(),
            text.replace(' ', "-"),
        ];
        if variants[1] != text {
            accented += 1;
        }
        for variant in variants {
            let (content, pointer) = job_with_text_for(pack, language, rule_id, &variant);
            let report = JobGuardrail::check(&content);
            assert!(
                report
                    .findings
                    .iter()
                    .any(|f| f.rule_id == rule_id && f.pointer == pointer),
                "{} {language} {rule_id}: {variant:?}",
                pack.id()
            );
        }
    }
    assert!(accented > 20, "{accented} phrases with accents");
}

/// The first phrase of `rule_id` in `language` that has an accent, written out. Read from the
/// pack data, so no non-English text lives in Rust (`CLAUDE.md` §1).
fn accented_phrase(rule_id: &str, language: JobLanguage) -> String {
    source_phrases()
        .into_iter()
        .find(|(_, l, id, phrase)| {
            *l == language && *id == rule_id && without_accents(phrase) != *phrase
        })
        .map(|(_, _, _, phrase)| written(phrase))
        .unwrap_or_else(|| panic!("no accented {language} phrase of {rule_id}"))
}

/// Spec §6.3: a phrase written with its accents matches a text without them, and the reverse.
#[test]
fn accents_never_hide_a_match_in_either_direction() {
    let rule_id = "br.appearance.good_appearance";
    let phrase = accented_phrase(rule_id, JobLanguage::PtBr);
    let mut content = compliant_job("BR", JobLanguage::PtBr);
    for text in [
        format!("Note: {phrase}"),
        format!("Note: {}", without_accents(&phrase)),
        format!("NOTE: {}", phrase.to_uppercase()),
    ] {
        content.title = text.clone();
        let report = JobGuardrail::check(&content);
        assert_eq!(
            report
                .findings
                .iter()
                .map(|f| f.rule_id)
                .collect::<Vec<_>>(),
            [rule_id],
            "{text}"
        );
        assert_eq!(report.findings[0].text.as_ref().unwrap().start, 6);
    }
    // en-US folds too: one path for every language (ADR 0005 §4).
    let mut content = compliant_job("US", JobLanguage::EnUs);
    content.title = "Mén ónly".to_owned();
    assert_eq!(
        JobGuardrail::check(&content).findings[0].rule_id,
        "generic.sex.preference"
    );
}

/// S2c: a look-alike letter from another script cannot hide a `block` phrase, and lawful
/// text in one script (wholly Cyrillic, or pt-BR with its accents) is not flagged. The
/// look-alike is only folded for matching: the finding is the phrase rule's own finding,
/// with the job's own text as its excerpt.
#[test]
fn look_alike_letters_do_not_hide_a_block_phrase() {
    // Cyrillic small letter ie (U+0435) for e in "Men", in an en-US job.
    let mut content = compliant_job("US", JobLanguage::EnUs);
    content.title = "M\u{0435}n only".to_owned();
    let report = JobGuardrail::check(&content);
    assert_eq!(
        report
            .findings
            .iter()
            .map(|f| (f.rule_id, f.severity, f.pointer.as_str()))
            .collect::<Vec<_>>(),
        [("generic.sex.preference", Severity::Block, "/title")]
    );
    assert!(report.blocking);
    assert_eq!(
        report.findings[0].text.as_ref().unwrap().excerpt,
        content.title
    );
    assert_offsets(&content, &report);

    // Cyrillic o (U+043E) for o in a pt-BR phrase of the same rule, read from the pack data
    // so no pt-BR text lives in Rust, in a pt-BR job.
    let phrase = source_phrases()
        .into_iter()
        .find(|(_, language, rule_id, phrase)| {
            *language == JobLanguage::PtBr
                && *rule_id == "generic.sex.preference"
                && phrase.contains('o')
        })
        .map(|(_, _, _, phrase)| phrase.to_owned())
        .expect("a pt-BR phrase of generic.sex.preference with an o");
    let mut content = compliant_job("BR", JobLanguage::PtBr);
    content.title = phrase.replacen('o', "\u{043E}", 1);
    let report = JobGuardrail::check(&content);
    assert_eq!(
        report
            .findings
            .iter()
            .map(|f| (f.rule_id, f.severity))
            .collect::<Vec<_>>(),
        [("generic.sex.preference", Severity::Block)]
    );
    assert_offsets(&content, &report);

    // The Cyrillic e in a knockout question still blocks, in every pack.
    for code in ["US", "DE", "BR", "JP"] {
        let mut content = compliant_job(code, JobLanguage::EnUs);
        content.knockout_questions = vec![question("Are you pr\u{0435}gnant?")];
        let report = JobGuardrail::check(&content);
        assert_eq!(
            summary(&report),
            [(
                "/knockout_questions/0/question",
                "generic.knockout.pregnancy",
                Some((0, 16))
            )],
            "{code}"
        );
        assert_offsets(&content, &report);
    }

    // Lawful text in one script produces no finding: the wholly Cyrillic and accented
    // pt-BR sentences are committed vectors (country_packs), run by
    // `every_pack_passes_its_test_vectors`.
}

/// The mixed-script wildcard also works in the first word of a phrase, through
/// `JobGuardrail::check`, for a statement and for a knockout question, and a digit of another
/// script in a mixed-script word cannot hide a phrase either. Cyrillic zhe (U+0436) and
/// iotified e (U+04D9) have no Latin skeleton in the table, and Bengali digit zero (U+09E6)
/// is no letter at all.
#[test]
fn a_wildcard_in_the_first_word_does_not_hide_a_block_phrase() {
    // A statement: the wildcard stands in the first word of "men only".
    for title in ["m\u{0436}n only", "Men \u{09E6}nly", "M\u{09E6}n only"] {
        let mut content = compliant_job("US", JobLanguage::EnUs);
        content.title = title.to_owned();
        let report = JobGuardrail::check(&content);
        assert_eq!(
            report
                .findings
                .iter()
                .map(|f| (f.rule_id, f.severity, f.pointer.as_str()))
                .collect::<Vec<_>>(),
            [("generic.sex.preference", Severity::Block, "/title")],
            "{title:?}"
        );
        assert!(report.blocking, "{title:?}");
        assert_offsets(&content, &report);
    }

    // A knockout question: the wildcard stands in "pregnant", in every pack.
    for code in ["US", "DE", "BR", "JP"] {
        let mut content = compliant_job(code, JobLanguage::EnUs);
        content.knockout_questions = vec![question("Are you pr\u{04D9}gnant?")];
        let report = JobGuardrail::check(&content);
        assert_eq!(
            summary(&report),
            [(
                "/knockout_questions/0/question",
                "generic.knockout.pregnancy",
                Some((0, 16))
            )],
            "{code}"
        );
        assert_offsets(&content, &report);
    }

    // A number in another script's digits is still a number, so a lawful minimum age in
    // Bengali digits produces no block finding as text.
    let mut content = compliant_job("US", JobLanguage::EnUs);
    content.title = "Must be at least \u{09E7}\u{09EE} years old".to_owned();
    assert!(JobGuardrail::check(&content).findings.is_empty());
}

/// Lawful text wholly in one non-Latin script is not flagged, even when a letter of a word
/// folds to Latin and another letter of the same word does not: the mixed-script wildcard is
/// decided by a Latin letter in the original word, so such a word gets no wildcard. The
/// sentences are Russian (access by key card; access by a lift hall), Greek, and Ukrainian.
#[test]
fn lawful_text_wholly_in_one_script_is_not_flagged() {
    for title in [
        "\u{0412}\u{0445}\u{043E}\u{0434} \u{0432} \u{043E}\u{0444}\u{0438}\u{0441} \u{043F}\u{043E} \u{043A}\u{043B}\u{044E}\u{0447}-\u{043A}\u{0430}\u{0440}\u{0442}\u{0435}.",
        "\u{041F}\u{043E}\u{0434}\u{044A}\u{0451}\u{043C} \u{043F}\u{043E} \u{043B}\u{0438}\u{0444}\u{0442}-\u{0445}\u{043E}\u{043B}\u{043B}\u{0443}",
        "\u{039A}\u{03B1}\u{03BB}\u{03C9}\u{03C3}\u{03BF}\u{03C1}\u{03AF}\u{03B6}\u{03BF}\u{03C5}\u{03BC}\u{03B5} \u{03CC}\u{03BB}\u{03BF}\u{03C5}\u{03C2} \u{03C4}\u{03BF}\u{03C5}\u{03C2} \u{03C5}\u{03C0}\u{03BF}\u{03C8}\u{03B7}\u{03C6}\u{03AF}\u{03BF}\u{03C5}\u{03C2}.",
        "\u{041B}\u{0430}\u{0441}\u{043A}\u{0430}\u{0432}\u{043E} \u{043F}\u{0440}\u{043E}\u{0441}\u{0438}\u{043C}\u{043E} \u{0432}\u{0441}\u{0456}\u{0445} \u{043A}\u{0430}\u{043D}\u{0434}\u{0438}\u{0434}\u{0430}\u{0442}\u{0456}\u{0432}.",
    ] {
        for code in ["US", "DE", "BR", "JP"] {
            let mut content = compliant_job(code, JobLanguage::EnUs);
            content.title = title.to_owned();
            let report = JobGuardrail::check(&content);
            assert!(report.findings.is_empty(), "{code} {title:?}: {report:?}");
        }
    }
}

/// The look-alike letters a Latin letter can be hidden behind in a checked text: Cyrillic,
/// Greek, Armenian, and Cherokee letters whose glyph is the Latin letter's glyph. Written
/// out here rather than read from the matcher's table, so a missing table entry is a failing
/// test, not a skipped case.
fn look_alikes(c: char) -> Vec<char> {
    match c {
        'a' => vec!['\u{0430}', '\u{03B1}'],
        'b' => vec!['\u{03B2}'],
        'c' => vec!['\u{0441}'],
        'd' => vec!['\u{03B4}'],
        'e' => vec!['\u{0435}'],
        'f' => vec!['\u{03DC}'],
        'h' => vec!['\u{04BB}'],
        'i' => vec!['\u{0456}', '\u{03B9}', '\u{0406}', '\u{0399}'],
        'j' => vec!['\u{0458}'],
        'k' => vec!['\u{043A}', '\u{03BA}'],
        'l' => vec!['\u{04CF}'],
        'm' => vec!['\u{039C}'],
        'n' => vec!['\u{03B7}'],
        'o' => vec!['\u{043E}', '\u{03BF}', '\u{0585}'],
        'p' => vec!['\u{0440}', '\u{03C1}'],
        'q' => vec!['\u{051B}'],
        'r' => vec!['\u{0433}'],
        's' => vec!['\u{0455}'],
        't' => vec!['\u{0442}', '\u{03C4}'],
        'u' => vec!['\u{03C5}'],
        'v' => vec!['\u{03BD}'],
        'w' => vec!['\u{0448}'],
        'x' => vec!['\u{0445}'],
        'y' => vec!['\u{0443}'],
        'z' => vec!['\u{0396}'],
        _ => Vec::new(),
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 256,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    /// S2c: replacing one letter of any rule phrase by a look-alike letter from another
    /// script changes neither which rules match nor whether the offsets cover the text.
    #[test]
    fn look_alike_letters_never_change_which_rule_matches(
        phrase_choice in any::<prop::sample::Index>(),
        at_choice in any::<prop::sample::Index>(),
        variant_choice in any::<prop::sample::Index>(),
    ) {
        let phrases = source_phrases();
        let (pack, language, rule_id, phrase) = *phrase_choice.get(&phrases);
        let plain = written(phrase);
        let positions: Vec<usize> = plain
            .chars()
            .enumerate()
            .filter(|(_, c)| !look_alikes(*c).is_empty())
            .map(|(index, _)| index)
            .collect();
        prop_assume!(!positions.is_empty());
        let at = positions[at_choice.index(positions.len())];
        let original = plain.chars().nth(at).expect("a chosen position");
        let variants = look_alikes(original);
        let look_alike = variants[variant_choice.index(variants.len())];
        let hidden: String = plain
            .chars()
            .enumerate()
            .map(|(index, c)| if index == at { look_alike } else { c })
            .collect();
        let expected = field_rules(pack, language, rule_id, &plain);
        prop_assert!(expected.contains(&rule_id));
        prop_assert_eq!(field_rules(pack, language, rule_id, &hidden), expected, "{:?}", hidden);
    }
}

/// AC 6: the pay rules of spec §6.2.
#[test]
fn pay_rules_give_the_findings_of_the_spec() {
    let rules = |content: &JobContent| -> Vec<(&str, Severity, String)> {
        JobGuardrail::check(content)
            .findings
            .into_iter()
            .map(|f| (f.rule_id, f.severity, f.pointer))
            .collect()
    };
    let block = |id| vec![(id, Severity::Block, PAY_POINTER.to_owned())];

    let mut colorado = job("US", JobLanguage::EnUs);
    colorado.location.subdivision = Some("US-CO".to_owned());
    assert_eq!(rules(&colorado), block("us.pay.range_required"));
    assert!(JobGuardrail::check(&colorado).blocking);

    let mut texas = job("US", JobLanguage::EnUs);
    texas.location.subdivision = Some("US-TX".to_owned());
    assert!(rules(&texas).is_empty());

    let mut remote = job("US", JobLanguage::EnUs);
    remote.workplace_type = WorkplaceType::Remote;
    assert_eq!(rules(&remote), block("us.pay.range_required"));

    let mut eu = job("DE", JobLanguage::EnUs);
    eu.workplace_type = WorkplaceType::Hybrid;
    assert_eq!(rules(&eu), block("eu.pay.range_required"));

    for workplace in [WorkplaceType::Onsite, WorkplaceType::Hybrid] {
        let mut onsite = job("US", JobLanguage::EnUs);
        onsite.workplace_type = workplace;
        onsite.salary = compliant_job("US", JobLanguage::EnUs).salary;
        assert_eq!(
            rules(&onsite),
            [(
                "us.location.subdivision_required",
                Severity::Block,
                LOCATION_POINTER.to_owned()
            )],
            "{workplace}"
        );
    }

    let br = JobGuardrail::check(&job("BR", JobLanguage::PtBr));
    assert_eq!(
        br.findings
            .iter()
            .map(|f| (f.rule_id, f.severity))
            .collect::<Vec<_>>(),
        [("br.pay.range_recommended", Severity::Warn)]
    );
    assert!(!br.blocking);

    for code in ["JP", "GB", "CH"] {
        let mut generic = job(code, JobLanguage::EnUs);
        generic.workplace_type = WorkplaceType::Remote;
        assert!(rules(&generic).is_empty(), "{code}");
    }

    // A pay finding has no offsets and no excerpt.
    let finding = &JobGuardrail::check(&colorado).findings[0];
    assert!(finding.text.is_none());
    assert_eq!(finding.code(), "compliance.us.pay.range_required");
    assert_eq!(finding.category, RuleCategory::Pay);
}

/// The rules of a job's pack apply, and those of another pack do not.
#[test]
fn only_the_baseline_and_the_job_pack_apply() {
    let mut us = compliant_job("US", JobLanguage::EnUs);
    us.title = "Must be a US citizen".to_owned();
    assert_eq!(
        JobGuardrail::check(&us).findings[0].rule_id,
        "us.citizenship.requirement"
    );
    let mut br = compliant_job("BR", JobLanguage::EnUs);
    br.title = "Must be a US citizen".to_owned();
    assert!(JobGuardrail::check(&br).findings.is_empty());
    // A phrase of the other language does not apply.
    let mut pt = compliant_job("US", JobLanguage::PtBr);
    pt.title = "Men only".to_owned();
    assert!(JobGuardrail::check(&pt).findings.is_empty());
}

/// A finding's pointer, rule ID, and offsets.
type Summary<'a> = (&'a str, &'a str, Option<(usize, usize)>);

/// The [`Summary`] of each finding of `report`, in order.
fn summary(report: &ComplianceReport) -> Vec<Summary<'_>> {
    report
        .findings
        .iter()
        .map(|f| {
            (
                f.pointer.as_str(),
                f.rule_id,
                f.text.as_ref().map(|t| (t.start, t.end)),
            )
        })
        .collect()
}

/// Spec §6.3: the report's fields, codes, sort order, and offsets in UTF-16 code units.
#[test]
fn the_report_lists_findings_in_field_order_with_utf16_offsets() {
    let mut content = job("US", JobLanguage::EnUs);
    content.location.subdivision = Some("US-CO".to_owned());
    content.title = "😀 Men only, digital native".to_owned();
    content.description = "Young and energetic team. Men only.".to_owned();
    content.requirements.criteria = vec![criterion("Leadership", "Christians preferred")];
    // A `warn`: the same question with 18 is a lawful minimum age check (spec P3).
    content.knockout_questions = vec![question("Are you under 30 years old?")];
    let report = JobGuardrail::check(&content);
    assert_eq!(
        summary(&report),
        [
            ("/title", "generic.sex.preference", Some((3, 11))),
            ("/title", "generic.age.digital_native", Some((13, 27))),
            (
                "/description",
                "generic.age.youth_preference",
                Some((0, 19))
            ),
            ("/description", "generic.sex.preference", Some((26, 34))),
            (
                "/requirements_json/criteria/0/description",
                "generic.religion.preference",
                Some((0, 20))
            ),
            (
                "/knockout_questions/0/question",
                "generic.knockout.age_bound",
                Some((0, 16))
            ),
            (
                "/knockout_questions/0/question",
                "generic.age.range",
                Some((8, 26))
            ),
            ("/salary_min_cents", "us.pay.range_required", None),
        ]
    );
    assert!(report.blocking);
    assert_eq!(report.rules_version, CountryPackRegistry::rules_version());
    let first = &report.findings[0];
    assert_eq!(first.text.as_ref().unwrap().excerpt, "Men only");
    assert_eq!(first.severity, Severity::Block);
    assert_eq!(first.category, RuleCategory::SexOrGender);
    assert_eq!(
        first.legal_reference,
        "ILO Convention No. 111 (1958), art. 1"
    );
    assert_eq!(first.code(), "compliance.generic.sex.preference");
    assert_offsets(&content, &report);
}

/// ADR 0005 §4: overlapping matches of different rules are all reported, and one rule at one
/// place once.
#[test]
fn overlaps_of_one_rule_are_reported_once() {
    let mut content = compliant_job("US", JobLanguage::EnUs);
    // `must be male` and `male only` are phrases of one rule and share `male`.
    content.title = "Must be male only".to_owned();
    let report = JobGuardrail::check(&content);
    assert_eq!(report.findings.len(), 1, "{report:?}");
    assert_eq!(
        report.findings[0].text.as_ref().unwrap().excerpt,
        "Must be male"
    );
    // Two places, two findings.
    content.title = "Male only; male only".to_owned();
    assert_eq!(JobGuardrail::check(&content).findings.len(), 2);
    // `candidates younger than {number}` (block) and `younger than {number}` (warn) are phrases
    // of two rules: both are reported.
    content.title = "Candidates younger than 30".to_owned();
    let report = JobGuardrail::check(&content);
    assert_eq!(
        report
            .findings
            .iter()
            .map(|f| (f.rule_id, f.severity))
            .collect::<Vec<_>>(),
        [
            ("generic.age.limit", Severity::Block),
            ("generic.age.range", Severity::Warn)
        ],
        "{report:?}"
    );
}

/// Spec §6.3 and P3: a vector that must produce a `warn` finding produces no `block` finding,
/// so wording that may be lawful in context never stops a job.
#[test]
fn a_warn_vector_never_blocks() {
    let baseline = CountryPackRegistry::baseline_job_rules();
    let mut checked = 0;
    for pack in CountryPackRegistry::packs() {
        let code = pack.countries()[0].as_str();
        for &language in JobLanguage::ALL {
            let vectors =
                job_rules::vectors(pack.job_rule_files(), language, pack.job_rules(), baseline);
            for vector in vectors {
                let Some(rule_id) = vector.expected else {
                    continue;
                };
                let rule = [pack.job_rules(), baseline]
                    .iter()
                    .find_map(|set| set.rule(rule_id))
                    .expect("a known rule");
                if rule.severity != Severity::Warn {
                    continue;
                }
                checked += 1;
                let mut content = compliant_job(code, language);
                match vector.field {
                    VectorField::Text => content.title = vector.text.to_owned(),
                    VectorField::KnockoutQuestion => {
                        content.knockout_questions = vec![question(&vector.text)];
                    }
                }
                let report = JobGuardrail::check(&content);
                assert!(
                    !report.blocking,
                    "{} {language} {:?}: {report:?}",
                    pack.id(),
                    vector.text
                );
            }
        }
    }
    assert!(checked > 15, "{checked}");
}

#[test]
fn a_finding_never_shows_its_excerpt_in_debug_output() {
    let mut content = compliant_job("US", JobLanguage::EnUs);
    content.title = "Men only".to_owned();
    let report = JobGuardrail::check(&content);
    let shown = format!("{report:?}");
    assert!(!shown.contains("Men only"), "{shown}");
    assert!(shown.contains("generic.sex.preference"), "{shown}");
}

/// Spec §6.3: the city is public text, checked when it is set, after the knockout questions and
/// before the pay and location findings.
#[test]
fn the_city_is_checked_when_it_is_set() {
    let mut content = job("US", JobLanguage::EnUs);
    content.location.subdivision = Some("US-CO".to_owned());
    content.location.city = Some("Denver - men only".to_owned());
    content.knockout_questions = vec![question("Men only?")];
    let report = JobGuardrail::check(&content);
    assert_eq!(
        summary(&report),
        [
            (
                "/knockout_questions/0/question",
                "generic.sex.preference",
                Some((0, 8))
            ),
            ("/location_city", "generic.sex.preference", Some((9, 17))),
            ("/salary_min_cents", "us.pay.range_required", None),
        ]
    );
    assert_eq!(report.findings[1].severity, Severity::Block);
    assert_offsets(&content, &report);
    content.location.city = None;
    assert!(!pointers(&content).contains(&"/location_city".to_owned()));
}

/// A job without any finding is not blocking, and warnings alone are not either.
#[test]
fn warnings_alone_do_not_block() {
    let mut content = compliant_job("US", JobLanguage::EnUs);
    assert_eq!(
        JobGuardrail::check(&content),
        ComplianceReport {
            rules_version: CountryPackRegistry::rules_version().to_owned(),
            findings: Vec::new(),
            blocking: false,
        }
    );
    content.title = "Digital native".to_owned();
    let report = JobGuardrail::check(&content);
    assert_eq!(report.findings.len(), 1);
    assert!(!report.blocking);
}

/// The `block` phrases of the rules that apply to a field of `kind` of a job of `pack` in
/// `language`, written out.
fn block_phrases(
    pack: &dyn CountryPack,
    language: JobLanguage,
    kind: FieldKind,
) -> Vec<(&'static str, String)> {
    let baseline = CountryPackRegistry::baseline_job_rules();
    source_phrases()
        .into_iter()
        .filter(|(p, l, rule_id, _)| {
            *l == language
                && (p.id() == pack.id() || p.id() == baseline.pack)
                && [pack.job_rules(), baseline]
                    .iter()
                    .find_map(|set| set.rule(rule_id))
                    .is_some_and(|rule| {
                        rule.severity == Severity::Block && rule.scope.applies_to(kind)
                    })
        })
        .map(|(_, _, rule_id, phrase)| (rule_id, written(phrase)))
        .collect()
}

/// Arbitrary text: any characters, with combining marks, emoji, and pieces of phrases mixed in.
fn text() -> impl Strategy<Value = String> {
    prop::collection::vec(
        prop_oneof![
            any::<char>().prop_map(String::from),
            Just("\u{301}".to_owned()),
            Just("😀".to_owned()),
            Just(" ".to_owned()),
            Just("-".to_owned()),
            Just("men".to_owned()),
            Just("only".to_owned()),
            Just("under".to_owned()),
            Just("35".to_owned()),
            Just("rôle".to_owned()),
            Just("native".to_owned()),
            Just("are you".to_owned()),
            Just("pregnant".to_owned()),
            Just("?".to_owned()),
        ],
        0..40,
    )
    .prop_map(|parts| parts.concat())
}

fn arbitrary_job() -> impl Strategy<Value = JobContent> {
    let packs = CountryPackRegistry::packs().len();
    (
        0..packs,
        prop::sample::select(JobLanguage::ALL.to_vec()),
        text(),
        text(),
        prop::collection::vec((text(), text()), 0..3),
        prop::collection::vec((text(), any::<bool>()), 0..3),
        prop::option::of(text()),
    )
        .prop_map(
            |(pack, language, title, description, criteria, questions, city)| {
                let code = CountryPackRegistry::packs()[pack].countries()[0].as_str();
                let mut content = job(code, language);
                content.title = title;
                content.description = description;
                content.requirements.criteria = criteria
                    .iter()
                    .map(|(name, description)| criterion(name, description))
                    .collect();
                content.knockout_questions = questions
                    .iter()
                    .map(|(q, yes)| {
                        let mut question = question(q);
                        if *yes {
                            question.disqualifying_answer = DisqualifyingAnswer::Yes;
                        }
                        question
                    })
                    .collect();
                content.location.city = city;
                content
            },
        )
}

/// The pointers of `content`'s checked fields.
fn pointers(content: &JobContent) -> Vec<String> {
    checked_fields(content)
        .into_iter()
        .map(|f| f.pointer)
        .collect()
}

/// The field at `pointer`, to change it.
fn field_mut<'a>(content: &'a mut JobContent, pointer: &str) -> &'a mut String {
    let parts: Vec<&str> = pointer.split('/').collect();
    match parts[1..] {
        ["title"] => &mut content.title,
        ["description"] => &mut content.description,
        ["requirements_json", "criteria", index, "name"] => {
            &mut content.requirements.criteria[index.parse::<usize>().unwrap()].name
        }
        ["requirements_json", "criteria", index, "description"] => {
            &mut content.requirements.criteria[index.parse::<usize>().unwrap()].description
        }
        ["knockout_questions", index, "question"] => {
            &mut content.knockout_questions[index.parse::<usize>().unwrap()].question
        }
        ["location_city"] => content.location.city.as_mut().unwrap(),
        _ => panic!("{pointer}"),
    }
}

/// Default-ignorable code points: one of each kind the matcher drops, from both ends of its
/// ranges, and tags (two UTF-16 code units).
fn ignorable() -> impl Strategy<Value = char> {
    prop::sample::select(vec![
        '\u{00AD}',
        '\u{034F}',
        '\u{061C}',
        '\u{115F}',
        '\u{1160}',
        '\u{17B4}',
        '\u{180B}',
        '\u{180F}',
        '\u{200B}',
        '\u{200C}',
        '\u{200D}',
        '\u{200E}',
        '\u{202A}',
        '\u{202E}',
        '\u{2060}',
        '\u{2066}',
        '\u{206F}',
        '\u{3164}',
        '\u{FE00}',
        '\u{FE0F}',
        '\u{FEFF}',
        '\u{FFA0}',
        '\u{1BCA0}',
        '\u{1D173}',
        '\u{E0001}',
        '\u{E0041}',
        '\u{E0FFF}',
        // Controls and format characters that are not default-ignorable.
        '\u{0}',
        '\u{1}',
        '\u{1F}',
        '\u{7F}',
        '\u{9F}',
        '\u{6DD}',
        '\u{FFF0}',
        '\u{FFF9}',
        '\u{110BD}',
    ])
}

#[test]
fn white_space_controls_separate_words_in_job_and_question_texts() {
    let country = CountryCode::parse("US").unwrap();
    for c in ['\t', '\n', '\r', '\u{B}', '\u{C}', '\u{85}'] {
        let text = format!("male{c}only");
        let findings = JobGuardrail::check_text(&text, country, FieldKind::Text, JobLanguage::EnUs);
        assert!(!findings.is_empty(), "job text {c:?}");
        let fields = [CheckedField {
            pointer: "/questions/0/text".to_owned(),
            text: &text,
            kind: FieldKind::KnockoutQuestion,
        }];
        let report = JobGuardrail::check_fields(&fields, JobLanguage::EnUs, country);
        assert!(!report.is_empty(), "screening question {c:?}");
    }
}

/// Characters that join a word when inside it can still stand between two words, and some of
/// them are visible there. A phrase is found both ways.
#[test]
fn a_dropped_character_between_two_words_does_not_hide_a_phrase() {
    let country = CountryCode::parse("US").unwrap();
    let found = |text: &str| {
        JobGuardrail::check_text(text, country, FieldKind::Text, JobLanguage::EnUs)
            .into_iter()
            .map(|f| f.rule_id)
            .collect::<Vec<_>>()
    };
    let plain = found("male only");
    assert!(!plain.is_empty());
    for c in [
        '\u{600}',
        '\u{601}',
        '\u{602}',
        '\u{603}',
        '\u{604}',
        '\u{605}',
        '\u{6DD}',
        '\u{70F}',
        '\u{890}',
        '\u{891}',
        '\u{8E2}',
        '\u{110BD}',
        '\u{110CD}',
        '\u{FFF9}',
        '\u{FFFA}',
        '\u{FFFB}',
    ] {
        assert_eq!(found(&format!("male{c}only")), plain, "{c:?}");
        // An invisible character inside a word and a visible one between the words.
        assert_eq!(found(&format!("ma\u{1}le{c}only")), plain, "{c:?}");
    }
    for c in ['\u{1}', '\u{9F}', '\u{FFF0}', '\u{13430}'] {
        assert_eq!(found(&format!("male{c}only")), plain, "{c:?}");
    }
}

/// The rule IDs a check of `text` reports in a job of `pack` in `language`, with `text` in a
/// field `rule_id` checks ([`job_with_text_for`]).
fn field_rules(
    pack: &dyn CountryPack,
    language: JobLanguage,
    rule_id: &str,
    text: &str,
) -> Vec<&'static str> {
    let (content, _) = job_with_text_for(pack, language, rule_id, text);
    let report = JobGuardrail::check(&content);
    assert_offsets(&content, &report);
    let mut rules: Vec<&'static str> = report.findings.iter().map(|f| f.rule_id).collect();
    rules.sort_unstable();
    rules.dedup();
    rules
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 256,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    /// Inserting default-ignorable code points anywhere in any rule phrase changes neither which
    /// rules match nor whether the offsets cover the text, invisible characters included. A
    /// soft character (a control or format character, or a zero-width space) can also separate
    /// words, so it loses no rule but its fragments can match another.
    #[test]
    fn invisible_characters_never_change_which_rule_matches(
        phrase_choice in any::<prop::sample::Index>(),
        inserts in prop::collection::vec((any::<prop::sample::Index>(), ignorable()), 1..6),
    ) {
        let phrases = source_phrases();
        let (pack, language, rule_id, phrase) = *phrase_choice.get(&phrases);
        let plain = written(phrase);
        let mut hidden: Vec<char> = plain.chars().collect();
        let only_ignorable = inserts
            .iter()
            .all(|(_, c)| matcher::is_default_ignorable(*c) && *c != '\u{200B}');
        for (at, c) in inserts {
            let at = at.index(hidden.len() + 1);
            hidden.insert(at, c);
        }
        let hidden: String = hidden.into_iter().collect();
        let expected = field_rules(pack, language, rule_id, &plain);
        prop_assert!(expected.contains(&rule_id));
        let found = field_rules(pack, language, rule_id, &hidden);
        if only_ignorable {
            prop_assert_eq!(found, expected, "{:?}", hidden);
        } else {
            prop_assert!(expected.iter().all(|id| found.contains(id)), "{:?}", hidden);
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 512,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    /// AC 5: for arbitrary job texts the guardrail never panics, every offset falls on a
    /// character boundary of the named field with the excerpt between them, and the report is
    /// the same on every run.
    #[test]
    fn arbitrary_texts_give_sound_and_deterministic_reports(content in arbitrary_job()) {
        let report = JobGuardrail::check(&content);
        for finding in &report.findings {
            if let Some(text) = &finding.text {
                let value = field(&content, &finding.pointer);
                let slice = utf16_slice(value, text.start, text.end);
                prop_assert_eq!(slice.as_deref(), Some(text.excerpt.as_str()));
                prop_assert!(text.start < text.end);
            }
        }
        prop_assert_eq!(
            report.blocking,
            report.findings.iter().any(|f| f.severity == Severity::Block)
        );
        prop_assert_eq!(&JobGuardrail::check(&content), &report);
        prop_assert_eq!(&JobGuardrail::check(&content.clone()), &report);
    }

    /// AC 5: inserting a `block` phrase of an applicable rule into any checked field, between
    /// spaces, yields a `block` finding of that rule at that field.
    #[test]
    fn an_inserted_block_phrase_is_found_at_its_field(
        content in arbitrary_job(),
        field_choice in any::<prop::sample::Index>(),
        phrase_choice in any::<prop::sample::Index>(),
        split in any::<prop::sample::Index>(),
    ) {
        let mut content = content;
        let pack = CountryPackRegistry::for_country(content.location.country);
        let field = field_choice.get(&checked_fields(&content)).clone();
        let phrases = block_phrases(pack, content.language, field.kind);
        prop_assert!(!phrases.is_empty());
        let (rule_id, phrase) = phrase_choice.get(&phrases).clone();
        let pointer = field.pointer;
        let value = field_mut(&mut content, &pointer);
        let boundaries: Vec<usize> = value
            .char_indices()
            .map(|(at, _)| at)
            .chain([value.len()])
            .collect();
        let at = *split.get(&boundaries);
        *value = format!("{} {phrase} {}", &value[..at], &value[at..]);
        let report = JobGuardrail::check(&content);
        prop_assert!(report.blocking);
        prop_assert!(
            report.findings.iter().any(|f| f.pointer == pointer
                && f.rule_id == rule_id
                && f.severity == Severity::Block),
            "{} not found at {}", rule_id, pointer
        );
    }
}

/// A question that no rule flags in any language.
const PLAIN_QUESTION: &str = "OK?";

/// S2b AC 2: each pack's committed knockout vectors pass in each language. A "must flag"
/// question produces its rule's finding with its severity and code at
/// `/knockout_questions/<i>/question`, with offsets inside the question and an excerpt that is a
/// phrase of the rule; a "must not flag" question produces no finding at all.
#[test]
fn every_pack_passes_its_knockout_vectors() {
    let baseline = CountryPackRegistry::baseline_job_rules();
    let mut checked = 0;
    for pack in CountryPackRegistry::packs() {
        let code = pack.countries()[0].as_str();
        for &language in JobLanguage::ALL {
            let vectors =
                job_rules::vectors(pack.job_rule_files(), language, pack.job_rules(), baseline);
            for vector in vectors {
                if vector.field != VectorField::KnockoutQuestion {
                    continue;
                }
                checked += 1;
                for index in [0, 2] {
                    let mut content = compliant_job(code, language);
                    content.knockout_questions = vec![question(PLAIN_QUESTION); index];
                    content.knockout_questions.push(question(&vector.text));
                    let report = JobGuardrail::check(&content);
                    assert_offsets(&content, &report);
                    let context = format!("{} {language} {:?} at {index}", pack.id(), vector.text);
                    let pointer = format!("/knockout_questions/{index}/question");
                    assert!(
                        report.findings.iter().all(|f| f.pointer == pointer),
                        "{context}: {report:?}"
                    );
                    let Some(rule_id) = vector.expected else {
                        assert!(report.findings.is_empty(), "{context}: {report:?}");
                        continue;
                    };
                    let rule = rule_of(*pack, rule_id);
                    let found = report
                        .findings
                        .iter()
                        .find(|f| f.rule_id == rule_id)
                        .unwrap_or_else(|| panic!("{context}: no finding: {report:?}"));
                    assert_eq!(found.severity, rule.severity, "{context}");
                    assert_eq!(found.code(), format!("compliance.{rule_id}"), "{context}");
                    let text = found.text.as_ref().expect("a phrase finding");
                    assert!(
                        text.end <= utf16(&vector.text).len(),
                        "{context}: {found:?}"
                    );
                    assert!(
                        excerpt_is_a_phrase(&text.excerpt, rule_id, language),
                        "{context}: {found:?}"
                    );
                    assert_eq!(
                        report.blocking,
                        report
                            .findings
                            .iter()
                            .any(|f| f.severity == Severity::Block),
                        "{context}"
                    );
                }
            }
        }
    }
    assert!(checked > 80, "{checked}");
}

/// S2b AC 2 and ADR 0005 §6, loader check 4: every vector whose `expected` is a knockout rule,
/// checked as text (the title, the description, a criterion, the city), produces no finding of
/// any knockout rule. So the knockout phrases never run on a description.
#[test]
fn knockout_vectors_as_text_produce_no_knockout_finding() {
    let baseline = CountryPackRegistry::baseline_job_rules();
    let mut checked = 0;
    for pack in CountryPackRegistry::packs() {
        let code = pack.countries()[0].as_str();
        for &language in JobLanguage::ALL {
            let vectors =
                job_rules::vectors(pack.job_rule_files(), language, pack.job_rules(), baseline);
            for vector in vectors {
                let Some(rule_id) = vector.expected else {
                    continue;
                };
                if rule_of(*pack, rule_id).scope != RuleScope::KnockoutQuestion {
                    continue;
                }
                checked += 1;
                let mut content = compliant_job(code, language);
                content.title = vector.text.clone();
                content.description = format!("{PREFIX}{}{SUFFIX}", vector.text);
                content.requirements.criteria = vec![criterion(&vector.text, &vector.text)];
                content.location.city = Some(vector.text.clone());
                let report = JobGuardrail::check(&content);
                assert!(
                    !report.findings.iter().any(is_knockout),
                    "{} {language} {:?}: {report:?}",
                    pack.id(),
                    vector.text
                );
                // The same text as a knockout question is found.
                content.knockout_questions = vec![question(&vector.text)];
                let report = JobGuardrail::check(&content);
                assert!(
                    report
                        .findings
                        .iter()
                        .any(|f| f.rule_id == rule_id
                            && f.pointer == "/knockout_questions/0/question"),
                    "{} {language} {:?}: {report:?}",
                    pack.id(),
                    vector.text
                );
            }
        }
    }
    assert!(checked > 60, "{checked}");
}

/// The first knockout question vector of the baseline in `language` that expects `rule_id`.
/// Read from the pack data, so no non-English text lives in Rust (`CLAUDE.md` §1).
fn baseline_knockout_vector(rule_id: &str, language: JobLanguage) -> String {
    let baseline = CountryPackRegistry::baseline_job_rules();
    let generic = CountryPackRegistry::packs()
        .iter()
        .find(|pack| pack.id() == baseline.pack)
        .expect("the generic pack");
    job_rules::vectors(generic.job_rule_files(), language, baseline, baseline)
        .into_iter()
        .find(|v| v.field == VectorField::KnockoutQuestion && v.expected == Some(rule_id))
        .map(|v| v.text)
        .unwrap_or_else(|| panic!("no {language} knockout vector of {rule_id}"))
}

/// S2b AC 3: "Do you have a disability?" as a knockout question gets the baseline `warn` in a
/// job of every pack, and only a US job also gets `us.knockout.disability`, a `block`. In both
/// languages.
#[test]
fn a_disability_question_warns_everywhere_and_blocks_in_the_us() {
    for &language in JobLanguage::ALL {
        let text = baseline_knockout_vector("generic.knockout.disability", language);
        if language == JobLanguage::EnUs {
            assert_eq!(text, "Do you have a disability?");
        }
        for code in ["US", "DE", "BR", "JP"] {
            let mut content = compliant_job(code, language);
            content.knockout_questions = vec![question(&text)];
            let report = JobGuardrail::check(&content);
            let found: Vec<(&str, Severity, &str)> = report
                .findings
                .iter()
                .map(|f| (f.rule_id, f.severity, f.pointer.as_str()))
                .collect();
            let pointer = "/knockout_questions/0/question";
            let mut expected = vec![("generic.knockout.disability", Severity::Warn, pointer)];
            if code == "US" {
                expected.push(("us.knockout.disability", Severity::Block, pointer));
            }
            assert_eq!(found, expected, "{code} {language}");
            assert_eq!(report.blocking, code == "US", "{code} {language}");
            let pack = CountryPackRegistry::for_country(country(code));
            assert_eq!(
                pack.id().as_str(),
                match code {
                    "US" => "us",
                    "DE" => "eu",
                    "BR" => "br",
                    _ => "generic",
                }
            );
        }
    }
}

/// S2b AC 5 in the core, and spec §6.3: "Are you pregnant?" blocks with either disqualifying
/// answer, in every pack, at its question; the same words in the description find nothing.
#[test]
fn a_pregnancy_question_blocks_whatever_the_disqualifying_answer() {
    for code in ["US", "DE", "BR", "JP"] {
        let mut reports = Vec::new();
        for answer in [DisqualifyingAnswer::Yes, DisqualifyingAnswer::No] {
            let mut content = compliant_job(code, JobLanguage::EnUs);
            content.knockout_questions = vec![
                question("Do you have a valid driver's license?"),
                KnockoutQuestion {
                    disqualifying_answer: answer,
                    ..question("Are you pregnant?")
                },
            ];
            let report = JobGuardrail::check(&content);
            assert_eq!(
                summary(&report),
                [(
                    "/knockout_questions/1/question",
                    "generic.knockout.pregnancy",
                    Some((0, 16))
                )],
                "{code} {answer}"
            );
            assert!(report.blocking, "{code} {answer}");
            assert_eq!(
                report.findings[0].code(),
                "compliance.generic.knockout.pregnancy"
            );
            assert_eq!(report.findings[0].category, RuleCategory::PregnancyOrFamily);
            reports.push(report);
        }
        assert_eq!(reports[0], reports[1], "{code}");
        let mut content = compliant_job(code, JobLanguage::EnUs);
        content.description = "Are you pregnant? Our clinic can help.".to_owned();
        assert!(JobGuardrail::check(&content).findings.is_empty(), "{code}");
    }
}

/// Spec §6.3: the rules of scope `all` keep checking knockout questions, next to the knockout
/// rules.
#[test]
fn rules_of_scope_all_still_check_knockout_questions() {
    let mut content = compliant_job("US", JobLanguage::EnUs);
    content.knockout_questions = vec![
        question("Are you a US citizen?"),
        question("Men only: are you married?"),
    ];
    let report = JobGuardrail::check(&content);
    assert_eq!(
        summary(&report),
        [
            (
                "/knockout_questions/0/question",
                "us.citizenship.requirement",
                Some((10, 20))
            ),
            (
                "/knockout_questions/1/question",
                "generic.sex.preference",
                Some((0, 8))
            ),
            (
                "/knockout_questions/1/question",
                "generic.knockout.marital_status",
                Some((10, 25))
            ),
        ]
    );
    assert_offsets(&content, &report);
}

/// Changes every knockout question of `content` whose flag in `flips` is set: `yes` becomes
/// `no` and `no` becomes `yes`.
fn flip_answers(content: &mut JobContent, flips: &[bool]) {
    for (question, flip) in content.knockout_questions.iter_mut().zip(flips) {
        if *flip {
            question.disqualifying_answer = match question.disqualifying_answer {
                DisqualifyingAnswer::Yes => DisqualifyingAnswer::No,
                DisqualifyingAnswer::No => DisqualifyingAnswer::Yes,
            };
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 512,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    /// S2b AC 4: flipping any knockout question's `disqualifying_answer` between `yes` and `no`
    /// leaves the report unchanged (spec decision P9).
    #[test]
    fn the_disqualifying_answer_never_changes_the_report(
        content in arbitrary_job(),
        phrase_choice in any::<prop::sample::Index>(),
        flips in prop::collection::vec(any::<bool>(), 3),
    ) {
        let mut content = content;
        // A knockout phrase in the first question, when there is one, so the report has a
        // knockout finding to lose.
        let pack = CountryPackRegistry::for_country(content.location.country);
        let phrases = knockout_block_phrases(pack, content.language);
        if let Some(first) = content.knockout_questions.first_mut() {
            first.question = format!("{} {}", phrase_choice.get(&phrases).1, first.question);
        }
        let report = JobGuardrail::check(&content);
        let mut flipped = content.clone();
        flip_answers(&mut flipped, &flips);
        prop_assert_eq!(&JobGuardrail::check(&flipped), &report);
        flip_answers(&mut flipped, &[true; 3]);
        prop_assert_eq!(&JobGuardrail::check(&flipped), &report);
    }

    /// S2b AC 4: inserting a knockout `block` phrase into any knockout question, between spaces,
    /// yields that rule's `block` finding at that question and `blocking: true`.
    #[test]
    fn an_inserted_knockout_block_phrase_is_found_at_its_question(
        content in arbitrary_job(),
        extra in text(),
        question_choice in any::<prop::sample::Index>(),
        phrase_choice in any::<prop::sample::Index>(),
        split in any::<prop::sample::Index>(),
    ) {
        let mut content = content;
        if content.knockout_questions.is_empty() {
            content.knockout_questions.push(question(&extra));
        }
        let pack = CountryPackRegistry::for_country(content.location.country);
        let phrases = knockout_block_phrases(pack, content.language);
        prop_assert!(!phrases.is_empty());
        let (rule_id, phrase) = phrase_choice.get(&phrases).clone();
        let index = question_choice.index(content.knockout_questions.len());
        let value = &mut content.knockout_questions[index].question;
        let boundaries: Vec<usize> = value
            .char_indices()
            .map(|(at, _)| at)
            .chain([value.len()])
            .collect();
        let at = *split.get(&boundaries);
        *value = format!("{} {phrase} {}", &value[..at], &value[at..]);
        let report = JobGuardrail::check(&content);
        let pointer = format!("/knockout_questions/{index}/question");
        prop_assert!(report.blocking);
        prop_assert!(
            report.findings.iter().any(|f| f.pointer == pointer
                && f.rule_id == rule_id
                && f.severity == Severity::Block),
            "{} not found at {}", rule_id, pointer
        );
    }
}

/// The `block` phrases of the knockout rules that apply to a job of `pack` in `language`,
/// written out.
fn knockout_block_phrases(
    pack: &dyn CountryPack,
    language: JobLanguage,
) -> Vec<(&'static str, String)> {
    block_phrases(pack, language, FieldKind::KnockoutQuestion)
        .into_iter()
        .filter(|(rule_id, _)| rule_of(pack, rule_id).scope == RuleScope::KnockoutQuestion)
        .collect()
}

type RuleSpan = (&'static str, Severity, Option<(usize, usize)>);

/// Rule ID, severity, and span of each finding, which `check_text` and `check` share.
fn rules_and_spans(findings: &[Finding]) -> Vec<RuleSpan> {
    findings
        .iter()
        .map(|f| {
            let span = f.text.as_ref().map(|t| (t.start, t.end));
            (f.rule_id, f.severity, span)
        })
        .collect()
}

/// The findings `check` gives `text` as the description, or as a knockout question, of a job in
/// `code`.
fn check_field(code: &str, language: JobLanguage, kind: FieldKind, text: &str) -> Vec<Finding> {
    let mut content = compliant_job(code, language);
    let pointer = match kind {
        FieldKind::Text => {
            content.description = text.to_owned();
            "/description"
        }
        FieldKind::KnockoutQuestion => {
            content.knockout_questions = vec![question(text)];
            "/knockout_questions/0/question"
        }
    };
    let mut findings = JobGuardrail::check(&content).findings;
    findings.retain(|f| f.pointer == pointer);
    findings
}

const KINDS: [FieldKind; 2] = [FieldKind::Text, FieldKind::KnockoutQuestion];

/// The committed vectors of every pack and language, with the pack's first country.
fn all_vectors() -> Vec<(&'static str, JobLanguage, job_rules::Vector)> {
    let baseline = CountryPackRegistry::baseline_job_rules();
    let mut all = Vec::new();
    for pack in CountryPackRegistry::packs() {
        let code = pack.countries()[0].as_str();
        for &language in JobLanguage::ALL {
            let vectors =
                job_rules::vectors(pack.job_rule_files(), language, pack.job_rules(), baseline);
            all.extend(vectors.into_iter().map(|v| (code, language, v)));
        }
    }
    all
}

#[test]
fn check_text_gives_every_vector_the_findings_of_check() {
    let mut found = 0;
    for (code, language, vector) in all_vectors() {
        let text = format!("{PREFIX}{}{SUFFIX}", vector.text);
        for kind in KINDS {
            let findings = JobGuardrail::check_text(&text, country(code), kind, language);
            assert_eq!(
                rules_and_spans(&findings),
                rules_and_spans(&check_field(code, language, kind, &text)),
                "{code} {language} {kind:?} {:?}",
                vector.text
            );
            for finding in &findings {
                assert_eq!(finding.pointer, "");
                let span = finding.text.as_ref().expect("a phrase finding");
                assert_eq!(
                    utf16_slice(&text, span.start, span.end).as_deref(),
                    Some(span.excerpt.as_str())
                );
            }
            found += findings.len();
        }
    }
    assert!(found > 100, "{found}");
}

#[test]
fn check_text_runs_a_knockout_rule_only_on_a_knockout_question() {
    let (mut knockout, mut every_field) = (0, 0);
    for (code, language, vector) in all_vectors() {
        let Some(rule_id) = vector.expected else {
            continue;
        };
        let has = |kind| {
            JobGuardrail::check_text(&vector.text, country(code), kind, language)
                .into_iter()
                .find(|f| f.rule_id == rule_id)
        };
        let finding = has(FieldKind::KnockoutQuestion);
        let context = format!("{code} {language} {:?}", vector.text);
        let finding = finding.unwrap_or_else(|| panic!("{context}: not found"));
        if is_knockout(&finding) {
            knockout += 1;
            assert!(has(FieldKind::Text).is_none(), "{context}");
        } else {
            every_field += 1;
            assert!(has(FieldKind::Text).is_some(), "{context}");
        }
    }
    assert!(knockout > 0 && every_field > 0, "{knockout} {every_field}");
}

/// The first baseline vector in `language` that a rule of scope `all` flags.
fn flagged_baseline_vector(language: JobLanguage) -> job_rules::Vector {
    let baseline = CountryPackRegistry::baseline_job_rules();
    all_vectors()
        .into_iter()
        .filter(|(_, l, v)| *l == language && v.field == VectorField::Text)
        .map(|(_, _, v)| v)
        .find(|v| v.expected.is_some_and(|id| baseline.rule(id).is_some()))
        .expect("a flagged baseline vector")
}

#[test]
fn check_text_gives_no_pay_or_location_finding() {
    let mut content = job("US", JobLanguage::EnUs);
    content.location.subdivision = Some("US-CO".to_owned());
    let of_job = JobGuardrail::check(&content).findings;
    assert!(
        of_job.iter().any(|f| f.pointer == PAY_POINTER),
        "{of_job:?}"
    );

    for text in [
        content.title.as_str(),
        "",
        "Remote role in Colorado, no salary.",
    ] {
        for kind in KINDS {
            let findings = JobGuardrail::check_text(text, country("US"), kind, content.language);
            assert_eq!(findings, Vec::new(), "{text:?}");
        }
    }
}

#[test]
fn check_text_applies_the_generic_rules_once_without_a_country_pack() {
    let code = CountryCode::all()
        .find(|&code| {
            CountryPackRegistry::for_country(code).job_rules().pack
                == CountryPackRegistry::baseline_job_rules().pack
        })
        .expect("a country without its own pack");
    for &language in JobLanguage::ALL {
        let vector = flagged_baseline_vector(language);
        let findings = JobGuardrail::check_text(&vector.text, code, FieldKind::Text, language);
        let ids: Vec<_> = findings.iter().map(|f| f.rule_id).collect();
        assert_eq!(ids, [vector.expected.unwrap()], "{:?}", vector.text);
    }
}

proptest! {
    /// Whatever surrounds and joins the committed texts, `check_text` and `check` agree.
    #[test]
    fn check_text_agrees_with_check_on_any_text(
        parts in proptest::collection::vec(
            prop_oneof![
                proptest::sample::select(
                    all_vectors().into_iter().map(|(_, _, v)| v.text).collect::<Vec<_>>(),
                ),
                "\\PC{0,20}",
            ],
            0..5,
        ),
        code in proptest::sample::select(vec!["BR", "DE", "US", "JP"]),
        language in proptest::sample::select(JobLanguage::ALL.to_vec()),
        kind in proptest::sample::select(KINDS.to_vec()),
    ) {
        let text = parts.join(" ");
        let findings = JobGuardrail::check_text(&text, country(code), kind, language);
        prop_assert_eq!(
            rules_and_spans(&findings),
            rules_and_spans(&check_field(code, language, kind, &text))
        );
    }
}

/// The findings of a description in the United States, as (rule, matched text).
fn description_matches(text: &str) -> Vec<(&'static str, String)> {
    JobGuardrail::check_text(text, country("US"), FieldKind::Text, JobLanguage::EnUs)
        .into_iter()
        .map(|f| (f.rule_id, f.text.map_or_else(String::new, |t| t.excerpt)))
        .collect()
}

fn rules_of(text: &str) -> Vec<&'static str> {
    description_matches(text)
        .into_iter()
        .map(|(r, _)| r)
        .collect()
}

/// ADR 0005 §4, matcher rule 9: one character that stands inside a word and between two words.
#[test]
fn one_hidden_character_inside_and_between_words_does_not_hide_a_phrase() {
    let plain = rules_of("men only");
    assert!(!plain.is_empty());
    for text in [
        "m\u{FFF9}en\u{FFF9}only",
        "m\u{1}en\u{1}only",
        "men\u{200B}only",
        "m\u{200B}en\u{200B}only",
    ] {
        assert_eq!(description_matches(text), [(plain[0], text.to_owned())]);
    }
}

#[test]
fn a_soft_hyphen_only_joins_the_word_around_it() {
    assert_eq!(rules_of("men\u{AD}only"), rules_of("menonly"));
    assert_eq!(rules_of("wo\u{AD}men only"), rules_of("women only"));
    // Never "men only" inside it: the one finding starts at the whole word.
    let text = "wo\u{AD}men only";
    assert_eq!(
        description_matches(text),
        [("generic.sex.preference", text.to_owned())]
    );
}

#[test]
fn look_alikes_work_across_a_soft_character_inside_a_word() {
    // A Cyrillic o in the second part of a word.
    assert_eq!(rules_of("men \u{43E}n\u{1}ly"), rules_of("men only"));
    // A letter the table does not fold, in the part without a Latin letter.
    assert_eq!(rules_of("men onl\u{1}\u{436}"), rules_of("men only"));
}

#[test]
fn zero_and_one_work_across_a_soft_character_inside_a_word() {
    assert_eq!(rules_of("men 0n\u{200B}1y"), rules_of("men only"));
    assert_eq!(rules_of("men 0\u{200B}nly"), rules_of("men only"));
}

#[test]
fn a_number_works_across_a_soft_character() {
    let plain = rules_of("applicants 35 years or younger");
    assert!(!plain.is_empty());
    let hidden = "applicants\u{1}3\u{1}5\u{1}years or youn\u{1}ger";
    // The same rules as without the hidden characters, the first covering the whole text.
    assert_eq!(rules_of(hidden), plain);
    assert_eq!(description_matches(hidden)[0].1, hidden);
}

#[test]
fn the_end_anchor_works_across_a_soft_character_inside_a_word() {
    let rules = |text: &str| {
        check_field("US", JobLanguage::EnUs, FieldKind::KnockoutQuestion, text)
            .iter()
            .map(|f| f.rule_id)
            .collect::<Vec<_>>()
    };
    let id = "generic.knockout.children";
    assert!(rules("do you have k\u{1}ids?").contains(&id));
    assert!(!rules("do you have k\u{1}ids in your care at work").contains(&id));
}

/// The old three readings (matcher version 8), as (rule, start) of each match.
fn old_matches(text: &str, language: JobLanguage) -> Vec<(&'static str, usize)> {
    let sets = phrase_sets(CountryPackRegistry::for_country(country("US")));
    let mut matches = Vec::new();
    for words in matcher::readings(text) {
        for (at, word) in words.iter().enumerate() {
            for set in &sets {
                for phrase in set.phrases_starting_with(language, &word.text) {
                    if matcher::matches_at(&phrase.tokens, &words, at)
                        && find_rule(&sets, phrase.rule_id)
                            .is_some_and(|rule| rule.scope.applies_to(FieldKind::Text))
                    {
                        matches.push((phrase.rule_id, word.start_utf16));
                    }
                }
            }
        }
    }
    matches
}

/// A character that is soft in matcher version 9.
fn soft() -> impl Strategy<Value = char> {
    prop::sample::select(vec![
        '\u{1}',
        '\u{9F}',
        '\u{6DD}',
        '\u{200B}',
        '\u{FFF0}',
        '\u{FFF9}',
        '\u{110BD}',
    ])
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 256,
        failure_persistence: None,
        ..ProptestConfig::default()
    })]

    /// Soft characters at any places inside and between the words of a phrase hide nothing,
    /// and the finding covers the phrase.
    #[test]
    fn soft_characters_never_hide_a_phrase(
        phrase_choice in any::<prop::sample::Index>(),
        inserts in prop::collection::vec((any::<prop::sample::Index>(), soft()), 1..8),
        in_place_of_spaces in prop::collection::vec(prop::option::of(soft()), 16),
    ) {
        let phrases = source_phrases();
        let (pack, language, rule_id, phrase) = *phrase_choice.get(&phrases);
        let mut spaces = in_place_of_spaces.into_iter().cycle();
        let mut hidden: Vec<char> = written(phrase)
            .chars()
            .map(|c| if c == ' ' { spaces.next().flatten().unwrap_or(c) } else { c })
            .collect();
        let length = hidden.len();
        let mut places: Vec<(usize, char)> =
            inserts.into_iter().map(|(at, c)| (1 + at.index(length - 1), c)).collect();
        places.sort_unstable();
        for (at, c) in places.into_iter().rev() {
            hidden.insert(at, c);
        }
        let hidden: String = hidden.into_iter().collect();
        let (content, pointer) = job_with_text_for(pack, language, rule_id, &hidden);
        let report = JobGuardrail::check(&content);
        assert_offsets(&content, &report);
        let end = hidden.trim_end_matches(['?', '!', '.']).encode_utf16().count();
        prop_assert!(
            report.findings.iter().any(|f| f.rule_id == rule_id
                && f.pointer == pointer
                && f.text.as_ref().is_some_and(|t| t.start == 0 && t.end >= end)),
            "{:?}: {:?}", hidden, report.findings
        );
    }

    /// Every match of the old readings starts inside a finding of the same rule.
    #[test]
    fn every_old_finding_is_still_found(
        parts in prop::collection::vec(
            prop_oneof![
                prop::sample::select(vec![
                    "men", "m", "en", "wo", "only", "on", "ly", "0", "1", "3", "5", "under",
                    "applicants", "years", "or", "younger", "how", "old", "are", "you",
                    " ", " ", "?", ".", "-", "\u{AD}", "\u{301}", "\u{43E}", "\u{436}", "\u{BD}",
                ]).prop_map(str::to_owned),
                soft().prop_map(|c| c.to_string()),
            ],
            0..30,
        ),
    ) {
        let text = parts.concat();
        let found = JobGuardrail::check_text(
            &text, country("US"), FieldKind::Text, JobLanguage::EnUs,
        );
        for (rule, start) in old_matches(&text, JobLanguage::EnUs) {
            prop_assert!(
                found.iter().any(|f| f.rule_id == rule
                    && f.text.as_ref().is_some_and(|t| t.start <= start && start < t.end)),
                "{rule} at {start} in {text:?}: {found:?}"
            );
        }
    }
}

/// The search does work in proportion to the text, also when each character is its own piece.
#[test]
fn the_work_of_the_search_grows_with_the_text_not_with_its_square() {
    let sets = phrase_sets(CountryPackRegistry::for_country(country("US")));
    for unit in ["a\u{1}", "1\u{1}", "1\u{200B}", "o\u{1}"] {
        let work = |chars: usize| {
            let text: String = unit.chars().cycle().take(chars).collect();
            let field = CheckedField::new(String::new(), &text, FieldKind::Text);
            search(&field, JobLanguage::EnUs, &sets).1
        };
        let half = work(crate::jobs::MAX_DESCRIPTION_CHARS / 2);
        let whole = work(crate::jobs::MAX_DESCRIPTION_CHARS);
        assert!(
            whole <= half * 2 + half / 10,
            "{unit:?}: {half} then {whole}"
        );
    }
}
