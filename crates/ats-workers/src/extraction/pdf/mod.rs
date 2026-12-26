//! PDF text extraction and the hidden text rules on glyphs (spec §6.2, ADR 0016 A1).
//!
//! Each page is read in two passes: [`interpret`] places every glyph and every fill in drawing
//! order, then this module judges what lies under and over each glyph.

use std::cell::Cell;

use ats_core::resumes::{HiddenTextLimit, MIN_CONTRAST_RATIO, MIN_COVERED_OPACITY, MIN_OPACITY};
use lopdf::{Document, LoadOptions, Object, ObjectId, Stream};

mod fonts;
mod geometry;
mod interpret;

use geometry::{Coverage, samples};
use interpret::{Fill, Glyph, PageContent};

use super::color::{Rgb, WHITE};
use super::text::Collector;
use super::{ExtractError, Extraction};

/// The most pages read (ADR 0016 A1).
pub const MAX_PAGES: usize = 50;
/// The most that is decompressed from one document (ADR 0016 A1).
pub const MAX_EXPANDED_BYTES: usize = 50 * 1024 * 1024;

/// The expansion budget shared by every stream of a document. A stream read again costs again,
/// which also bounds forms that paint each other over and over.
struct Budget(Cell<usize>);

impl Budget {
    fn read(&self, stream: &Stream) -> Result<Vec<u8>, ExtractError> {
        let left = self.0.get();
        let content = if stream.dict.has(b"Filter") {
            stream
                .decompressed_content_with_limit(left)
                .map_err(|error| match error {
                    lopdf::Error::Decompress(lopdf::DecompressError::MemoryLimitExceeded {
                        ..
                    }) => ExtractError::TooLarge,
                    _ => ExtractError::Unreadable,
                })?
        } else {
            stream.content.clone()
        };
        // Every read costs something, so that empty streams cannot be read without end.
        let cost = content.len().max(64);
        self.0
            .set(left.checked_sub(cost).ok_or(ExtractError::TooLarge)?);
        Ok(content)
    }
}

thread_local! {
    /// What the load in progress on this thread has expanded. `lopdf` takes a plain function
    /// as its filter, so the count cannot travel with it. The load is single threaded.
    static LOADED: Cell<usize> = const { Cell::new(0) };
}

/// Past any budget: the load expanded more than the document may.
const OVER: usize = usize::MAX;

/// Charges the streams `lopdf` expands while it loads (object and cross-reference streams)
/// before it expands them; `lopdf` bounds each one, not their sum. A stream past what is left
/// is dropped, so it is not expanded.
fn charge_loaded(id: ObjectId, object: &mut Object) -> Option<(ObjectId, Object)> {
    if let Ok(stream) = object.as_stream()
        && (stream.dict.has_type(b"ObjStm") || stream.dict.has_type(b"XRef"))
    {
        let loaded = LOADED.get();
        let left = MAX_EXPANDED_BYTES.checked_sub(loaded)?;
        let cost = match stream.get_plain_content_with_limit(left) {
            Ok(content) => content.len().max(64),
            Err(lopdf::Error::Decompress(lopdf::DecompressError::MemoryLimitExceeded {
                ..
            })) => OVER,
            // Left to the load, which fails or skips it as it would without a filter.
            Err(_) => 64,
        };
        let total = loaded.saturating_add(cost);
        if total > MAX_EXPANDED_BYTES {
            LOADED.set(OVER);
            return None;
        }
        LOADED.set(total);
    }
    Some((id, object.clone()))
}

/// The document and what loading it expanded.
fn load(bytes: &[u8], force_reconstruct: bool) -> Result<(Document, usize), ExtractError> {
    LOADED.set(0);
    let options = LoadOptions {
        filter: Some(charge_loaded),
        force_reconstruct,
        ..LoadOptions::with_max_decompressed_size(MAX_EXPANDED_BYTES)
    };
    let document = Document::load_mem_with_options(bytes, options);
    let loaded = LOADED.get();
    if loaded > MAX_EXPANDED_BYTES {
        return Err(ExtractError::TooLarge);
    }
    match document {
        Ok(document) => Ok((document, loaded)),
        Err(lopdf::Error::Decompress(lopdf::DecompressError::MemoryLimitExceeded { .. })) => {
            Err(ExtractError::TooLarge)
        }
        Err(_) => Err(ExtractError::Unreadable),
    }
}

