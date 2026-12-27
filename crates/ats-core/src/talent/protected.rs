//! Single words for sex or age in a search (talent pool search spec §7.2). The guardrail matches
//! phrases, so a word alone gives it no finding, while the full-text branch would rank a resume
//! that states it. Such a word is left out of what is ranked, and the recruiter is told.

use std::ops::Range;
use std::sync::LazyLock;

use crate::country_packs::{PROTECTED_SEARCH_TERMS, RuleCategory};
use crate::jobs::guardrail::matcher::{PhraseToken, Word, matches_at, phrase_tokens, words};

use super::text::{canonical_text, without_numbers};

/// The finding's rule ID and code.
pub const PROTECTED_TERM: &str = "talent_search.protected_term";

/// One such word of a text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtectedTerm {
    /// The JSON pointer of the field that holds it; empty until a caller sets it.
    pub pointer: String,
    pub category: RuleCategory,
    /// UTF-16 code unit offsets in the text.
    pub start: usize,
    pub end: usize,
    pub excerpt: String,
    bytes: Range<usize>,
}

impl ProtectedTerm {
    /// The same word, found in the field at `pointer`.
    #[must_use]
    pub fn in_field(self, pointer: &str) -> Self {
        Self {
            pointer: pointer.to_owned(),
            ..self
        }
    }
}

struct Terms {
    listed: Vec<(RuleCategory, Vec<PhraseToken>)>,
    kept: Vec<Vec<PhraseToken>>,
}

static TERMS: LazyLock<Terms> = LazyLock::new(|| {
    let mut terms = Terms {
        listed: Vec::new(),
        kept: Vec::new(),
    };
    for line in PROTECTED_SEARCH_TERMS.lines() {
        let Some((kind, phrase)) = line.split_once('\t') else {
            continue;
        };
        let tokens = phrase_tokens(phrase);
        match kind {
            "sex" => terms.listed.push((RuleCategory::SexOrGender, tokens)),
            "age" => terms.listed.push((RuleCategory::Age, tokens)),
            // A test holds the file to these three kinds.
            _ => terms.kept.push(tokens),
        }
    }
    terms
});

