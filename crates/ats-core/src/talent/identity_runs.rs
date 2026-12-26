//! Identity keys inside recruiter text (talent pool search spec §6.2, revision 2): an email, a
//! LinkedIn profile URL, a person tax ID, or a phone, anywhere in a free text, with the span of
//! the submitted text that wrote it. The I1 normalizers decide what a key is.

use std::ops::Range;

use unicode_normalization::char::canonical_combining_class;
use unicode_properties::{GeneralCategory, UnicodeGeneralCategory as _};

use crate::candidates::identity::{KeyKind, normalize_person_tax_id, normalize_phone};
use crate::country_packs::{CountryCode, CountryPackRegistry, TaxIdSubject};

use super::sanitize::{emails, linkedin_urls};
use super::text::{canonical_text, number_runs};

/// One key found in a text. It holds where, never what.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdentityRun {
    pub kind: KeyKind,
    /// UTF-16 code unit offsets in the submitted text.
    pub start: u32,
    pub end: u32,
}

/// The canonical text and, for each of its bytes, the range of the submitted text behind it.
struct Canonical {
    text: String,
    origin: Vec<Range<usize>>,
}

/// [`canonical_text`] with the way back to `submitted`, read one starter and its marks at a time.
fn canonical_with_origin(submitted: &str) -> Canonical {
    let mut clusters: Vec<Range<usize>> = Vec::new();
    for (at, c) in submitted.char_indices() {
        let end = at + c.len_utf8();
        match clusters.last_mut() {
            Some(last) if canonical_combining_class(c) != 0 || canonical_text_is_empty(c) => {
                last.end = end;
            }
            _ => clusters.push(at..end),
        }
    }
    let mut text = String::new();
    let mut origin = Vec::new();
    for cluster in clusters {
        let written = &submitted[cluster.clone()];
        let part = canonical_text(written);
        // Trailing invisible characters are not part of what wrote the key.
        let visible = written
            .char_indices()
            .filter(|(_, c)| !canonical_text_is_empty(*c))
            .map(|(at, c)| at + c.len_utf8())
            .next_back()
            .unwrap_or_default();
        origin.extend(std::iter::repeat_n(
            cluster.start..cluster.start + visible,
            part.len(),
        ));
        text.push_str(&part);
    }
    let whole = canonical_text(submitted);
    if whole != text {
        // Characters that compose across starters: every span is the whole text.
        origin = vec![0..submitted.len(); whole.len()];
        text = whole;
    }
    Canonical { text, origin }
}

fn canonical_text_is_empty(c: char) -> bool {
    canonical_text(c.encode_utf8(&mut [0; 4])).is_empty()
}

/// The ASCII digit of a decimal digit of any script. Unicode encodes each script's digits as
/// ten consecutive code points from zero.
fn ascii_digit(c: char) -> Option<char> {
    let decimal = |c: char| c.general_category() == GeneralCategory::DecimalNumber;
    if !decimal(c) {
        return None;
    }
    let before = (1..)
        .map_while(|back| char::from_u32(c as u32 - back))
        .take_while(|c| decimal(*c))
        .count();
    char::from_digit(u32::try_from(before % 10).ok()?, 10)
}

/// What a normalizer reads of a number: ASCII digits and punctuation.
fn ascii_number(written: &str) -> String {
    written
        .chars()
        .map(|c| match ascii_digit(c) {
            Some(digit) => digit,
            None if c.general_category() == GeneralCategory::DashPunctuation => '-',
            None if c == '\u{2212}' => '-',
            None if c.is_whitespace() => ' ',
            None => c,
        })
        .collect()
}

/// The kind of key `number` is when it is typed in full.
fn number_kind(number: &str, country: CountryCode) -> Option<KeyKind> {
    let pack = CountryPackRegistry::for_country(country);
    let tax_id = pack.tax_id_kinds(country).iter().any(|kind| {
        kind.subject() == TaxIdSubject::Person
            && normalize_person_tax_id(country, kind.as_str(), number).is_ok()
    });
    if tax_id {
        return Some(KeyKind::TaxId);
    }
    let digits = number.chars().filter(char::is_ascii_digit).count();
    let prefixed = number.trim_start_matches('(');
    let written_as_phone = prefixed.starts_with('+')
        || prefixed.starts_with("00")
        || digits >= 7 && CountryPackRegistry::normalize_postal_code(country, number).is_none();
    (written_as_phone && normalize_phone(number, Some(country)).is_ok()).then_some(KeyKind::Phone)
}

/// The keys inside one number run: the longest stretches of its space-separated parts that are a
/// key, so a key written beside another number is still found.
fn number_keys(run: &str, country: CountryCode) -> Vec<(KeyKind, Range<usize>)> {
    let parts: Vec<Range<usize>> = run
        .split(char::is_whitespace)
        .filter(|part| !part.is_empty())
        .map(|part| {
            let from = part.as_ptr() as usize - run.as_ptr() as usize;
            from..from + part.len()
        })
        .collect();
    let mut found = Vec::new();
    let mut first = 0;
    while first < parts.len() {
        let key = (first..parts.len()).rev().find_map(|last| {
            let range = parts[first].start..parts[last].end;
            number_kind(&ascii_number(&run[range.clone()]), country).map(|kind| (kind, range, last))
        });
        match key {
            Some((kind, range, last)) => {
                found.push((kind, range));
                first = last + 1;
            }
            None => first += 1,
        }
    }
    found
}