/// `object`, or what it refers to.
fn resolve<'a>(document: &'a Document, object: &'a Object) -> Option<&'a Object> {
    document.dereference(object).ok().map(|(_, object)| object)
}

/// A finite number of the file.
#[expect(
    clippy::cast_precision_loss,
    reason = "page coordinates and widths are far below the precision of a float"
)]
fn number(object: &Object) -> Option<f64> {
    match object {
        Object::Integer(value) => Some(*value as f64),
        Object::Real(value) => Some(*value),
        _ => None,
    }
    .filter(|value| value.is_finite())
}

pub fn extract(bytes: &[u8]) -> Result<Extraction, ExtractError> {
    let (mut document, mut loaded) = load(bytes, false)?;
    // `lopdf` rebuilds a damaged cross-reference table by itself only when it has no filter.
    if document.page_iter().next().is_none()
        && let Ok(rebuilt) = load(bytes, true)
    {
        (document, loaded) = rebuilt;
    }
    if document.is_encrypted() || document.encryption_state.is_some() {
        return Err(ExtractError::Unreadable);
    }
    let pages: Vec<ObjectId> = document.page_iter().take(MAX_PAGES + 1).collect();
    if pages.len() > MAX_PAGES {
        return Err(ExtractError::TooLarge);
    }
    if pages.is_empty() {
        return Err(ExtractError::Unreadable);
    }

    let budget = Budget(Cell::new(MAX_EXPANDED_BYTES - loaded));
    let mut reader = interpret::Reader::new(&document, &budget);
    let mut text = Collector::default();
    let mut page_map = Vec::new();
    let mut unchecked = Vec::new();
    let mut disagreeing_pages = Vec::new();
    let mut text_layer = false;
    for (number, id) in (1..).zip(pages) {
        let page = reader.page(id)?;
        text_layer |= !page.glyphs.is_empty();
        let before = text.utf16_length();
        let mut limits = Vec::new();
        emit(&page, &mut text, &mut limits)?;
        if page.glyphs.iter().any(|glyph| glyph.disagrees) {
            disagreeing_pages.push(number);
        }
        text.end_line();
        page_map.push(text.page_span(number, before)?);
        unchecked.extend(limits.into_iter().map(|limit| (number, limit)));
    }
    if !text_layer {
        return Err(ExtractError::NoTextLayer);
    }
    let mut extraction = text.finish()?;
    extraction.page_map = page_map;
    extraction.unchecked = unchecked;
    extraction.disagreeing_pages = disagreeing_pages;
    Ok(extraction)
}

fn note(limits: &mut Vec<HiddenTextLimit>, limit: HiddenTextLimit) {
    if !limits.contains(&limit) {
        limits.push(limit);
    }
}

/// Collects a page's glyphs in content order, with the line breaks and spaces their places
/// imply.
fn emit(
    page: &PageContent,
    text: &mut Collector,
    limits: &mut Vec<HiddenTextLimit>,
) -> Result<(), ExtractError> {
    for limit in &page.limits {
        note(limits, *limit);
    }
    let mut last: Option<&Glyph> = None;
    let mut last_hidden: Option<&Glyph> = None;
    for glyph in &page.glyphs {
        let blank = glyph.text.chars().all(char::is_whitespace);
        let shown = !glyph.hidden && shows(glyph, &page.fills, limits, blank);
        if shown {
            if !blank {
                for limit in &glyph.limits {
                    note(limits, *limit);
                }
            }
            if let Some(last) = last {
                separate(last, glyph, text)?;
            }
            last = Some(glyph);
        } else {
            if last_hidden.is_some_and(|last| gap(last, glyph).is_some()) {
                text.hidden_break();
            }
            last_hidden = Some(glyph);
        }
        text.push(&glyph.text, !shown)?;
    }
    Ok(())
}

/// What the places of two glyphs put between them.
enum Gap {
    Line,
    Space,
}

/// A line break when `next` is on another baseline than `last`, a space when it starts well
/// after `last` ends.
fn gap(last: &Glyph, next: &Glyph) -> Option<Gap> {
    let (dx, dy) = (next.origin.x - last.end.x, next.origin.y - last.end.y);
    let (ux, uy) = last.direction;
    let along = dx * ux + dy * uy;
    let across = dy * ux - dx * uy;
    let size = last.size.max(next.size);
    let spaced = |glyph: &Glyph| glyph.text.chars().all(char::is_whitespace);
    if across.abs() > size * 0.5 || along < -size {
        Some(Gap::Line)
    } else {
        (along > size * 0.15 && !spaced(last) && !spaced(next)).then_some(Gap::Space)
    }
}

