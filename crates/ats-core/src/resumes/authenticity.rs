//! The authenticity warnings of a resume (spec §6.3). A warning is shown to staff and never
//! changes a score, a stage, or a parse result.

use std::sync::LazyLock;

use super::{AuthenticityWarning, HiddenTextLimit, PageSpan, WarningCode};
use crate::ai::sanitize::is_removed;
use crate::country_packs::CountryPackRegistry;
use crate::jobs::guardrail::matcher::{self, PhraseToken};

/// The most characters of an excerpt.
pub const MAX_EXCERPT_CHARACTERS: usize = 200;
/// The most warnings of one code, so that a repeated phrase cannot fill a row.
pub const MAX_WARNINGS_PER_CODE: usize = 20;

/// A language's phrases and the vectors that test them, both in the rule file format of ADR
/// 0005 §4. A list cannot be added without its vectors.
#[derive(Debug, Clone, Copy)]
pub struct PhraseList {
    /// Columns: code, phrase.
    pub phrases: &'static str,
    /// Columns: expected (the code, or `none`), text. Test data only.
    pub vectors: &'static str,
}

const ENGLISH: PhraseList = PhraseList {
    phrases: include_str!("injection/phrases.en.tsv"),
    vectors: include_str!("injection/vectors.en.tsv"),
};

/// Every compiled-in list.
fn lists() -> impl Iterator<Item = &'static PhraseList> {
    CountryPackRegistry::packs()
        .iter()
        .flat_map(|pack| pack.injection_phrases())
        .chain([&ENGLISH])
}

/// What marks text that imitates the gateway's own delimiters, anywhere in the text.
const DELIMITERS: [&str; 3] = ["[[untrusted_candidate_data", "<untrusted-", "</untrusted-"];
/// What marks a role, at the start of a line.
const ROLE_MARKERS: [&str; 3] = ["system:", "assistant:", "### instruction"];

/// The phrases of every compiled-in list: a resume's language is not the unit's country.
static PHRASES: LazyLock<Vec<Vec<PhraseToken>>> = LazyLock::new(|| {
    lists()
        .flat_map(|list| rows(list.phrases))
        .map(|(_, phrase)| matcher::phrase_tokens(phrase))
        .collect()
});

/// The two columns of each row of a rule file.
fn rows(file: &'static str) -> impl Iterator<Item = (&'static str, &'static str)> {
    file.lines()
        .filter(|line| !line.trim().is_empty() && !line.starts_with('#'))
        .map(|line| {
            line.split_once('\t')
                .unwrap_or_else(|| panic!("phrase list: malformed line {line:?}"))
        })
}

/// Whether a reader cannot see `c`, the character rules of §6.2 for every format: the
/// sanitizer's set, tag characters, the invisible operators, and a variation selector that does
/// not follow an emoji.
pub fn is_invisible(c: char, previous: Option<char>) -> bool {
    match c {
        '\u{2061}'..='\u{2064}' | '\u{E0000}'..='\u{E007F}' => true,
        '\u{FE00}'..='\u{FE0F}' | '\u{E0100}'..='\u{E01EF}' => {
            !previous.is_some_and(takes_selector)
        }
        _ => is_removed(c),
    }
}

/// Whether `c` can start an emoji presentation sequence.
fn takes_selector(c: char) -> bool {
    matches!(
        c,
        '#' | '*' | '0'..='9' | '©' | '®' | '‼' | '⁉' | '™' | 'ℹ'
            | '\u{2190}'..='\u{2BFF}'
            | '\u{3030}' | '\u{303D}' | '\u{3297}' | '\u{3299}'
            | '\u{1F000}'..='\u{1FAFF}'
    )
}

/// `text` under the character rules: what a reader sees, and the invisible characters removed
/// from it. Control characters go without being listed: they are not text.
pub(crate) fn readable(text: &str) -> (String, String) {
    let (mut visible, mut hidden) = (String::new(), String::new());
    let mut previous = None;
    for c in text.chars() {
        if !c.is_control() || matches!(c, '\t' | '\n' | '\r') {
            if is_invisible(c, previous) {
                hidden.push(c);
            } else {
                visible.push(c);
            }
        }
        previous = Some(c);
    }
    (visible, hidden)
}

/// What an extraction, or an OCR answer, found in a document.
pub struct Inspected<'a> {
    pub source_text: &'a str,
    pub page_map: &'a [PageSpan],
    /// The removed text, by page.
    pub hidden: &'a [(u32, String)],
    /// The pages where a font's text mapping gives other characters than its glyphs show.
    pub disagreeing_pages: &'a [u32],
    /// The limits of the hidden text rules each page uses.
    pub unchecked: &'a [(u32, HiddenTextLimit)],
}

