//! What the talent pool reads of a free text (talent pool search spec §6.2, revision 2): the
//! canonical form, and the number runs.

use std::ops::Range;

use unicode_normalization::UnicodeNormalization;
use unicode_properties::{GeneralCategory, UnicodeGeneralCategory};

/// `text` without the characters the gateway's `sanitize` removes and without any other format or
/// default-ignorable character, in NFKC. This is what is scanned, indexed and sent: a provider
/// receives it unchanged.
pub fn canonical_text(text: &str) -> String {
    let visible: String = text.chars().filter(|c| !is_invisible(*c)).collect();
    visible.nfkc().filter(|c| !is_invisible(*c)).collect()
}

fn is_invisible(c: char) -> bool {
    crate::ai::sanitize::is_removed(c)
        || c.general_category() == GeneralCategory::Format
        // `Default_Ignorable_Code_Point` characters that are not `Cf`.
        || matches!(
            c,
            '\u{034F}'
                | '\u{115F}'..='\u{1160}'
                | '\u{17B4}'..='\u{17B5}'
                | '\u{180B}'..='\u{180F}'
                | '\u{2065}'
                | '\u{3164}'
                | '\u{FE00}'..='\u{FE0F}'
                | '\u{FFA0}'
                | '\u{FFF0}'..='\u{FFF8}'
                | '\u{E0000}'..='\u{E0FFF}'
        )
}

fn is_digit(c: char) -> bool {
    c.general_category() == GeneralCategory::DecimalNumber
}

fn is_separator(c: char) -> bool {
    c.is_whitespace()
        || matches!(c, '.' | '(' | ')' | '\u{2212}')
        || c.general_category() == GeneralCategory::DashPunctuation
}

/// The number runs of a canonical text, as byte ranges: two or more digits (of any script) with
/// the separators between them, a leading `+` or `(` included. `comma` also joins digits across a
/// `,`, as provider-bound recruiter text needs.
pub fn number_runs(text: &str, comma: bool) -> Vec<Range<usize>> {
    let mut runs = Vec::new();
    let mut chars = text.char_indices().peekable();
    while let Some((first, c)) = chars.next() {
        if !is_digit(c) {
            continue;
        }
        let mut digits = 1;
        let mut end = first + c.len_utf8();
        while let Some(&(at, next)) = chars.peek() {
            if is_digit(next) {
                digits += 1;
                end = at + next.len_utf8();
            } else if !(is_separator(next) || comma && next == ',') {
                break;
            }
            chars.next();
        }
        if digits >= 2 {
            runs.push(leading(text, first)..end);
        }
    }
    runs
}

/// Where the run that starts at the digit at `first` begins: its `(` and `+` included. A `+` that
/// follows another one is part of a name (`C++11`).
fn leading(text: &str, first: usize) -> usize {
    let mut head = &text[..first];
    head = head.strip_suffix('(').unwrap_or(head);
    if let Some(before) = head.strip_suffix('+')
        && !before.ends_with('+')
    {
        head = before;
    }
    head.strip_suffix('(').unwrap_or(head).len()
}

/// `text` with every range replaced by one space, so the words around it stay apart. The ranges
/// are in order and do not overlap.
pub(super) fn without(text: &str, ranges: &[Range<usize>]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut kept_to = 0;
    for range in ranges {
        out.push_str(&text[kept_to..range.start]);
        out.push(' ');
        kept_to = range.end;
    }
    out.push_str(&text[kept_to..]);
    out
}

/// `text` with every range replaced by as many spaces as it has UTF-16 units, so that what
/// follows keeps its offsets. The ranges are in order and do not overlap.
pub(super) fn blank(text: &str, ranges: &[Range<usize>]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut kept_to = 0;
    for range in ranges {
        out.push_str(&text[kept_to..range.start]);
        out.extend(text[range.clone()].encode_utf16().map(|_| ' '));
        kept_to = range.end;
    }
    out.push_str(&text[kept_to..]);
    out
}

/// A canonical text with every number run removed, rule (b) of the sanitized profile.
pub(super) fn without_numbers(text: &str) -> String {
    without(text, &number_runs(text, false))
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn invisible_and_compatibility_characters_are_read_as_what_they_show() {
        assert_eq!(
            canonical_text("a\u{200B}b\u{AD}c\u{2060}d\u{2062}e\u{FE0F}f ５５＠ｘ"),
            "abcdef 55@x"
        );
    }

    #[test]
    fn a_run_of_two_or_more_digits_goes_with_its_separators() {
        for (text, left) in [
            ("call +55 (11) 98765-4321 now", "call   now"),
            ("(11) 98765 4321", " "),
            ("cpf 529.982.247-25.", "cpf  ."),
            ("2019 – 2023", " "),
            ("Java 17 and C++11", "Java   and C++ "),
            ("level 3, floor b 7", "level 3, floor b 7"),
            ("٠١٢٣", " "),
            ("1,5", "1,5"),
        ] {
            assert_eq!(without_numbers(text), left, "{text}");
        }
        assert_eq!(number_runs("1,5", true).first(), Some(&(0..3)));
    }

    proptest! {
        #[test]
        fn no_two_digits_are_left_next_to_separators(text in "[0-9a-z +().,\\-\n]{0,60}") {
            let left = without_numbers(&canonical_text(&text));
            prop_assert!(number_runs(&left, false).is_empty(), "{left:?}");
        }

        #[test]
        fn the_canonical_form_is_stable(text in any::<String>()) {
            let once = canonical_text(&text);
            prop_assert_eq!(canonical_text(&once), once.clone());
            prop_assert_eq!(crate::ai::sanitize::sanitize(&once, usize::MAX).text,
                crate::ai::sanitize::sanitize(&canonical_text(&once), usize::MAX).text);
        }
    }
}