/// Every identity key written in `submitted`, read in its canonical form. A national number is
/// read in `country`, the unit's.
pub fn identity_runs(submitted: &str, country: CountryCode) -> Vec<IdentityRun> {
    let canonical = canonical_with_origin(submitted);
    let text = canonical.text.as_str();
    let mut found: Vec<(KeyKind, Range<usize>)> = Vec::new();
    for contact in emails(text) {
        found.push((KeyKind::Email, contact.range));
    }
    for contact in linkedin_urls(text) {
        found.push((KeyKind::LinkedinUrl, contact.range));
    }
    for run in number_runs(text, false) {
        // The digits of an address or a URL are part of it.
        if found
            .iter()
            .any(|(_, range)| range.start < run.end && run.start < range.end)
        {
            continue;
        }
        for (kind, range) in number_keys(&text[run.clone()], country) {
            found.push((kind, run.start + range.start..run.start + range.end));
        }
    }
    found.sort_by_key(|(_, range)| range.start);
    let utf16 =
        |to: usize| u32::try_from(submitted[..to].encode_utf16().count()).unwrap_or(u32::MAX);
    found
        .into_iter()
        .filter_map(|(kind, range)| {
            let origin = canonical.origin.get(range)?;
            Some(IdentityRun {
                kind,
                start: utf16(origin.first()?.start),
                end: utf16(origin.last()?.end),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn br() -> CountryCode {
        CountryCode::parse("BR").unwrap()
    }

    /// The kind and the submitted characters of each run.
    fn read(text: &str) -> Vec<(KeyKind, String)> {
        let units: Vec<u16> = text.encode_utf16().collect();
        identity_runs(text, br())
            .into_iter()
            .map(|run| {
                let span = &units[run.start as usize..run.end as usize];
                (run.kind, String::from_utf16(span).unwrap())
            })
            .collect()
    }

    #[test]
    fn each_kind_of_key_is_found_among_other_words() {
        for (kind, key) in [
            (KeyKind::Email, "jane.q@example.test"),
            (KeyKind::LinkedinUrl, "linkedin.com/in/janeq-sample"),
            (KeyKind::TaxId, "529.982.247-25"),
            (KeyKind::TaxId, "52998224725"),
            (KeyKind::Phone, "+55 11 98765-4321"),
            (KeyKind::Phone, "(11) 98765 4321"),
            (KeyKind::Phone, "+29012"),
        ] {
            let text = format!("java 😀 {key} senior");
            assert_eq!(read(&text), [(kind, key.to_owned())], "{key}");
        }
    }

    /// The run ends at its last digit.
    #[test]
    fn a_short_phone_in_parentheses_is_a_key() {
        for text in ["(+29012)", "(+29012) java"] {
            assert_eq!(
                read(text),
                [(KeyKind::Phone, "(+29012".to_owned())],
                "{text}"
            );
        }
    }

    #[test]
    fn a_key_beside_another_number_is_still_found() {
        assert_eq!(
            read("529.982.247-25 2019"),
            [(KeyKind::TaxId, "529.982.247-25".to_owned())]
        );
    }

    #[test]
    fn years_versions_short_numbers_and_postal_codes_are_no_key() {
        for text in [
            "Java 17 since 2019",
            "C++11, 5 years",
            "01310-100",
            "near 01310100",
            "1234",
        ] {
            assert_eq!(read(text), [], "{text}");
        }
    }

    /// The rule of §6.2 as written: eight digits that `normalize_phone` accepts and that are no
    /// postal code read as a phone, also when they were meant as two years.
    #[test]
    fn a_year_range_reads_as_a_phone() {
        assert_eq!(
            read("2019 - 2023"),
            [(KeyKind::Phone, "2019 - 2023".to_owned())]
        );
    }

    #[test]
    fn invisible_and_fullwidth_characters_do_not_hide_a_key() {
        for (kind, key) in [
            (KeyKind::Email, "jane\u{200B}@exa\u{AD}mple.test"),
            (KeyKind::Phone, "+55\u{2060} 11 ９８７６５-4321"),
            (KeyKind::TaxId, "529.982.\u{200B}247-25"),
        ] {
            let text = format!("x \u{200B}{key}\u{200B} y");
            assert_eq!(read(&text), [(kind, key.to_owned())], "{key:?}");
        }
    }

    #[test]
    fn digits_of_another_script_are_read_as_digits() {
        assert_eq!(ascii_digit('٧'), Some('7'));
        assert_eq!(ascii_digit('७'), Some('7'));
        assert_eq!(ascii_digit('a'), None);
    }

    proptest! {
        #[test]
        fn a_span_is_always_inside_the_submitted_text(text in "\\PC{0,60}") {
            let length = text.encode_utf16().count();
            for run in identity_runs(&text, br()) {
                prop_assert!(run.start <= run.end);
                prop_assert!(run.end as usize <= length);
            }
        }
    }
}
