//! What both extractors give, and the character rules of every format (spec §6.2).

use ats_core::ai::sanitize::is_removed;
use ats_core::resumes::authenticity::{self, Inspected};
use ats_core::resumes::{AuthenticityWarning, HiddenTextLimit, PageSpan};
use serde::{Deserialize, Serialize};

/// The most characters read from one document, hidden ones included (ADR 0016 A1).
pub const MAX_CHARACTERS: usize = 200_000;

/// Why a document gave no text (spec §6.1 step 6). No variant carries document content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
pub enum ExtractError {
    #[error("the document could not be read")]
    Unreadable,
    #[error("the document is past the extraction limits")]
    TooLarge,
    /// A PDF that draws no character at all, such as a scan.
    #[error("the document has no text layer")]
    NoTextLayer,
    #[error("the document has no text")]
    NoText,
}

/// The filtered text of a document. It is candidate PII, so there is no `Debug`.
#[derive(Default, Serialize, Deserialize)]
pub struct Extraction {
    /// What a reader of the rendered document can see.
    pub source_text: String,
    /// The number of characters removed because a reader cannot see them.
    pub hidden_text_removed: usize,
    /// Those characters, in reading order: the excerpt of the `hidden_text` warning.
    pub hidden_text: String,
    /// The same text, by the page it was removed from.
    pub hidden_pages: Vec<(u32, String)>,
    /// The pages where a font's text mapping gives other characters than its glyphs show.
    pub disagreeing_pages: Vec<u32>,
    /// The span of each page in `source_text`, in UTF-16 units.
    pub page_map: Vec<PageSpan>,
    /// The limits of the hidden text rules each page uses, each once per page.
    pub unchecked: Vec<(u32, HiddenTextLimit)>,
}

impl Extraction {
    /// The authenticity warnings of the document (spec §6.3).
    pub fn warnings(&self) -> Vec<AuthenticityWarning> {
        authenticity::warnings(&Inspected {
            source_text: &self.source_text,
            page_map: &self.page_map,
            hidden: &self.hidden_pages,
            disagreeing_pages: &self.disagreeing_pages,
            unchecked: &self.unchecked,
        })
    }
}

/// Collects the runs of a document into an [`Extraction`], within the character limit.
#[derive(Default)]
pub(super) struct Collector {
    extraction: Extraction,
    characters: usize,
    /// The length of `source_text` in UTF-16 units.
    utf16: usize,
    /// A block ended: the next visible character starts a new line.
    line_ended: bool,
    /// A line or a gap ended after the last hidden character.
    hidden_break: bool,
    /// The length in bytes of `hidden_text` at the end of the last page.
    hidden_paged: usize,
}

impl Collector {
    pub(super) fn push(&mut self, text: &str, hidden: bool) -> Result<(), ExtractError> {
        let mut previous = None;
        for c in text.chars() {
            self.characters += 1;
            if self.characters > MAX_CHARACTERS {
                return Err(ExtractError::TooLarge);
            }
            // Control characters go without being counted: they are not text.
            let control = c.is_control() && !matches!(c, '\t' | '\n' | '\r');
            if !control {
                if hidden || is_invisible(c, previous) {
                    let hidden_text = &mut self.extraction.hidden_text;
                    if std::mem::take(&mut self.hidden_break)
                        && !hidden_text[self.hidden_paged..].is_empty()
                        && !hidden_text.ends_with(char::is_whitespace)
                    {
                        hidden_text.push(' ');
                    }
                    self.extraction.hidden_text.push(c);
                    self.extraction.hidden_text_removed += 1;
                } else {
                    if std::mem::take(&mut self.line_ended) {
                        self.extraction.source_text.push('\n');
                        self.utf16 += 1;
                    }
                    self.extraction.source_text.push(c);
                    self.utf16 += c.len_utf16();
                }
            }
            previous = Some(c);
        }
        Ok(())
    }

    /// Where the next page's span starts, given where it ends: after the line break that
    /// separates it from the text before it.
    pub(super) fn page_span(&mut self, page: u32, before: usize) -> Result<PageSpan, ExtractError> {
        let hidden = &self.extraction.hidden_text[self.hidden_paged..];
        if !hidden.is_empty() {
            self.extraction.hidden_pages.push((page, hidden.to_owned()));
            self.hidden_paged = self.extraction.hidden_text.len();
        }
        let end = self.utf16_length();
        let start = if before > 0 && end > before {
            before + 1
        } else {
            before
        };
        let unit = |value| u32::try_from(value).map_err(|_| ExtractError::TooLarge);
        Ok(PageSpan {
            page,
            start: unit(start)?,
            end: unit(end)?,
        })
    }

    pub(super) fn utf16_length(&self) -> usize {
        self.utf16
    }

    /// The hidden characters that follow do not join the ones before them.
    pub(super) fn hidden_break(&mut self) {
        self.hidden_break = true;
    }

    pub(super) fn end_line(&mut self) {
        self.hidden_break = true;
        self.line_ended = !self.extraction.source_text.is_empty();
    }

    pub(super) fn finish(self) -> Result<Extraction, ExtractError> {
        if self.extraction.source_text.trim().is_empty() {
            Err(ExtractError::NoText)
        } else {
            Ok(self.extraction)
        }
    }
}

/// The sanitizer's set, tag characters, the invisible operators, and a variation selector that
/// does not follow an emoji.
fn is_invisible(c: char, previous: Option<char>) -> bool {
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