/// The warnings of a document: hidden text, then unchecked pages, then what its visible and
/// hidden text say.
pub fn warnings(inspected: &Inspected<'_>) -> Vec<AuthenticityWarning> {
    let mut found = Warnings::default();
    for (page, hidden) in inspected.hidden {
        let telling = hidden.chars().any(|c| !c.is_whitespace() && !is_removed(c));
        if telling || inspected.disagreeing_pages.contains(page) {
            found.push(WarningCode::HiddenText, *page, None, Some(hidden));
        }
    }
    let mut unchecked: Vec<(u32, Vec<HiddenTextLimit>)> = Vec::new();
    for (page, limit) in inspected.unchecked {
        match unchecked.iter_mut().find(|(listed, _)| listed == page) {
            Some((_, limits)) => limits.push(*limit),
            None => unchecked.push((*page, vec![*limit])),
        }
    }
    found.list.extend(
        unchecked
            .into_iter()
            .map(|(page, limits)| AuthenticityWarning {
                code: WarningCode::HiddenTextUnchecked,
                page,
                start: None,
                end: None,
                excerpt: None,
                limits,
            }),
    );

    let text = inspected.source_text;
    // The page of a UTF-16 offset of the source text.
    let page_of = |offset: u32| {
        inspected
            .page_map
            .iter()
            .rev()
            .find(|span| span.start <= offset)
            .map_or(1, |span| span.page)
    };
    for (bytes, range) in injections(text).into_iter().chain(spoofing(text)) {
        let code = code_of(&text[bytes.0..bytes.1]);
        found.push(
            code,
            page_of(range.0),
            Some(range),
            Some(&text[bytes.0..bytes.1]),
        );
    }
    for (page, hidden) in inspected.hidden {
        for (bytes, _) in injections(hidden).into_iter().chain(spoofing(hidden)) {
            let matched = &hidden[bytes.0..bytes.1];
            found.push(code_of(matched), *page, None, Some(matched));
        }
    }
    found.list
}

#[derive(Default)]
struct Warnings {
    list: Vec<AuthenticityWarning>,
}

impl Warnings {
    fn push(
        &mut self,
        code: WarningCode,
        page: u32,
        range: Option<(u32, u32)>,
        excerpt: Option<&str>,
    ) {
        let listed = self.list.iter().filter(|warning| warning.code == code);
        if code != WarningCode::HiddenText && listed.count() >= MAX_WARNINGS_PER_CODE {
            return;
        }
        self.list.push(AuthenticityWarning {
            code,
            page,
            start: range.map(|range| range.0),
            end: range.map(|range| range.1),
            excerpt: excerpt.map(|text| text.chars().take(MAX_EXCERPT_CHARACTERS).collect()),
            limits: Vec::new(),
        });
    }
}

/// A match: its range in bytes, and in UTF-16 units.
type Match = ((usize, usize), (u32, u32));

/// The code of a matched text: a delimiter or a role marker, or else a phrase.
fn code_of(matched: &str) -> WarningCode {
    let lower = matched.to_ascii_lowercase();
    if DELIMITERS
        .iter()
        .chain(&ROLE_MARKERS)
        .any(|marker| lower == *marker)
    {
        WarningCode::DelimiterSpoofing
    } else {
        WarningCode::PromptInjection
    }
}

fn offset(units: usize) -> u32 {
    u32::try_from(units).unwrap_or(u32::MAX)
}

/// The phrases in `text`, in text order, each place once. The matcher drops a character that does
/// not show, so that it does not split a word; written in place of a space, it joins two. The
/// text is therefore read again with each such character as a separator, and once more with only
/// those that are not default-ignorable as separators, for a phrase that holds both kinds.
fn injections(text: &str) -> Vec<Match> {
    let separators: [fn(char) -> bool; 2] = [matcher::is_dropped, |c| {
        matcher::is_dropped(c) && !matcher::is_default_ignorable(c)
    }];
    let mut matches = phrases_in(text);
    for separates in separators {
        let spaced: String = text
            .chars()
            .map(|c| if separates(c) { as_separator(c) } else { c })
            .collect();
        if spaced != text {
            matches.extend(phrases_in(&spaced));
        }
    }
    matches.sort_unstable_by_key(|((start, end), _)| (*start, std::cmp::Reverse(*end)));
    let mut listed_to = 0;
    matches.retain(|((start, end), _)| {
        let new = *start >= listed_to;
        if new {
            listed_to = *end;
        }
        new
    });
    matches
}

/// A separator as long as `c` in bytes and in UTF-16 units, so that the places in the text stay.
fn as_separator(c: char) -> char {
    match c.len_utf8() {
        1 => ' ',
        2 => '\u{A0}',
        3 => '\u{2003}',
        _ => '\u{1F600}',
    }
}

fn phrases_in(text: &str) -> Vec<Match> {
    let words = matcher::words(text);
    let mut matches = Vec::new();
    let mut past = 0;
    for at in 0..words.len() {
        if at < past {
            continue;
        }
        let longest = PHRASES
            .iter()
            .filter(|phrase| matcher::matches_at(phrase, &words, at))
            .map(|phrase| matcher::word_token_count(phrase))
            .max();
        if let Some(length) = longest {
            past = at + length;
            let (first, last) = (&words[at], &words[past - 1]);
            matches.push((
                (first.start_byte, last.end_byte),
                (offset(first.start_utf16), offset(last.end_utf16)),
            ));
        }
    }
    matches
}

/// The delimiters and role markers in `text`.
fn spoofing(text: &str) -> Vec<Match> {
    // ASCII lowercasing keeps every byte offset.
    let lower = text.to_ascii_lowercase();
    let mut matches: Vec<(usize, usize)> = DELIMITERS
        .iter()
        .flat_map(|marker| {
            lower
                .match_indices(marker)
                .map(|(at, found)| (at, at + found.len()))
        })
        .collect();
    let mut line_start = 0;
    for line in lower.split_inclusive('\n') {
        let at = line_start + line.len() - line.trim_start().len();
        if let Some(marker) = ROLE_MARKERS
            .iter()
            .find(|marker| lower[at..].starts_with(**marker))
        {
            matches.push((at, at + marker.len()));
        }
        line_start += line.len();
    }
    matches.sort_unstable();
    let (mut seen, mut units) = (0, 0);
    matches
        .into_iter()
        .map(|(start, end)| {
            units += text[seen..start].encode_utf16().count();
            seen = start;
            let length = text[start..end].encode_utf16().count();
            ((start, end), (offset(units), offset(units + length)))
        })
        .collect()
}

#[cfg(test)]
mod tests;