#[cfg(test)]
thread_local! {
    /// How many times a listed or kept phrase was tried at a word.
    static COMPARISONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn tried_at(phrase: &[PhraseToken], words: &[Word], at: usize) -> bool {
    #[cfg(test)]
    COMPARISONS.set(COMPARISONS.get() + 1);
    matches_at(phrase, words, at)
}

/// The words of `text` that are not ranked by, in order.
pub fn protected_terms(text: &str) -> Vec<ProtectedTerm> {
    let words = words(text);
    let mut kept = vec![false; words.len()];
    for phrase in &TERMS.kept {
        for at in 0..words.len() {
            if tried_at(phrase, &words, at) {
                kept[at..at + phrase.len()].fill(true);
            }
        }
    }
    (0..words.len())
        .filter(|at| !kept[*at])
        .filter_map(|at| {
            let (category, _) = TERMS
                .listed
                .iter()
                .find(|(_, term)| tried_at(term, &words, at))?;
            let word = &words[at];
            Some(ProtectedTerm {
                pointer: String::new(),
                category: *category,
                start: word.start_utf16,
                end: word.end_utf16,
                excerpt: text[word.start_byte..word.end_byte].to_owned(),
                bytes: word.start_byte..word.end_byte,
            })
        })
        .collect()
}

/// `text` without those words; empty when no other word is left.
pub fn without_protected_terms(text: &str) -> String {
    let found = protected_terms(text);
    if found.is_empty() {
        return text.to_owned();
    }
    let ranges: Vec<Range<usize>> = found.into_iter().map(|term| term.bytes).collect();
    let rest = super::text::without(text, &ranges);
    if words(&rest).is_empty() {
        String::new()
    } else {
        rest.trim().to_owned()
    }
}

/// Whether a skill chip `name` is made only of those words: it is then not searched by. It is
/// judged by the text its skill key is made of (canonical, without number runs), and a word of
/// digits left in it is not another word.
pub fn only_protected_terms(name: &str) -> bool {
    let read = without_numbers(&canonical_text(name));
    if protected_terms(&read).is_empty() {
        return name.is_empty();
    }
    let rest = without_protected_terms(&read);
    words(&rest).iter().all(|word| {
        rest[word.start_byte..word.end_byte]
            .chars()
            .all(char::is_numeric)
    })
}

/// The words to report for a skill chip, or for a query that may hold only such words: those of
/// `name` as typed. When none is found there and yet [`only_protected_terms`] leaves it out,
/// the whole of `name` is reported.
pub fn chip_terms(name: &str) -> Vec<ProtectedTerm> {
    let typed = protected_terms(name);
    if !typed.is_empty() || !only_protected_terms(name) {
        return typed;
    }
    protected_terms(&without_numbers(&canonical_text(name)))
        .first()
        .map(|term| ProtectedTerm {
            start: 0,
            end: name.encode_utf16().count(),
            excerpt: name.to_owned(),
            bytes: 0..name.len(),
            ..term.clone()
        })
        .into_iter()
        .collect()
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::talent::skills::skill_key;

    fn found(text: &str) -> Vec<(String, RuleCategory)> {
        protected_terms(text)
            .into_iter()
            .map(|term| (term.excerpt, term.category))
            .collect()
    }

    #[test]
    fn every_line_of_the_list_is_read() {
        for line in PROTECTED_SEARCH_TERMS
            .lines()
            .filter(|line| !line.starts_with('#'))
        {
            let (kind, phrase) = line.split_once('\t').expect("two columns");
            assert!(["sex", "age", "keep"].contains(&kind), "{line}");
            assert!(!phrase_tokens(phrase).is_empty(), "{line}");
            if kind != "keep" {
                assert_eq!(phrase_tokens(phrase).len(), 1, "{line}");
            }
        }
    }

    #[test]
    fn words_of_both_languages_are_found_whatever_their_case_and_accents() {
        use RuleCategory::{Age, SexOrGender};

        for (text, word, category) in [
            ("java MALE", "MALE", SexOrGender),
            ("sexo masculino", "masculino", SexOrGender),
            ("Mulheres em dados", "Mulheres", SexOrGender),
            ("young developer", "young", Age),
            ("desenvolvedor jóvem", "jóvem", Age),
            ("idosos", "idosos", Age),
        ] {
            assert_eq!(found(text), [(word.to_owned(), category)], "{text}");
        }
        assert!(found("manager of Manaus, maleable youngster").is_empty());
    }

    #[test]
    fn a_word_stays_inside_an_excepted_phrase_only() {
        for text in [
            "women's health",
            "Men\u{2019}s fashion buyer",
            "saude da mulher",
            "programa Jovem Aprendiz",
        ] {
            assert!(found(text).is_empty(), "{text}");
        }
        assert_eq!(found("women's health for women").len(), 1);
    }

    #[test]
    fn plurals_and_other_forms_are_found_with_their_category_and_span() {
        use RuleCategory::{Age, SexOrGender};

        for (word, category) in [
            ("males", SexOrGender),
            ("females", SexOrGender),
            ("mans", SexOrGender),
            ("mens", SexOrGender),
            ("womans", SexOrGender),
            ("womens", SexOrGender),
            ("manly", SexOrGender),
            ("womanly", SexOrGender),
            ("masculine", SexOrGender),
            ("feminine", SexOrGender),
            ("younger", Age),
        ] {
            for typed in [word.to_owned(), word.to_uppercase()] {
                let text = format!("java {typed} nurse");
                let terms = protected_terms(&text);

                assert_eq!(found(&text), [(typed.clone(), category)], "{text}");
                assert_eq!(
                    (terms[0].start, terms[0].end),
                    (5, 5 + typed.len()),
                    "{text}"
                );
            }
        }
    }

    #[test]
    fn the_words_of_a_job_stay() {
        for text in [
            "womens health",
            "mens health",
            "womens fashion",
            "mens fashion",
            "feminine hygiene",
            "youth worker",
            "elder care",
            "manned guarding",
            "home care",
            "engineer Le Mans",
        ] {
            assert!(found(text).is_empty(), "{text}");
            assert_eq!(without_protected_terms(text), text);
        }
    }

    #[test]
    fn a_text_of_only_such_words_is_left_empty() {
        assert_eq!(without_protected_terms("male, young"), "");
        assert_eq!(without_protected_terms("nurse male"), "nurse");
        assert_eq!(without_protected_terms("C++ / C#"), "C++ / C#");
    }

    #[test]
    fn numbers_and_removed_controls_do_not_make_a_chip_another_word() {
        for chip in [
            "female 30",
            "female30",
            "30 female",
            "female 3",
            "young, 25-30",
            "mulheres 2024",
            "fem\u{B}ale",
            "fem\u{C}ale",
            "fem\u{85}ale",
        ] {
            assert!(only_protected_terms(chip), "{chip:?}");
            let terms = chip_terms(chip);
            assert!(!terms.is_empty(), "{chip:?}");
            for term in terms {
                assert!(term.end <= chip.encode_utf16().count(), "{chip:?}");
            }
        }
        for chip in [
            "female nurse 30",
            "women's health 24",
            "jovem aprendiz 2024",
            "Java 17",
            "C++11",
            "2024",
            "3",
            "---",
        ] {
            assert!(!only_protected_terms(chip), "{chip:?}");
        }
    }

    #[test]
    fn the_work_of_a_long_text_of_listed_words_is_linear() {
        let phrases = TERMS.kept.len() + TERMS.listed.len();
        for word in ["male ", "idosas ", "women's ", "le mans "] {
            let text = word.repeat(100_000 / word.len());
            let count = words(&text).len();
            COMPARISONS.set(0);

            without_protected_terms(&text);

            let made = COMPARISONS.get();
            assert!(made > 0 && made <= count * phrases, "{word}: {made}");
        }
    }

    #[test]
    fn a_word_not_found_as_typed_is_reported_over_the_whole_name() {
        let terms = chip_terms("young30");

        assert_eq!(terms.len(), 1);
        assert_eq!((terms[0].start, terms[0].end), (0, 7));
        assert_eq!(terms[0].excerpt, "young30");
        assert_eq!(terms[0].category, RuleCategory::Age);
    }

    proptest! {
        #[test]
        fn a_chip_that_is_kept_has_no_key_of_only_listed_words(
            parts in prop::collection::vec(
                prop::sample::select(vec![
                    "male", "female", "young", "jovem", "3", "30", " ", ",", "-", "/", "(", ")",
                    ".", "\u{B}", "\u{C}", "\u{85}",
                ]),
                0..8,
            ),
        ) {
            let chip = parts.concat();
            if !only_protected_terms(&chip) && let Some(key) = skill_key(&chip) {
                let words: Vec<&str> = key
                    .split(|c: char| !c.is_alphanumeric())
                    .filter(|word| !word.chars().all(char::is_numeric))
                    .collect();
                prop_assert!(
                    words.is_empty()
                        || !words
                            .iter()
                            .all(|word| ["male", "female", "young", "jovem"].contains(word)),
                    "{chip:?}: {key}"
                );
            }
        }

        #[test]
        fn nothing_listed_is_left(
            parts in prop::collection::vec(
                prop::sample::select(vec!["java", "male", "Jovem", "women's", "health", ",", "-"]),
                0..8,
            ),
        ) {
            let rest = without_protected_terms(&parts.join(" "));
            let left = found(&rest);
            // An excepted phrase can lose its second word only, never gain a listed one.
            prop_assert!(left.is_empty(), "{rest}: {left:?}");
        }
    }
}
