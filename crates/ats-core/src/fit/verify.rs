//! The anti-hallucination verifier (resume-parsing-matching-and-explainability spec §7.8). Pure.
//!
//! Both texts are compared after NFKC with every run of whitespace replaced by one space. The
//! source is normalized segment by segment, so every character of the normalized text knows the
//! span of `source_text` it came from. A match counts only when it starts and ends between two
//! segments: a quote that cuts a ligature in half has no span of its own.

use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::canonical_combining_class;
use uuid::Uuid;

use super::explanation::{
    Citation, ExplanationDimension, ExplanationEvidence, ExplanationItem, ExplanationPolarity,
};
use crate::resumes::PageSpan;

/// A quote shorter than this after normalization proves nothing.
pub const MIN_QUOTE_CHARS: usize = 12;
/// A `missing` claim about a criterion at least this similar (per mille) is dropped.
pub const MISSING_CLAIM_MAX_SIMILARITY: u16 = 500;

/// The scoring parse a citation is checked against.
#[derive(Clone, Copy)]
pub struct Source<'a> {
    pub text: &'a str,
    pub page_map: &'a [PageSpan],
}

/// Why a citation is not verified.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnverifiedReason {
    TooShort,
    NotFound,
    NoTranscript,
}

/// The citation to store: its quote and span are read from the source, never from the model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verification {
    Verified(Citation),
    Relocated(Citation),
    Unverified(UnverifiedReason),
}

/// What the model says about a criterion, before any check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimedPolarity {
    Supporting,
    Contradicting,
    Missing,
}

/// One item of the model's answer.
#[derive(Clone)]
pub struct Claim {
    pub criterion_id: Uuid,
    pub dimension: ExplanationDimension,
    pub polarity: ClaimedPolarity,
    pub statement: String,
    pub citation: Option<Citation>,
}

/// One character of a normalized text, with the UTF-16 span of the original it stands for.
struct Unit {
    char: char,
    start: u32,
    end: u32,
    /// Whether a segment starts, or ends, at this character.
    first: bool,
    last: bool,
}

/// NFKC of `text`, one segment at a time, with whitespace runs collapsed. A segment ends where
/// the next character is a starter that does not compose with what comes before it.
fn normalize(text: &str) -> Vec<Unit> {
    let mut units: Vec<Unit> = Vec::new();
    let mut segment = String::new();
    let (mut start, mut end) = (0_u32, 0_u32);
    for char in text.chars() {
        if !segment.is_empty() && starts_segment(&segment, char) {
            push_segment(&mut units, &segment, start, end);
            segment.clear();
            start = end;
        }
        segment.push(char);
        end += char.len_utf16() as u32;
    }
    push_segment(&mut units, &segment, start, end);
    units
}

fn starts_segment(segment: &str, next: char) -> bool {
    let starter = std::iter::once(next)
        .nfkd()
        .next()
        .is_some_and(|first| canonical_combining_class(first) == 0);
    starter
        && segment
            .chars()
            .chain(std::iter::once(next))
            .nfkc()
            .eq(segment.nfkc().chain(std::iter::once(next).nfkc()))
}

fn push_segment(units: &mut Vec<Unit>, segment: &str, start: u32, end: u32) {
    let mut first = true;
    for char in segment.nfkc() {
        let space = char.is_whitespace();
        match units.last_mut() {
            Some(previous) if space && previous.char == ' ' => {
                previous.end = end;
                previous.last = false;
            }
            _ => units.push(Unit {
                char: if space { ' ' } else { char },
                start,
                end,
                first,
                last: false,
            }),
        }
        first = false;
    }
    if let Some(unit) = units.last_mut() {
        unit.last = true;
    }
}

/// The normalized form of a quote, without the whitespace around it. Trimmed before it is
/// normalized: NFKC turns some characters into a space and a mark, and that space is theirs.
fn normalized_quote(quote: &str) -> String {
    normalize(quote.trim())
        .iter()
        .map(|unit| unit.char)
        .collect()
}

