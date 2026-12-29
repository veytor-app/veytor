//! What a search reads of the recruiter's own words, before the embedding cache, any provider and
//! the statement (talent pool search spec §7.2; ADR 0012 section 8). The order is fixed: the
//! identity-key check, the query guardrail, then the reduced text, without single words for sex
//! or age.

use crate::country_packs::{CountryCode, FieldKind, Severity};
use crate::jobs::JobLanguage;
use crate::jobs::guardrail::{Finding, JobGuardrail};

use super::identity_runs::{IdentityRun, identity_runs};
use super::protected::{
    ProtectedTerm, chip_terms, only_protected_terms, protected_terms, without_protected_terms,
};
use super::skills::chip_keys;
use super::text::{canonical_text, number_runs, without};

/// One identity key in the query: where it is, never what it says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyInQuery {
    /// The JSON pointer of the field that holds it.
    pub pointer: String,
    pub run: IdentityRun,
}

/// Why a query is not run. Neither case holds the recruiter's text in its `Debug`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    IdentityKey(Vec<KeyInQuery>),
    /// Every finding of the query, at least one of them `block`.
    Blocked(Vec<Finding>),
}

/// An accepted query. It holds recruiter text, so it has no `Debug`.
pub struct ScreenedQuery {
    /// What may reach the provider and the cache digest; `None` asks for no embedding.
    pub embed_text: Option<String>,
    /// The words of the full-text branch; `None` has no such branch.
    pub text_query: Option<String>,
    /// One per chip that is not only words for sex or age. The empty key, which no profile
    /// holds, stands for a chip without one.
    pub chip_keys: Vec<String>,
    /// The `warn` findings, to return with the results.
    pub warnings: Vec<Finding>,
    /// The words for sex or age left out of `embed_text` and `text_query`.
    pub protected: Vec<ProtectedTerm>,
}

/// Canonical, without any number run, a comma decimal included (spec §6.2), and without single
/// words for sex or age (spec §7.2). Empty when no letter and no digit is left: such a text has
/// nothing to search.
pub(super) fn reduced(text: &str) -> String {
    let canonical = canonical_text(text);
    let numberless = without(&canonical, &number_runs(&canonical, true));
    let left = without_protected_terms(&numberless);
    if !left.chars().any(char::is_alphanumeric) {
        return String::new();
    }
    left.trim().to_owned()
}

/// The guardrail's findings on one field, those both languages or readings report listed once.
///
/// [`canonical_text`] removes the white space controls vertical tab, form feed and next line,
/// which joins the words around them, while the guardrail reads them as white space. A field
/// that holds one is therefore read a second time with each of them replaced by a zero-width
/// space, which the guardrail drops. Both are one UTF-16 unit, so offsets stay those of `text`.
fn check(text: &str, country: CountryCode, pointer: &str) -> Vec<Finding> {
    let joined = text.replace(['\u{B}', '\u{C}', '\u{85}'], "\u{200B}");
    let mut readings = vec![text];
    if joined != text {
        readings.push(&joined);
    }
    let mut findings: Vec<Finding> = Vec::new();
    for (reading, language) in readings
        .into_iter()
        .flat_map(|r| [(r, JobLanguage::EnUs), (r, JobLanguage::PtBr)])
    {
        for mut finding in JobGuardrail::check_text(reading, country, FieldKind::Text, language) {
            if let Some(found) = finding.text.as_mut() {
                found.excerpt = utf16_slice(text, found.start, found.end);
            }
            finding.pointer = pointer.to_owned();
            list_once(&mut findings, finding);
        }
    }
    findings
}

/// Adds `finding` unless its rule already holds a place that overlaps and is as long; the
/// longer of two overlapping places stays. A second reading can end a phrase later, on the
/// control character it replaced.
fn list_once(findings: &mut Vec<Finding>, finding: Finding) {
    let span = |f: &Finding| f.text.as_ref().map_or((0, 0), |t| (t.start, t.end));
    let (start, end) = span(&finding);
    let overlaps = |listed: &Finding| {
        let (from, to) = span(listed);
        listed.rule_id == finding.rule_id && start < to && from < end
    };
    let longer_is_listed = findings.iter().any(|listed| {
        let (from, to) = span(listed);
        overlaps(listed) && to - from >= end - start
    });
    if !longer_is_listed {
        let at = findings.iter().position(overlaps);
        let at = at.unwrap_or(findings.len());
        findings.retain(|listed| !overlaps(listed));
        findings.insert(at, finding);
    }
}

