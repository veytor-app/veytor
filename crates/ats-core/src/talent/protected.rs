//! Single words for sex or age in a search (talent pool search spec §7.2). The guardrail matches
//! phrases, so a word alone gives it no finding, while the full-text branch would rank a resume
//! that states it. Such a word is left out of what is ranked, and the recruiter is told.

use std::ops::Range;
use std::sync::LazyLock;

use crate::country_packs::{PROTECTED_SEARCH_TERMS, RuleCategory};
use crate::jobs::guardrail::matcher::{PhraseToken, matches_at, phrase_tokens, words};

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

/// The words of `text` that are not ranked by, in order.
pub fn protected_terms(text: &str) -> Vec<ProtectedTerm> {
    let words = words(text);
    let mut kept = vec![false; words.len()];
    for phrase in &TERMS.kept {
        for at in 0..words.len() {
            if matches_at(phrase, &words, at) {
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
                .find(|(_, term)| matches_at(term, &words, at))?;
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

/// Whether a skill chip `name` is made only of those words: it is then not searched by.
pub fn only_protected_terms(name: &str) -> bool {
    without_protected_terms(name).is_empty()
}

/// `text` with those words left as spaces, its offsets kept.
pub(super) fn blank_protected_terms(text: &str) -> String {
    let ranges: Vec<Range<usize>> = protected_terms(text)
        .into_iter()
        .map(|term| term.bytes)
        .collect();
    super::text::blank(text, &ranges)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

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
    fn a_text_of_only_such_words_is_left_empty() {
        assert_eq!(without_protected_terms("male, young"), "");
        assert_eq!(without_protected_terms("nurse male"), "nurse");
        assert_eq!(without_protected_terms("C++ / C#"), "C++ / C#");
    }

    proptest! {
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