fn separate(last: &Glyph, next: &Glyph, text: &mut Collector) -> Result<(), ExtractError> {
    match gap(last, next) {
        Some(Gap::Line) => text.end_line(),
        Some(Gap::Space) => text.push(" ", false)?,
        None => {}
    }
    Ok(())
}

/// Whether painting `fill` over `under` gives another colour.
fn changes(fill: &Fill, under: Rgb) -> bool {
    fill.color
        .is_none_or(|color| color.over(under, fill.alpha) != under)
}

/// Whether a reader sees `glyph`: not covered, and with a visible component in contrast with
/// what is under it. Notes the limits its surroundings bring.
fn shows(glyph: &Glyph, fills: &[Fill], limits: &mut Vec<HiddenTextLimit>, blank: bool) -> bool {
    // A glyph of unknown place lies under or over no fill that can be named: its contrast is
    // judged only on a page that paints none.
    if glyph.unplaced && !fills.is_empty() {
        return true;
    }
    let mut background = WHITE;
    let mut uneven = false;
    let mut veils: Vec<(Rgb, f64)> = Vec::new();
    let mut partial_covers = Vec::new();
    // Whether a later fill paints over a part of the glyph.
    let mut overlapped = false;
    for fill in fills {
        let coverage = fill.coverage(&glyph.quad);
        if coverage == Coverage::Outside {
            continue;
        }
        if let Some(limit) = fill.limit {
            if !blank {
                note(limits, limit);
            }
            continue;
        }
        let later = fill.order > glyph.order;
        // The glyph shows through the gaps of a dashed line.
        if later && fill.dashed {
            overlapped |= fill.alpha >= MIN_OPACITY;
            continue;
        }
        match (later, coverage) {
            (false, Coverage::Inside) => match fill.color {
                Some(color) => {
                    background = color.over(background, fill.alpha);
                    // A uniform fill over the whole box replaces what was uneven under it.
                    uneven &= fill.alpha < MIN_COVERED_OPACITY;
                }
                None => uneven = true,
            },
            (false, _) => uneven |= changes(fill, background),
            (true, Coverage::Inside) => {
                if fill.alpha >= MIN_COVERED_OPACITY {
                    return false;
                }
                match fill.color {
                    Some(color) => veils.push((color, fill.alpha)),
                    None => uneven = true,
                }
            }
            (true, _) => {
                if fill.alpha >= MIN_COVERED_OPACITY {
                    partial_covers.push(fill);
                }
                overlapped |= changes(fill, background)
                    || glyph
                        .paints
                        .iter()
                        .filter_map(|paint| paint.color)
                        .any(|color| changes(fill, color));
            }
        }
    }
    let buried = partial_covers.len() > 1
        && samples(&glyph.quad).all(|point| partial_covers.iter().any(|fill| fill.contains(point)));
    let veil = |color: Rgb| {
        veils
            .iter()
            .fold(color, |under, (color, alpha)| color.over(under, *alpha))
    };
    // A paint that is not read is taken to be seen.
    let visible = glyph.paints.iter().any(|paint| {
        paint.alpha >= MIN_OPACITY
            && paint.color.filter(|_| !glyph.unread).is_none_or(|color| {
                veil(color.over(background, paint.alpha)).contrast(veil(background))
                    >= MIN_CONTRAST_RATIO
            })
    });
    // A paint that is no one colour, or a background that is none, cannot be judged.
    let unjudged = uneven
        || glyph
            .paints
            .iter()
            .any(|paint| paint.alpha >= MIN_OPACITY && paint.color.is_none());
    let painted = glyph.paints.iter().any(|paint| paint.alpha >= MIN_OPACITY);
    let shown = visible || (uneven && painted);
    if shown && !blank {
        if unjudged {
            note(limits, HiddenTextLimit::NonUniformBackground);
        }
        if buried {
            note(limits, HiddenTextLimit::MultiShapeCover);
        } else if overlapped {
            note(limits, HiddenTextLimit::NonUniformBackground);
        }
    }
    shown
}