/// The characters of `text` between two UTF-16 offsets.
fn utf16_slice(text: &str, start: usize, end: usize) -> String {
    let mut at = 0;
    text.chars()
        .filter(|c| {
            let keep = (start..end).contains(&at);
            at += c.len_utf16();
            keep
        })
        .collect()
}

/// Screens the words of a natural-language search, before they are sent anywhere: the identity
/// key check, then the guardrail. Returns the `warn` findings.
pub fn screen_plain_words(query: &str, country: CountryCode) -> Result<Vec<Finding>, Refusal> {
    let keys: Vec<KeyInQuery> = identity_runs(query, country)
        .into_iter()
        .map(|run| KeyInQuery {
            pointer: "/query".to_owned(),
            run,
        })
        .collect();
    if !keys.is_empty() {
        return Err(Refusal::IdentityKey(keys));
    }
    let findings = check(query, country, "/query");
    if findings.iter().any(|f| f.severity == Severity::Block) {
        return Err(Refusal::Blocked(findings));
    }
    Ok(findings)
}

/// Screens the semantic text and the skill chips of one search of a unit in `country`.
pub fn screen(
    semantic_text: &str,
    chips: &[&str],
    country: CountryCode,
) -> Result<ScreenedQuery, Refusal> {
    let fields: Vec<(String, &str)> = std::iter::once(("/semantic_text".to_owned(), semantic_text))
        .chain(
            chips
                .iter()
                .enumerate()
                .map(|(i, chip)| (format!("/filter/skills/{i}/name"), *chip)),
        )
        .collect();

    let keys: Vec<KeyInQuery> = fields
        .iter()
        .flat_map(|(pointer, text)| {
            identity_runs(text, country)
                .into_iter()
                .map(|run| KeyInQuery {
                    pointer: pointer.clone(),
                    run,
                })
        })
        .collect();
    if !keys.is_empty() {
        return Err(Refusal::IdentityKey(keys));
    }

    let findings: Vec<Finding> = fields
        .iter()
        .flat_map(|(pointer, text)| check(text, country, pointer))
        .collect();
    if findings.iter().any(|f| f.severity == Severity::Block) {
        return Err(Refusal::Blocked(findings));
    }

    // The first field is the semantic text, the others are the chips.
    let protected = fields
        .iter()
        .enumerate()
        .flat_map(|(at, (pointer, text))| {
            let terms = if at == 0 {
                protected_terms(text)
            } else {
                chip_terms(text)
            };
            terms.into_iter().map(|term| term.in_field(pointer))
        })
        .collect();

    let semantic = reduced(semantic_text);
    let kept_chips: Vec<&str> = chips
        .iter()
        .copied()
        .filter(|chip| !only_protected_terms(chip))
        .collect();
    let words = std::iter::once(semantic.clone())
        .chain(kept_chips.iter().map(|chip| reduced(chip)))
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    Ok(ScreenedQuery {
        embed_text: (!semantic.is_empty()).then_some(semantic),
        text_query: (!words.is_empty()).then_some(words),
        chip_keys: kept_chips
            .iter()
            .flat_map(|chip| {
                let mut keys = chip_keys(chip);
                // A chip with nothing left asks for the empty key, which no profile holds.
                if keys.is_empty() {
                    keys.push(String::new());
                }
                keys
            })
            .collect(),
        warnings: findings,
        protected,
    })
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::candidates::identity::KeyKind;

    fn br() -> CountryCode {
        CountryCode::parse("BR").unwrap()
    }

    fn accepted(text: &str, chips: &[&str]) -> ScreenedQuery {
        match screen(text, chips, br()) {
            Ok(query) => query,
            Err(refusal) => panic!("refused: {refusal:?}"),
        }
    }

    #[test]
    fn a_key_in_the_text_or_a_chip_refuses_with_its_place_and_no_text() {
        let Err(Refusal::IdentityKey(found)) = screen(
            "java jane@example.test",
            &["rust", "call +55 11 98765-4321"],
            br(),
        ) else {
            panic!("accepted");
        };
        let places: Vec<(&str, KeyKind)> = found
            .iter()
            .map(|key| (key.pointer.as_str(), key.run.kind))
            .collect();
        assert_eq!(
            places,
            [
                ("/semantic_text", KeyKind::Email),
                ("/filter/skills/1/name", KeyKind::Phone),
            ]
        );
        assert_eq!((found[0].run.start, found[0].run.end), (5, 22));
    }

    #[test]
    fn a_key_is_refused_before_the_guardrail_reads_the_text() {
        assert!(matches!(
            screen("young jane@example.test", &[], br()),
            Err(Refusal::IdentityKey(_))
        ));
    }

    #[test]
    fn a_blocked_phrase_with_a_hidden_character_inside_a_word_is_refused() {
        for c in ['\u{1}', '\u{FFF9}', '\u{B}', '\u{C}', '\u{85}'] {
            let hidden = format!("ma{c}le only");
            for (text, chips, pointer) in [
                (hidden.as_str(), &[][..], "/semantic_text"),
                ("developer", &[hidden.as_str()][..], "/filter/skills/0/name"),
            ] {
                let Err(Refusal::Blocked(findings)) = screen(text, chips, br()) else {
                    panic!("accepted: {c:?} at {pointer}");
                };
                for finding in findings {
                    assert_eq!(finding.pointer, pointer);
                    let found = finding.text.expect("a place");
                    assert_eq!(
                        (found.start, found.end, found.excerpt),
                        (0, 10, hidden.clone()),
                        "{c:?}"
                    );
                }
            }
        }
    }

    /// Pieces of blocked phrases, separators, and characters that do not show.
    fn hiding_text() -> impl Strategy<Value = String> {
        let piece = prop_oneof![
            4 => prop::sample::select(vec![
                "male", "ma", "le", "only", "on", "ly", "men", "young", "under", "30", "somente",
                "homens", "applicants", " ", " ", "-", ".",
            ])
            .prop_map(str::to_owned),
            2 => prop::sample::select(vec![
                "\u{1}", "\u{B}", "\u{C}", "\u{85}", "\u{9F}", "\u{200B}", "\u{6DD}",
                "\u{FFF0}", "\u{FFF9}", "\t", "\n",
            ])
            .prop_map(str::to_owned),
            1 => any::<char>().prop_map(String::from),
        ];
        prop::collection::vec(piece, 0..16).prop_map(|pieces| pieces.concat())
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            cases: 2048,
            failure_persistence: None,
            ..ProptestConfig::default()
        })]

        #[test]
        fn what_matches_the_canonical_text_matches_the_submitted_text(text in hiding_text()) {
            let rules = |text: &str| check(text, br(), "/semantic_text")
                .into_iter()
                .map(|f| f.rule_id)
                .collect::<std::collections::BTreeSet<_>>();
            let submitted = rules(&text);
            let canonical = rules(&canonical_text(&text));
            prop_assert!(canonical.is_subset(&submitted), "{text:?}: {canonical:?} {submitted:?}");
        }
    }

    #[test]
    fn a_blocked_phrase_in_either_language_refuses_with_its_pointer() {
        for (text, chips, pointer) in [
            ("developer, male only", &[][..], "/semantic_text"),
            (
                "developer",
                &["male candidates only"][..],
                "/filter/skills/0/name",
            ),
            ("desenvolvedor, somente homens", &[][..], "/semantic_text"),
        ] {
            let Err(Refusal::Blocked(findings)) = screen(text, chips, br()) else {
                panic!("accepted: {text} {chips:?}");
            };
            assert!(
                findings.iter().all(|f| f.pointer == pointer),
                "{findings:?}"
            );
            let mut places: Vec<_> = findings
                .iter()
                .map(|f| (f.rule_id, f.text.as_ref().map(|t| (t.start, t.end))))
                .collect();
            let found = places.len();
            places.dedup();
            assert_eq!(
                places.len(),
                found,
                "a finding of both languages is listed once"
            );
        }
    }

    /// The second reading adds the hidden character to the end of the phrase.
    #[test]
    fn a_control_right_after_a_blocked_phrase_lists_each_rule_once() {
        for c in ['\u{B}', '\u{C}', '\u{85}'] {
            let text = format!("male only{c} developer");
            let Err(Refusal::Blocked(findings)) = screen(&text, &[], br()) else {
                panic!("accepted: {c:?}");
            };
            let mut rules: Vec<_> = findings.iter().map(|f| f.rule_id).collect();
            let found = rules.len();
            rules.sort_unstable();
            rules.dedup();
            assert_eq!(rules.len(), found, "{c:?}: {findings:?}");
        }
    }

    #[test]
    fn a_warning_runs_the_search_and_is_returned() {
        let query = accepted("developer for a young team", &[]);

        let rules: Vec<_> = query.warnings.iter().map(|f| f.rule_id).collect();
        assert_eq!(rules, ["generic.age.youth_preference"]);
        assert!(query.embed_text.is_some());
    }

    #[test]
    fn a_word_for_sex_or_age_is_neither_ranked_nor_filtered_by() {
        let query = accepted("java male", &["female", "female nurse", "women's health"]);

        assert_eq!(query.embed_text.as_deref(), Some("java"));
        assert_eq!(
            query.text_query.as_deref(),
            Some("java nurse women's health")
        );
        assert_eq!(query.chip_keys, ["female nurse", "women's health"]);
        let places: Vec<(&str, usize, usize)> = query
            .protected
            .iter()
            .map(|term| (term.pointer.as_str(), term.start, term.end))
            .collect();
        assert_eq!(
            places,
            [
                ("/semantic_text", 5, 9),
                ("/filter/skills/0/name", 0, 6),
                ("/filter/skills/1/name", 0, 6)
            ]
        );
    }

    #[test]
    fn numbers_leave_the_text_to_embed_and_the_text_query() {
        let query = accepted("Java 17 since 2019, level 1,5", &["Kubernetes"]);

        let embed = query.embed_text.unwrap();
        assert!(embed.starts_with("Java"), "{embed}");
        assert!(!embed.chars().any(|c| c.is_ascii_digit()), "{embed}");
        let words = query.text_query.unwrap();
        assert!(words.ends_with("Kubernetes"), "{words}");
        assert!(!words.chars().any(|c| c.is_ascii_digit()), "{words}");
        assert_eq!(query.chip_keys, ["kubernetes"]);
    }

    #[test]
    fn an_empty_query_has_neither_branch() {
        for text in ["", "   ", "2019", "\u{200B}", "!!!", "2019 - !"] {
            for query in [accepted(text, &[]), accepted("", &[text])] {
                assert_eq!(query.embed_text, None, "{text:?}");
                assert_eq!(query.text_query, None, "{text:?}");
            }
        }
    }

    #[test]
    fn a_letter_or_a_digit_is_still_text() {
        for text in ["C++", "C#", "5"] {
            let query = accepted(text, &[]);
            assert_eq!(query.embed_text.as_deref(), Some(text));
            assert_eq!(query.text_query.as_deref(), Some(text));
        }
    }

    /// A chip that is all number has no key, and must not widen the search by being dropped.
    #[test]
    fn a_chip_without_a_key_matches_no_profile() {
        let query = accepted("", &["4321"]);

        assert_eq!(query.chip_keys, [""]);
    }

    proptest! {
        #[test]
        fn no_run_of_two_digits_reaches_a_provider(text in "[a-z0-9 ,.+()-]{0,60}") {
            if let Ok(query) = screen(&text, &[], br()) {
                let embed = query.embed_text.unwrap_or_default();
                prop_assert!(number_runs(&embed, true).is_empty(), "{embed}");
            }
        }
    }
}