/// The UTF-16 span of the occurrence to cite, and whether it is the claimed one.
fn find(source: &str, quote: &str, claimed: (u32, u32)) -> Option<(u32, u32, bool)> {
    let units = normalize(source);
    let mut haystack = String::new();
    let mut offsets = Vec::with_capacity(units.len() + 1);
    for unit in &units {
        offsets.push(haystack.len());
        haystack.push(unit.char);
    }
    offsets.push(haystack.len());

    let mut earliest = None;
    let mut from = 0;
    while let Some(found) = haystack[from..].find(quote) {
        let at = from + found;
        from = at + haystack[at..].chars().next().map_or(1, char::len_utf8);
        let (Ok(first), Ok(after)) = (
            offsets.binary_search(&at),
            offsets.binary_search(&(at + quote.len())),
        ) else {
            continue;
        };
        let (head, tail) = (&units[first], &units[after - 1]);
        if !head.first || !tail.last {
            continue;
        }
        let span = (head.start, tail.end);
        if span.0 >= claimed.0 {
            let at_claim = span.1 <= claimed.1
                && only_whitespace(source, claimed.0, span.0)
                && only_whitespace(source, span.1, claimed.1);
            return Some((span.0, span.1, at_claim));
        }
        earliest.get_or_insert((span.0, span.1, false));
    }
    earliest
}

/// The byte offset of a UTF-16 offset, when it falls between two characters.
fn byte_offset(text: &str, utf16: u32) -> Option<usize> {
    let mut seen = 0_u32;
    for (byte, char) in text.char_indices() {
        if seen >= utf16 {
            return (seen == utf16).then_some(byte);
        }
        seen += char.len_utf16() as u32;
    }
    (seen == utf16).then_some(text.len())
}

fn slice(text: &str, start: u32, end: u32) -> Option<&str> {
    text.get(byte_offset(text, start)?..byte_offset(text, end)?)
}

fn only_whitespace(text: &str, start: u32, end: u32) -> bool {
    slice(text, start, end).is_some_and(|between| between.chars().all(char::is_whitespace))
}

fn page_of(page_map: &[PageSpan], start: u32) -> u32 {
    page_map
        .iter()
        .rev()
        .find(|page| page.start <= start)
        .map_or(1, |page| page.page)
}

/// Whether the quote of `citation` is in the source, and where.
pub fn verify_quote_exists_in_source(source: &Source<'_>, citation: &Citation) -> Verification {
    let Citation::Resume {
        start, end, quote, ..
    } = citation
    else {
        return Verification::Unverified(UnverifiedReason::NoTranscript);
    };
    let quote = normalized_quote(quote);
    if quote.chars().count() < MIN_QUOTE_CHARS {
        return Verification::Unverified(UnverifiedReason::TooShort);
    }
    let found = find(source.text, &quote, (*start, *end)).and_then(|(start, end, at_claim)| {
        let quote = slice(source.text, start, end)?.to_owned();
        let citation = Citation::Resume {
            page: page_of(source.page_map, start),
            start,
            end,
            quote,
        };
        Some((citation, at_claim))
    });
    match found {
        Some((citation, true)) => Verification::Verified(citation),
        Some((citation, false)) => Verification::Relocated(citation),
        None => Verification::Unverified(UnverifiedReason::NotFound),
    }
}

/// The item to store for a claim, or `None` for a `missing` claim the evaluation contradicts.
/// `similarity` is the evaluation's for the claim's criterion, per mille. A dropped claim and one
/// that comes back with `evidence: unverified` both count in `downgraded_count`.
pub fn verify_claim(source: &Source<'_>, claim: Claim, similarity: u16) -> Option<ExplanationItem> {
    let item = |polarity, evidence, citation| ExplanationItem {
        criterion_id: claim.criterion_id,
        dimension: claim.dimension,
        polarity,
        statement: claim.statement.clone(),
        evidence,
        citation,
    };
    let polarity = match claim.polarity {
        ClaimedPolarity::Missing => {
            return (similarity < MISSING_CLAIM_MAX_SIMILARITY).then(|| {
                item(
                    ExplanationPolarity::Missing,
                    ExplanationEvidence::None,
                    None,
                )
            });
        }
        ClaimedPolarity::Supporting => ExplanationPolarity::Supporting,
        ClaimedPolarity::Contradicting => ExplanationPolarity::Contradicting,
    };
    let verification = claim
        .citation
        .as_ref()
        .map(|citation| verify_quote_exists_in_source(source, citation));
    Some(match verification {
        Some(Verification::Verified(citation)) => {
            item(polarity, ExplanationEvidence::Verified, Some(citation))
        }
        Some(Verification::Relocated(citation)) => {
            item(polarity, ExplanationEvidence::Relocated, Some(citation))
        }
        Some(Verification::Unverified(_)) | None => item(
            ExplanationPolarity::Unverified,
            ExplanationEvidence::Unverified,
            None,
        ),
    })
}

#[cfg(test)]
mod tests;
