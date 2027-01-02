//! Keyword search within one interview (spec §7.3, ADR 0026 A1).

use std::collections::HashSet;

use unicode_normalization::UnicodeNormalization;
use unicode_properties::{GeneralCategory, UnicodeGeneralCategory};

use super::Segment;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("search.empty")]
    Empty,
    #[error("search.too_long")]
    TooLong,
    #[error("search.too_many_words")]
    TooManyWords,
}

fn fold(character: char) -> impl Iterator<Item = char> {
    std::iter::once(character)
        .nfd()
        .filter(|c| c.general_category() != GeneralCategory::NonspacingMark)
        .flat_map(char::to_lowercase)
}

fn is_word_character(c: char) -> bool {
    matches!(
        c.general_category(),
        GeneralCategory::UppercaseLetter
            | GeneralCategory::LowercaseLetter
            | GeneralCategory::TitlecaseLetter
            | GeneralCategory::ModifierLetter
            | GeneralCategory::OtherLetter
            | GeneralCategory::DecimalNumber
    )
}

/// Split on punctuation and whitespace after folding accents and case.
pub fn words(text: &str) -> Vec<String> {
    let folded: String = text.chars().flat_map(fold).collect();
    folded
        .split(|c| !is_word_character(c))
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Distinct lexemes for array_to_tsvector. A 64-character query word can
/// expand to at most 256 characters after decomposition (ADR 0026 A1).
pub fn index_words(text: &str) -> Vec<String> {
    let mut lexemes = words(text);
    lexemes.retain(|word| word.chars().count() <= 256);
    lexemes.sort_unstable();
    lexemes.dedup();
    lexemes
}

fn validate_query(text: &str) -> Result<(), Error> {
    if text.chars().count() > 200 {
        return Err(Error::TooLong);
    }
    // A dropped mark does not break a word. Count a decomposed letter once,
    // even when it contributes several folded characters.
    let mut length = 0;
    for original in text.chars() {
        let mut counted = false;
        for character in fold(original) {
            if !is_word_character(character) {
                length = 0;
                counted = false;
            } else if !counted {
                length += 1;
                if length > 64 {
                    return Err(Error::TooLong);
                }
                counted = true;
            }
        }
    }
    Ok(())
}

/// A bound tsquery value. Only letters and decimal digits can enter a quoted lexeme.
pub fn query(text: &str) -> Result<String, Error> {
    validate_query(text)?;
    let terms = words(text);
    if terms.is_empty() {
        return Err(Error::Empty);
    }
    if terms.len() > 10 {
        return Err(Error::TooManyWords);
    }
    Ok(terms
        .iter()
        .map(|word| format!("'{word}'"))
        .collect::<Vec<_>>()
        .join(" & "))
}

// Independent scanner for the differential test. Only single-character folding
// is shared with the index path.
fn scan(text: &str) -> Vec<String> {
    let mut result = Vec::new();
    let mut current = String::new();
    for c in text.chars().flat_map(fold) {
        if c.general_category_group() == unicode_properties::GeneralCategoryGroup::Letter
            || c.general_category() == GeneralCategory::DecimalNumber
        {
            current.push(c);
        } else if !current.is_empty() {
            result.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        result.push(current);
    }
    result
}

/// Direct reference for checking the database's results in transcript order.
pub fn linear_matches(segments: &[Segment], text: &str) -> Result<Vec<u32>, Error> {
    validate_query(text)?;
    let terms = scan(text);
    if terms.is_empty() {
        return Err(Error::Empty);
    }
    if terms.len() > 10 {
        return Err(Error::TooManyWords);
    }
    Ok(segments
        .iter()
        .filter_map(|segment| {
            let present: HashSet<_> = scan(&segment.text).into_iter().collect();
            terms
                .iter()
                .all(|term| present.contains(term))
                .then_some(segment.segment_id)
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::interviews::Speaker;

    fn segment(id: u32, text: &str) -> Segment {
        Segment {
            segment_id: id,
            speaker: Speaker::Candidate,
            start_ms: 0,
            end_ms: 1,
            text: text.to_owned(),
        }
    }

    #[test]
    fn whole_words_match_within_a_segment_in_transcript_order() {
        let segments = [
            segment(9, "CAF\u{c9}-42"),
            segment(4, "cafeteria 42"),
            segment(7, "cafe"),
            segment(2, "42 cafe\u{301}"),
        ];
        assert_eq!(words("CAF\u{c9}-42"), ["cafe", "42"]);
        assert_eq!(linear_matches(&segments, "42 Cafe").unwrap(), [9, 2]);
        assert_eq!(query("42 Cafe").unwrap(), "'42' & 'cafe'");
    }

    #[test]
    fn query_limits_are_checked_before_search() {
        assert_eq!(query("..."), Err(Error::Empty));
        assert_eq!(query(&"a".repeat(65)), Err(Error::TooLong));
        assert_eq!(query(&"a ".repeat(11)), Err(Error::TooManyWords));
        assert_eq!(query(&format!("{}a", " ".repeat(200))), Err(Error::TooLong));
        assert!(query(&"a".repeat(64)).is_ok());
        assert!(query(&"a ".repeat(10)).is_ok());
        assert!(query(&format!("{}a", " ".repeat(199))).is_ok());
    }

    #[test]
    fn index_discards_only_words_too_long_to_match() {
        let longest = "a".repeat(256);
        let text = format!("{longest} {longest}a short short");
        assert_eq!(index_words(&text), [longest, "short".to_owned()]);
    }
}
