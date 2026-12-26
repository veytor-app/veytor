//! DOCX extraction (spec §6.2, ADR 0016 A1). Package parts are read only from memory: internal
//! relationships alone are followed, and a document type declaration is refused.

use std::collections::{HashMap, HashSet};

use ats_core::resumes::{
    HiddenTextLimit, MIN_CONTRAST_RATIO, MIN_COVERED_OPACITY, MIN_EFFECTIVE_SIZE_PT,
    MIN_HORIZONTAL_SCALE, MIN_OPACITY, PageSpan,
};
use roxmltree::{Document, Node};

mod compat;
mod drawing;
mod layout;
mod package;
mod paint;
mod parts;
mod table;

use compat::elements;
use drawing::{Drawing, Fill, TextBox};
use layout::{Align, BODY_LAYERS, Backing, Depth, Flow, Item, Line, Lines, Piece, Section, Shape};
use package::{Package, has_lookalike, target};
use paint::{BLACK, Effect, Font, Paint, Rgb, Shade, Stop, Theme, WHITE};
use parts::{Note, Part, Reference, Sheet, Shown};
use table::{Condition, Look, TableShading};

use super::ExtractError;
use super::text::Collector;

pub use super::Extraction;
pub use super::text::MAX_CHARACTERS;

/// The most the parts of one package may expand to, together (ADR 0016 A1).
pub const MAX_EXPANDED_BYTES: usize = 50 * 1024 * 1024;
/// The deepest nesting of body elements that is read.
const MAX_DEPTH: usize = 256;
/// How many text boxes may sit inside one another.
const MAX_BOXES: usize = 4;
/// An alpha from which a shape in front hides what it covers.
const COVERS: f64 = MIN_COVERED_OPACITY;
/// The longest chain of `w:basedOn` that is followed.
const MAX_STYLE_CHAIN: usize = 32;

/// The fonts that draw symbols where a model would read letters (spec §6.2).
const SYMBOL_FONTS: &[&str] = &[
    "Symbol",
    "Wingdings",
    "Wingdings 2",
    "Wingdings 3",
    "Webdings",
    "Marlett",
];

/// The line estimate's mean glyph advance, as a share of the font size.
const ADVANCE_EM: f64 = 0.5;
/// The size of text no level sizes, in half-points.
const DEFAULT_HALF_POINTS: f64 = 20.0;

const W: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
const W14: &str = "http://schemas.microsoft.com/office/word/2010/wordml";

pub fn extract(bytes: &[u8]) -> Result<Extraction, ExtractError> {
    let mut package = Package::open(bytes)?;
    let roots = package.relationships("")?;
    let main = target(&roots, "officeDocument").ok_or(ExtractError::Unreadable)?;
    let document = package.part(main)?;
    let document = document.ok_or(ExtractError::Unreadable)?;
    let related = package.relationships(main)?;
    // A part the main part names has to be there: without it, hidden text would be kept.
    let mut related_part = |kind| {
        target(&related, kind).map_or(Ok(None), |name| {
            package
                .part(name)?
                .ok_or(ExtractError::Unreadable)
                .map(Some)
        })
    };
    let styles = related_part("styles")?;
    let theme = related_part("theme")?;
    let settings = related_part("settings")?;
    let fonts = related_part("fontTable")?;
    let symbol_fonts = fonts
        .as_deref()
        .map(parse)
        .transpose()?
        .map(|fonts| symbol_fonts(&fonts))
        .unwrap_or_default();
    let document = parse(&document)?;
    let settings = settings.as_deref().map(parse).transpose()?;
    let mut theme = theme
        .as_deref()
        .map(parse)
        .transpose()?
        .map(|theme| Theme::read(&theme))
        .unwrap_or_default();
    if let Some(mapping) = settings
        .as_ref()
        .and_then(|settings| child(settings.root_element(), "clrSchemeMapping"))
    {
        theme.map(mapping);
    }
    let styles_document = styles.as_deref().map(parse).transpose()?;
    let styles = styles_document
        .as_ref()
        .map(|styles| Styles::read(styles, &theme))
        .unwrap_or_default();
    let settings_shown = settings
        .as_ref()
        .is_some_and(|settings| child(settings.root_element(), "displayBackgroundShape").is_some());
    let unread_page = settings_shown && is_page_unread(document.root_element(), &theme);
    let page = Some(())
        .filter(|()| settings_shown)
        .and_then(|_| page_background(document.root_element(), &theme))
        .unwrap_or(WHITE);
    let picture_page =
        settings_shown && child(document.root_element(), "background").is_some_and(has_elements);
    let page = if picture_page {
        Backing::Mixed
    } else if unread_page {
        Backing::Unread
    } else {
        Backing::Uniform(page)
    };

    let body = child(document.root_element(), "body").ok_or(ExtractError::Unreadable)?;
    let (sections, sheets) = sections(body);
    let even_and_odd = settings
        .as_ref()
        .is_some_and(|settings| is_on(settings.root_element(), "evenAndOddHeaders"));
    let mut reader = Reader {
        styles,
        theme,
        symbol_fonts,
        squeezed: Vec::new(),
        table: None,
        cell_run: RunProperties::default(),
        sections,
        section: 0,
        frame: None,
        starts: vec![0],
        parts: Vec::new(),
        notes: Vec::new(),
        notes_read: [false; 2],
        layered: picture_page,
        items: Vec::new(),
        shapes: Vec::new(),
        boxes: 0,
        characters: 0,
        unchecked: Vec::new(),
    };
    if has_lookalike(&roots) || has_lookalike(&related) {
        reader.unread();
    }
    let shown = Shown::read(&sheets, even_and_odd);
    let headers = reader.load(&mut package, &related, &shown, "header")?;
    let mut first_start = None;
    for part in &headers {
        first_start = reader.header(part)?.or(first_start);
    }
    let mut flow = Flow::body(reader.sections[0]);
    // A title page without a header of its own starts at its margin.
    flow.y = first_start.unwrap_or(if shown.has_title_page() {
        reader.sections[0].top
    } else {
        flow.y
    });
    reader.blocks(body, &mut flow, None, 0)?;
    let last_page = flow.page;
    for kind in [Note::Footnote, Note::Endnote] {
        reader.read_notes(&mut package, &related, kind)?;
    }
    let footers = reader.load(&mut package, &related, &shown, "footer")?;
    for part in &footers {
        reader.footer(part)?;
    }
    let pages = shown.pages(&reader.starts, last_page, &reader.parts);
    if fonts
        .as_deref()
        .is_some_and(|fonts| fonts.contains(":embed"))
    {
        note(&mut reader.unchecked, HiddenTextLimit::EmbeddedFont);
    }
    if picture_page {
        note(&mut reader.unchecked, HiddenTextLimit::PictureBackground);
    }
    if styles_document
        .as_ref()
        .is_some_and(|styles| styles.descendants().any(is_pattern))
    {
        note(&mut reader.unchecked, HiddenTextLimit::PictureBackground);
    }
    let stack = Stack {
        shapes: &reader.shapes,
        parts: &reader.parts,
        pages,
        page,
        layered: reader.layered,
    };
    emit(&reader.items, &stack, reader.unchecked)
}

/// A toggle of a properties element that is set.
fn is_on(node: Node<'_, '_>, name: &str) -> bool {
    child(node, name).is_some_and(|node| !matches!(value(node, "val"), Some("0" | "false" | "off")))
}

fn note(limits: &mut Vec<HiddenTextLimit>, limit: HiddenTextLimit) {
    if !limits.contains(&limit) {
        limits.push(limit);
    }
}

fn is_page_unread(root: Node<'_, '_>, theme: &Theme) -> bool {
    child(root, "background").is_some_and(|background| {
        theme.is_unread(value(background, "themeColor"))
            || value(background, "color").is_some_and(is_unknown_color)
    })
}

/// A colour value that is neither `auto` nor six hexadecimal digits.
fn is_unknown_color(color: &str) -> bool {
    color != "auto" && Rgb::parse(color).is_none()
}

fn has_elements(node: Node<'_, '_>) -> bool {
    !elements(node).is_empty()
}

/// Whether this is a shading that paints a pattern, which is no one colour.
fn is_pattern(node: Node<'_, '_>) -> bool {
    is_w(node, "shd")
        && !matches!(
            value(node, "val"),
            None | Some("clear" | "solid" | "nil" | "none")
        )
}

/// The sections of the body in order, each with the headers and footers it names: each ends
/// at the paragraph that holds its properties, and the last one's sit at the end of the body.
fn sections<'a, 'input>(body: Node<'a, 'input>) -> (Vec<Section>, Vec<Sheet<'a>>) {
    let read = |properties: Node<'_, '_>| {
        let mut section = Section::default();
        let of = |element, name| {
            child(properties, element)
                .and_then(|node| value(node, name))
                .and_then(|v| v.parse::<f64>().ok())
        };
        section.width = of("pgSz", "w").unwrap_or(section.width);
        section.height = of("pgSz", "h").unwrap_or(section.height);
        section.overlapped = of("pgMar", "top").is_some_and(|top| top < 0.0);
        for (name, margin) in [
            ("top", &mut section.top),
            ("bottom", &mut section.bottom),
            ("left", &mut section.left),
            ("right", &mut section.right),
            ("header", &mut section.header),
            ("footer", &mut section.footer),
        ] {
            // A negative margin means the same distance, with the header allowed over it.
            *margin = of("pgMar", name).map_or(*margin, f64::abs);
        }
        section.start = section.top;
        section
    };
    let mut found = Vec::new();
    section_properties(body, 0, &mut found);
    let (mut sections, mut sheets): (Vec<_>, Vec<_>) = found
        .into_iter()
        .map(|node| (read(node), Sheet::read(node)))
        .unzip();
    if sections.is_empty() {
        sections.push(Section::default());
        sheets.push(Sheet::default());
    }
    (sections, sheets)
}

/// The section properties the body walk passes, in order: those that end a paragraph, and the
/// last section's at the end of the body. What the walk skips, as an unread branch of alternate
/// content or a text box, holds no section.
fn section_properties<'a, 'input>(
    node: Node<'a, 'input>,
    depth: usize,
    found: &mut Vec<Node<'a, 'input>>,
) {
    // The walk refuses a document nested deeper.
    if depth > MAX_DEPTH {
        return;
    }
    for node in elements(node) {
        if is_w(node, "p") {
            found.extend(child(node, "pPr").and_then(|properties| child(properties, "sectPr")));
        } else if is_w(node, "sectPr") {
            if depth == 0 {
                found.push(node);
            }
        } else if is_w(node, "tr") {
            for cell in cells(node) {
                section_properties(cell, depth + 1, found);
            }
        } else {
            section_properties(node, depth + 1, found);
        }
    }
}

/// Whether a paragraph is in a frame placed by coordinates.
fn is_positioned_frame(paragraph: Node<'_, '_>) -> bool {
    child(paragraph, "pPr")
        .and_then(|properties| child(properties, "framePr"))
        .is_some_and(|frame| {
            ["x", "y", "xAlign", "yAlign"]
                .iter()
                .any(|name| value(frame, name).is_some())
        })
}

/// The second pass: with every line and shape placed, judges what lies under and over each
/// piece and collects the text.
fn emit(
    items: &[Item],
    stack: &Stack<'_>,
    mut unchecked: Vec<HiddenTextLimit>,
) -> Result<Extraction, ExtractError> {
    let mut text = Collector::default();
    for item in items {
        match item {
            Item::Piece(piece) => {
                let (shown, limits) = stack.judge(piece);
                if shown && !piece.text.trim().is_empty() {
                    for limit in limits {
                        note(&mut unchecked, limit);
                    }
                }
                text.push(&piece.text, !shown)?;
            }
            Item::EndLine => text.end_line(),
        }
    }
    let mut extraction = text.finish()?;
    let end = extraction.source_text.encode_utf16().count();
    extraction.page_map = vec![PageSpan {
        page: 1,
        start: 0,
        end: u32::try_from(end).map_err(|_| ExtractError::TooLarge)?,
    }];
    if !extraction.hidden_text.is_empty() {
        extraction.hidden_pages = vec![(1, extraction.hidden_text.clone())];
    }
    extraction.unchecked = unchecked.into_iter().map(|limit| (1, limit)).collect();
    Ok(extraction)
}

/// What the pieces are judged against.
struct Stack<'a> {
    shapes: &'a [Shape],
    parts: &'a [Part],
    /// The pages each part's shapes are on.
    pages: Vec<parts::Pages>,
    page: Backing,
    /// Whether the document has a shape or picture that could lie under text.
    layered: bool,
}

impl Stack<'_> {
    fn is_on(&self, shape: &Shape, page: usize) -> bool {
        shape
            .part
            .map_or(shape.page == page, |part| self.pages[part].has(page))
    }

    /// Whether `shape` is of the other placed header or footer, on a page that shows `piece`'s.
    fn is_beside(&self, shape: &Shape, piece: &Piece) -> bool {
        match (piece.part, shape.part) {
            (Some(own), Some(other)) => {
                own != other
                    && self.parts[other].placed
                    && self.pages[other].meets(&self.pages[own])
            }
            _ => false,
        }
    }

    /// The shapes that `piece`'s line meets. Body text flows around a wrapped shape of the
    /// body, which therefore neither covers it nor lies under it; the text of a box does not.
    /// A header or footer meets its own shapes, and those of the other one that lie behind it.
    fn meeting<'a>(&'a self, piece: &'a Piece) -> impl Iterator<Item = &'a Shape> {
        self.shapes.iter().filter(move |shape| {
            let near = match piece.part {
                None => self.is_on(shape, piece.page),
                part => {
                    shape.part == part
                        || (shape.level < piece.level && self.is_beside(shape, piece))
                }
            };
            near && shape.area.overlaps(piece.line)
                && (piece.boxed || !shape.wrapped || shape.part != piece.part)
        })
    }

    /// Whether a reader sees `piece`, and the limits that leave this open.
    fn judge(&self, piece: &Piece) -> (bool, Vec<HiddenTextLimit>) {
        if piece.unplaced {
            return self.judge_unplaced(piece);
        }
        // Where a moved run lies among the shapes of its pages is not known.
        let around = || {
            self.shapes.iter().filter(|shape| {
                piece.raise != 0.0
                    && (self.is_on(shape, piece.page)
                        || piece
                            .part
                            .is_some_and(|part| self.pages[part].has(shape.page)))
            })
        };
        // A shape in front that does not hold all the run can reach leaves a cover uncertain.
        // One that may lie under the run may give it a contrast that its line does not have.
        let displaced = around().any(|shape| {
            shape.level > piece.level
                && shape.area.overlaps(piece.reach())
                && !shape.area.contains(piece.reach())
        });
        let unread = piece.unread
            || around().any(|shape| shape.level < piece.level || self.is_beside(shape, piece));
        if piece.part.is_some() {
            // The body lies over a header or footer. It hides a line only when it covers it
            // from the front on every page that shows the part.
            let pages = piece.part.map(|part| &self.pages[part]);
            let over = || {
                self.shapes.iter().filter(|shape| {
                    shape.part.is_none()
                        && pages.is_some_and(|pages| pages.has(shape.page))
                        && shape.area.overlaps(piece.line)
                })
            };
            let covered: HashSet<usize> = over()
                .filter(|shape| {
                    shape.level.0 == BODY_LAYERS + 2
                        && !shape.unread
                        && shape.alpha >= COVERS
                        && shape.area.contains(piece.reach())
                })
                .map(|shape| shape.page)
                .collect();
            let every_page = piece.part.is_some_and(|part| !self.parts[part].more_pages);
            if every_page && pages.is_some_and(|pages| covered.len() == pages.count()) {
                return (false, Vec::new());
            }
            // Whether the header or the footer lies in front of the other is not certain.
            let crossed = self.shapes.iter().any(|shape| {
                self.is_beside(shape, piece)
                    && shape.level > piece.level
                    && shape.area.overlaps(piece.line)
            });
            if (crossed || over().next().is_some()) && self.may_show(piece, unread) {
                let mut limits = vec![HiddenTextLimit::UnplacedLine];
                if displaced {
                    limits.push(HiddenTextLimit::UnreadConstruct);
                }
                return (true, limits);
            }
        }
        let meeting: Vec<&Shape> = self.meeting(piece).collect();
        let background = self.background(piece, under(piece, &meeting));
        let shown = shows(piece, meeting, background, unread);
        // The other part's shape is no reason to remove the line where it may be missing.
        let elsewhere = piece.part.is_some_and(|own| {
            self.meeting(piece).any(|shape| {
                self.is_beside(shape, piece)
                    && shape.part.is_some_and(|other| {
                        self.parts[own].more_pages || !self.pages[other].includes(&self.pages[own])
                    })
            })
        });
        if !shown && elsewhere && self.may_show(piece, unread) {
            let mut limits = vec![HiddenTextLimit::UnplacedLine];
            if displaced {
                limits.push(HiddenTextLimit::UnreadConstruct);
            }
            return (true, limits);
        }
        let mut limits = Vec::new();
        if unread || displaced || background == Backing::Unread {
            limits.push(HiddenTextLimit::UnreadConstruct);
        }
        if background == Backing::Mixed {
            limits.push(HiddenTextLimit::PictureBackground);
        }
        limits.extend(self.limits_at(piece));
        (shown, limits)
    }

    /// Whether a reader may see a header or footer line: with the shapes of the other placed
    /// part, or without them, since on which pages and in which order the two meet is not
    /// certain.
    fn may_show(&self, piece: &Piece, unread: bool) -> bool {
        if piece.hidden {
            return false;
        }
        let meeting: Vec<&Shape> = self.meeting(piece).collect();
        let alone: Vec<&Shape> = meeting
            .iter()
            .copied()
            .filter(|shape| !self.is_beside(shape, piece))
            .collect();
        // A shape of the other part in front of the line may as well lie behind it.
        let mut behind = under(piece, &meeting);
        behind.extend(self.shapes.iter().filter(|shape| {
            self.is_beside(shape, piece)
                && shape.level > piece.level
                && shape.area.overlaps(piece.line)
        }));
        [under(piece, &alone), under(piece, &meeting), behind]
            .into_iter()
            .any(|under| {
                let background = self.background(piece, under);
                shows(piece, alone.clone(), background, unread)
            })
    }

    /// Without a place, only what the text has of its own is judged, and the page when
    /// nothing can lie between the two.
    fn judge_unplaced(&self, piece: &Piece) -> (bool, Vec<HiddenTextLimit>) {
        let background = match (piece.shade, piece.fill) {
            (Some(Shade::Color(color)), _) | (None, Backing::Uniform(color)) => {
                Backing::Uniform(color)
            }
            (None, Backing::None) if !self.layered => self.page,
            _ => Backing::Unjudged,
        };
        let unread = piece.unread || matches!(piece.shade, Some(Shade::Unread));
        let shown = shows(piece, Vec::new(), background, unread);
        let mut limits = vec![HiddenTextLimit::UnplacedLine];
        if unread {
            limits.push(HiddenTextLimit::UnreadConstruct);
        }
        (shown, limits)
    }

    /// The limits the shapes around a visible line bring.
    fn limits_at(&self, piece: &Piece) -> impl Iterator<Item = HiddenTextLimit> {
        let above = || {
            self.meeting(piece)
                .filter(|shape| shape.level > piece.level)
        };
        let picture = above().any(|shape| !shape.unread && shape.color.is_none());
        let unread = above().any(|shape| shape.unread);
        let buried = piece.line.buried(
            above()
                .filter(|shape| !shape.unread && shape.alpha >= COVERS)
                .map(|shape| shape.area),
        );
        [
            picture.then_some(HiddenTextLimit::PictureBackground),
            buried.then_some(HiddenTextLimit::MultiShapeCover),
            unread.then_some(HiddenTextLimit::UnreadConstruct),
        ]
        .into_iter()
        .flatten()
    }

    /// What `piece` is drawn on: the page, then every shape `under` it in z order, then the fill of
    /// its text box, then its highlight or shading.
    fn background(&self, piece: &Piece, mut under: Vec<&Shape>) -> Backing {
        let page = self.page;
        if let Some(shade) = piece.shade {
            return match shade {
                Shade::Color(color) => Backing::Uniform(color),
                Shade::Pattern => Backing::Mixed,
                Shade::Unread => Backing::Unread,
            };
        }
        if matches!(piece.fill, Backing::Unjudged | Backing::Unread) {
            return piece.fill;
        }
        let of_page = match page {
            Backing::Uniform(color) => Some(color),
            _ => None,
        };
        under.sort_by_key(|shape| shape.level);
        let below = under
            .into_iter()
            .fold(of_page, |below, shape| match shape.color {
                None => None,
                Some(color) if shape.area.contains(piece.line) => {
                    if shape.alpha >= 1.0 {
                        Some(color)
                    } else {
                        below.map(|below| color.over(below, shape.alpha))
                    }
                }
                _ => below,
            });
        // An unread page shows wherever nothing opaque lies on it.
        if page == Backing::Unread && below.is_none() && piece.fill == Backing::None {
            return Backing::Unread;
        }
        match piece.fill {
            Backing::Uniform(color) => Backing::Uniform(color),
            Backing::Translucent(color, alpha) => below.map_or(Backing::Mixed, |below| {
                Backing::Uniform(color.over(below, alpha))
            }),
            Backing::None => below.map_or(Backing::Mixed, Backing::Uniform),
            other => other,
        }
    }
}

/// The shapes of `meeting` that lie under `piece`.
fn under<'a>(piece: &Piece, meeting: &[&'a Shape]) -> Vec<&'a Shape> {
    meeting
        .iter()
        .copied()
        .filter(|shape| shape.level < piece.level)
        .collect()
}

/// Whether a reader sees `piece`: not covered, and in contrast with what is under it.
/// Contrast is judged only on one uniform colour (spec §6.2).
fn shows(piece: &Piece, meeting: Vec<&Shape>, background: Backing, unread: bool) -> bool {
    if piece.hidden {
        return false;
    }
    let mut veils: Vec<&Shape> = meeting
        .into_iter()
        .filter(|shape| {
            !shape.unread && shape.level > piece.level && shape.area.contains(piece.reach())
        })
        .collect();
    if veils.iter().any(|shape| shape.alpha >= COVERS) {
        return false;
    }
    veils.sort_by_key(|shape| shape.level);
    if unread {
        return true;
    }
    let Backing::Uniform(background) = background else {
        return piece
            .paint
            .as_ref()
            .is_none_or(|paint| paint.iter().any(|stop| stop.alpha >= MIN_OPACITY));
    };
    // `auto`: black on a light background and white on a dark one.
    let auto = if background.contrast(BLACK) >= background.contrast(WHITE) {
        BLACK
    } else {
        WHITE
    };
    let automatic = [Stop {
        color: auto,
        alpha: 1.0,
    }];
    let paint: &[Stop] = match &piece.paint {
        Some(paint) => paint,
        None => &automatic,
    };
    let veil = |color: Rgb| {
        veils.iter().fold(color, |under, shape| {
            shape
                .color
                .map_or(under, |color| color.over(under, shape.alpha))
        })
    };
    paint.iter().any(|stop| {
        stop.alpha >= MIN_OPACITY
            && veil(stop.color.over(background, stop.alpha)).contrast(veil(background))
                >= MIN_CONTRAST_RATIO
    })
}

/// The distance of a `w:position`, in twips: half-points, or a number with a unit. A value
/// that is neither is no distance.
fn raise_in_twips(position: &str) -> Option<f64> {
    const UNITS: [(&str, f64); 6] = [
        ("pt", 20.0),
        ("pc", 240.0),
        ("pi", 240.0),
        ("in", 1440.0),
        ("cm", 1440.0 / 2.54),
        ("mm", 1440.0 / 25.4),
    ];
    let (number, twips) = UNITS
        .iter()
        .find_map(|(unit, twips)| Some((position.strip_suffix(unit)?, *twips)))
        .unwrap_or((position, 10.0));
    number
        .parse::<f64>()
        .ok()
        .map(|number| number * twips)
        .filter(|raise| raise.is_finite())
}

fn page_background(root: Node<'_, '_>, theme: &Theme) -> Option<Rgb> {
    let background = child(root, "background")?;
    theme
        .resolve(
            value(background, "themeColor"),
            value(background, "themeTint"),
            value(background, "themeShade"),
        )
        .or_else(|| value(background, "color").and_then(Rgb::parse))
}

fn parse(xml: &str) -> Result<Document<'_>, ExtractError> {
    Document::parse(xml).map_err(|_| ExtractError::Unreadable)
}

fn is_w(node: Node<'_, '_>, name: &str) -> bool {
    node.tag_name().namespace() == Some(W) && node.tag_name().name() == name
}

fn child<'a, 'input>(node: Node<'a, 'input>, name: &str) -> Option<Node<'a, 'input>> {
    elements(node).into_iter().find(|child| is_w(*child, name))
}

fn value<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    node.attribute((W, name))
}

/// What one level of formatting says of a fill: `None` clears it, so that what lies beneath
/// shows. A level that says nothing has no `Layer`.
type Layer = Option<Shade>;

/// The fill of the `w:shd` in a properties element, its theme fill first.
fn shading(properties: Option<Node<'_, '_>>, theme: &Theme) -> Option<Layer> {
    let shade = child(properties?, "shd")?;
    if value(shade, "val") == Some("nil") {
        return Some(None);
    }
    if is_pattern(shade) && value(shade, "val") != Some("solid") {
        return Some(Some(Shade::Pattern));
    }
    // A solid pattern paints its colour over the whole fill.
    let solid = value(shade, "val") == Some("solid");
    let (named, literal) = if solid {
        ("themeColor", "color")
    } else {
        ("themeFill", "fill")
    };
    if theme.is_unread(value(shade, named)) || value(shade, literal).is_some_and(is_unknown_color) {
        return Some(Some(Shade::Unread));
    }
    if solid {
        return theme
            .resolve(
                value(shade, "themeColor"),
                value(shade, "themeTint"),
                value(shade, "themeShade"),
            )
            .or_else(|| value(shade, "color").and_then(Rgb::parse))
            .or(Some(BLACK))
            .map(|color| Some(Shade::Color(color)));
    }
    let fill = theme
        .resolve(
            value(shade, "themeFill"),
            value(shade, "themeFillTint"),
            value(shade, "themeFillShade"),
        )
        .or_else(|| value(shade, "fill").and_then(Rgb::parse));
    Some(fill.map(Shade::Color))
}

/// A `w14` text effect of a properties element.
fn text_effect(properties: Node<'_, '_>, name: &str, theme: &Theme) -> Option<Effect> {
    elements(properties)
        .into_iter()
        .find(|node| node.has_tag_name((W14, name)))
        .map(|node| paint::effect(node, theme))
}

/// The run properties that are read, and those that change nothing about whether text is
/// seen.
const RUN_PROPERTIES: &[&str] = &[
    "rStyle",
    "rFonts",
    "b",
    "bCs",
    "i",
    "iCs",
    "caps",
    "smallCaps",
    "strike",
    "dstrike",
    "noProof",
    "snapToGrid",
    "vanish",
    "specVanish",
    "color",
    "spacing",
    "w",
    "kern",
    "sz",
    "szCs",
    "highlight",
    "u",
    "shd",
    "vertAlign",
    "rtl",
    "cs",
    "em",
    "lang",
    "eastAsianLayout",
    "webHidden",
    "fitText",
    "rPrChange",
    "ins",
    "del",
    "moveFrom",
    "moveTo",
    "oMath",
];
const EFFECT_PROPERTIES: &[&str] = &[
    "textFill",
    "textOutline",
    "ligatures",
    "numForm",
    "numSpacing",
    "stylisticSets",
    "cntxtAlts",
];

/// The font slots of a run, each with its theme attribute. A theme font wins over the named
/// one.
const SLOTS: [(&str, &str); 4] = [
    ("ascii", "asciiTheme"),
    ("hAnsi", "hAnsiTheme"),
    ("eastAsia", "eastAsiaTheme"),
    ("cs", "cstheme"),
];
const ASCII: usize = 0;
const H_ANSI: usize = 1;
const EAST_ASIA: usize = 2;
const COMPLEX: usize = 3;

/// The slots Word may draw `c` in (ECMA-376 17.3.2.26): one, or each it may be when that is
/// not certain. `complex` is a `w:rtl` or `w:cs` run, `east_asian_hint` its `w:hint`.
fn slots(c: char, complex: bool, east_asian_hint: bool) -> &'static [usize] {
    if complex {
        return &[COMPLEX];
    }
    match u32::from(c) {
        0..=0x7F => &[ASCII],
        // Hebrew, Arabic, Syriac, the Indic and South-East Asian scripts.
        0x0590..=0x109F | 0x1780..=0x17FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF => &[H_ANSI, COMPLEX],
        0x1100..=0x11FF
        | 0x2E80..=0xD7AF
        | 0xF900..=0xFAFF
        | 0xFE30..=0xFE6F
        | 0xFF00..=0xFFEF
        | 0x20000..=0x3FFFF => &[EAST_ASIA],
        _ if east_asian_hint => &[H_ANSI, EAST_ASIA],
        _ => &[H_ANSI],
    }
}

/// The unhandled run properties that leave the colour of the glyphs and what is under them as
/// they are, so that contrast is still judged.
const UNPAINTING: &[&str] = &["position", "bdr", "effect"];

/// Whether a properties element holds something that can change how text is seen and is not
/// handled.
fn is_unhandled(property: Node<'_, '_>) -> bool {
    let tag = property.tag_name();
    let known = match tag.namespace() {
        Some(W) => RUN_PROPERTIES,
        Some(W14) => EFFECT_PROPERTIES,
        _ => &[],
    };
    !known.contains(&tag.name())
        && !matches!(
            value(property, "val"),
            Some("0" | "false" | "off" | "none" | "nil")
        )
}

/// The run properties the rules judge, each absent until some level sets it.
#[derive(Debug, Clone, Default)]
struct RunProperties {
    vanish: Option<bool>,
    spec_vanish: Option<bool>,
    /// `Some(None)` is `auto`.
    color: Option<Option<Rgb>>,
    half_points: Option<f64>,
    /// The size of complex script text, and whether a run is such text.
    complex_half_points: Option<f64>,
    rtl: Option<bool>,
    complex_script: Option<bool>,
    scale_percent: Option<f64>,
    highlight: Option<Option<Rgb>>,
    shade: Option<Layer>,
    text_fill: Option<Paint>,
    text_outline: Option<Paint>,
    /// Whether some level paints in a way that is not read.
    unread: bool,
    /// Whether some level holds a property that is not handled and decides no paint.
    unhandled: bool,
    /// The font of each slot, in the order of [`SLOTS`].
    fonts: [Option<Font>; 4],
    /// Whether `w:hint` gives the characters of two slots to the East Asian one.
    east_asian_hint: Option<bool>,
    /// How far `w:position` raises the run, in twips.
    raise: Option<f64>,
    /// `w:spacing`, in twips.
    spacing: Option<f64>,
}

impl RunProperties {
    fn read(properties: Option<Node<'_, '_>>, theme: &Theme) -> Self {
        let Some(properties) = properties else {
            return Self::default();
        };
        let of = |name| child(properties, name).and_then(|node| value(node, "val"));
        let toggle = |name| {
            child(properties, name)
                .map(|node| !matches!(value(node, "val"), Some("0" | "false" | "off")))
        };
        let number = |name| of(name).and_then(|v| v.trim_end_matches('%').parse::<f64>().ok());
        let text_fill = text_effect(properties, "textFill", theme);
        let text_outline = text_effect(properties, "textOutline", theme);
        let (unpainting, painting): (Vec<_>, Vec<_>) = elements(properties)
            .into_iter()
            .filter(|property| is_unhandled(*property))
            .partition(|property| {
                property.tag_name().namespace() == Some(W)
                    && UNPAINTING.contains(&property.tag_name().name())
            });
        let unread = !painting.is_empty()
            || ["sz", "szCs", "w", "spacing"]
                .into_iter()
                .any(|name| of(name).is_some() && number(name).is_none())
            || of("highlight").is_some_and(|name| name != "none" && Rgb::highlight(name).is_none())
            || child(properties, "color").is_some_and(|color| {
                theme.is_unread(value(color, "themeColor"))
                    || value(color, "val").is_some_and(is_unknown_color)
            })
            || [&text_fill, &text_outline]
                .into_iter()
                .flatten()
                .any(|effect| effect.unread);
        Self {
            unread,
            // A position that is no distance moves the run by an unknown one.
            unhandled: !unpainting.is_empty()
                || of("position").is_some_and(|position| raise_in_twips(position).is_none()),
            vanish: toggle("vanish"),
            spec_vanish: toggle("specVanish"),
            color: child(properties, "color").map(|color| {
                theme
                    .resolve(
                        value(color, "themeColor"),
                        value(color, "themeTint"),
                        value(color, "themeShade"),
                    )
                    .or_else(|| value(color, "val").and_then(Rgb::parse))
            }),
            half_points: number("sz"),
            complex_half_points: number("szCs"),
            rtl: toggle("rtl"),
            complex_script: toggle("cs"),
            scale_percent: number("w"),
            highlight: of("highlight").map(Rgb::highlight),
            shade: shading(Some(properties), theme),
            text_fill: text_fill.and_then(|effect| effect.paint),
            text_outline: text_outline.and_then(|effect| effect.paint),
            east_asian_hint: child(properties, "rFonts")
                .and_then(|fonts| value(fonts, "hint"))
                .map(|hint| hint == "eastAsia"),
            raise: of("position").map(|position| raise_in_twips(position).unwrap_or_default()),
            fonts: SLOTS.map(|(slot, theme_slot)| {
                let fonts = child(properties, "rFonts")?;
                if let Some(name) = value(fonts, theme_slot) {
                    return Some(theme.font(name));
                }
                value(fonts, slot).map(|name| Font::Named(name.to_owned()))
            }),
            spacing: number("spacing"),
        }
    }

    /// `self` with every property `over` sets.
    fn then(self, over: &Self) -> Self {
        Self {
            unread: self.unread || over.unread,
            unhandled: self.unhandled || over.unhandled,
            vanish: over.vanish.or(self.vanish),
            spec_vanish: over.spec_vanish.or(self.spec_vanish),
            color: over.color.or(self.color),
            half_points: over.half_points.or(self.half_points),
            complex_half_points: over.complex_half_points.or(self.complex_half_points),
            rtl: over.rtl.or(self.rtl),
            complex_script: over.complex_script.or(self.complex_script),
            scale_percent: over.scale_percent.or(self.scale_percent),
            highlight: over.highlight.or(self.highlight),
            shade: over.shade.or(self.shade),
            text_fill: over.text_fill.clone().or(self.text_fill),
            text_outline: over.text_outline.clone().or(self.text_outline),
            fonts: {
                let mut fonts = self.fonts;
                for (font, over) in fonts.iter_mut().zip(&over.fonts) {
                    if over.is_some() {
                        font.clone_from(over);
                    }
                }
                fonts
            },
            east_asian_hint: over.east_asian_hint.or(self.east_asian_hint),
            raise: over.raise.or(self.raise),
            spacing: over.spacing.or(self.spacing),
        }
    }

    /// Whether a reader cannot see a run with these effective properties, whatever its
    /// colour and whatever lies under or over it.
    fn illegible(&self) -> bool {
        self.vanished()
            || self
                .half_points
                .is_some_and(|size| size / 2.0 < MIN_EFFECTIVE_SIZE_PT)
            || self
                .scale_percent
                .is_some_and(|scale| scale / 100.0 < MIN_HORIZONTAL_SCALE)
            || self.overprints()
    }

    /// Whether the run is left out of the page, so that it takes no room.
    fn vanished(&self) -> bool {
        self.vanish == Some(true) || self.spec_vanish == Some(true)
    }

    /// The width of a glyph and the height of the font, in twips, as laid out.
    fn extent(&self) -> (f64, f64) {
        if self.vanished() {
            return (0.0, 0.0);
        }
        let advance = self.advance() * self.scale_percent.unwrap_or(100.0) / 100.0
            + self.spacing.unwrap_or_default();
        (advance.max(0.0), self.size())
    }

    /// The font size in twips.
    fn size(&self) -> f64 {
        // A half-point is ten twips.
        self.half_points.unwrap_or(DEFAULT_HALF_POINTS) * 10.0
    }

    /// The width of one glyph, in twips, by the line estimate.
    fn advance(&self) -> f64 {
        self.size() * ADVANCE_EM
    }

    /// Whether the glyphs print over one another.
    fn overprints(&self) -> bool {
        self.spacing
            .is_some_and(|spacing| spacing < 0.0 && -spacing >= self.advance())
    }

    /// What draws the glyphs: a text fill replaces the colour, and when it paints nothing
    /// the outline is what is seen. `None` is `auto`, which depends on the background.
    fn paint(&self) -> Option<Paint> {
        match &self.text_fill {
            Some(fill) if fill.is_empty() => Some(self.text_outline.clone().unwrap_or_default()),
            Some(fill) => Some(fill.clone()),
            None => self
                .color
                .flatten()
                .map(|color| vec![Stop { color, alpha: 1.0 }]),
        }
    }
}

/// The paragraph properties the line estimate reads, each absent until some level sets it.
#[derive(Debug, Clone, Copy, Default)]
struct ParagraphProperties {
    before: Option<f64>,
    after: Option<f64>,
    line: Option<f64>,
    /// Whether `line` is a height rather than a multiple of 240.
    height: Option<bool>,
    indent_left: Option<f64>,
    indent_right: Option<f64>,
    align: Option<Align>,
    page_break_before: Option<bool>,
}

impl ParagraphProperties {
    fn read(properties: Option<Node<'_, '_>>) -> Self {
        let Some(properties) = properties else {
            return Self::default();
        };
        let of = |element, name| child(properties, element).and_then(|node| value(node, name));
        let number = |element, name| of(element, name).and_then(|v| v.parse::<f64>().ok());
        Self {
            before: number("spacing", "before"),
            after: number("spacing", "after"),
            line: number("spacing", "line"),
            height: of("spacing", "lineRule").map(|rule| rule != "auto"),
            indent_left: number("ind", "left").or_else(|| number("ind", "start")),
            indent_right: number("ind", "right").or_else(|| number("ind", "end")),
            align: of("jc", "val").map(|align| match align {
                "center" => Align::Center,
                "right" | "end" => Align::Right,
                _ => Align::Left,
            }),
            page_break_before: child(properties, "pageBreakBefore")
                .map(|node| !matches!(value(node, "val"), Some("0" | "false" | "off"))),
        }
    }

    /// `self` with every property `over` sets.
    fn then(self, over: &Self) -> Self {
        Self {
            before: over.before.or(self.before),
            after: over.after.or(self.after),
            line: over.line.or(self.line),
            height: over.height.or(self.height),
            indent_left: over.indent_left.or(self.indent_left),
            indent_right: over.indent_right.or(self.indent_right),
            align: over.align.or(self.align),
            page_break_before: over.page_break_before.or(self.page_break_before),
        }
    }

    fn lines(&self) -> Lines {
        Lines {
            indent_left: self.indent_left.unwrap_or_default(),
            indent_right: self.indent_right.unwrap_or_default(),
            align: self.align.unwrap_or_default(),
            spacing: (self.line, self.height == Some(true)),
        }
    }
}

#[derive(Default)]
struct Style<'a> {
    based_on: Option<&'a str>,
    run: RunProperties,
    paragraph: ParagraphProperties,
    shade: Option<Layer>,
    /// What a table style shades and how it formats runs, by condition, and its band sizes.
    cells: HashMap<Condition, Layer>,
    cell_runs: HashMap<Condition, RunProperties>,
    bands: (Option<usize>, Option<usize>),
}

#[derive(Default)]
struct Styles<'a> {
    defaults: RunProperties,
    paragraph_defaults: ParagraphProperties,
    default_paragraph: Option<&'a str>,
    default_table: Option<&'a str>,
    by_id: HashMap<&'a str, Style<'a>>,
}

impl<'a> Styles<'a> {
    fn read(document: &'a Document<'_>, theme: &Theme) -> Self {
        let root = document.root_element();
        let mut styles = Styles {
            defaults: RunProperties::read(
                child(root, "docDefaults")
                    .and_then(|node| child(node, "rPrDefault"))
                    .and_then(|node| child(node, "rPr")),
                theme,
            ),
            paragraph_defaults: ParagraphProperties::read(
                child(root, "docDefaults")
                    .and_then(|node| child(node, "pPrDefault"))
                    .and_then(|node| child(node, "pPr")),
            ),
            ..Styles::default()
        };
        for node in elements(root)
            .into_iter()
            .filter(|node| is_w(*node, "style"))
        {
            let Some(id) = value(node, "styleId") else {
                continue;
            };
            if value(node, "type") == Some("paragraph")
                && matches!(value(node, "default"), Some("1" | "true" | "on"))
            {
                styles.default_paragraph = Some(id);
            }
            if value(node, "type") == Some("table")
                && matches!(value(node, "default"), Some("1" | "true" | "on"))
            {
                styles.default_table = Some(id);
            }
            let style = Style {
                based_on: child(node, "basedOn").and_then(|node| value(node, "val")),
                run: RunProperties::read(child(node, "rPr"), theme),
                paragraph: ParagraphProperties::read(child(node, "pPr")),
                shade: shading(child(node, "pPr"), theme),
                cells: table_cells(node, theme),
                cell_runs: table_runs(node, theme),
                bands: ["tblStyleRowBandSize", "tblStyleColBandSize"]
                    .map(|name| {
                        child(node, "tblPr")
                            .and_then(|properties| child(properties, name))
                            .and_then(|size| value(size, "val"))
                            .and_then(|size| size.parse().ok())
                    })
                    .into(),
            };
            styles.by_id.insert(id, style);
        }
        styles
    }

    /// A style and what it is based on, the style itself first.
    fn chain(&self, id: Option<&str>) -> Vec<&Style<'a>> {
        let mut chain = Vec::new();
        let mut next = id;
        while let Some(style) = next.and_then(|id| self.by_id.get(id)) {
            chain.push(style);
            if chain.len() == MAX_STYLE_CHAIN {
                break;
            }
            next = style.based_on;
        }
        chain
    }

    /// A style with what it inherits: its run properties, paragraph properties and shading.
    fn resolve(&self, id: Option<&str>) -> (RunProperties, ParagraphProperties, Option<Layer>) {
        self.chain(id).iter().rev().fold(
            (RunProperties::default(), self.paragraph_defaults, None),
            |(run, paragraph, shade), style| {
                (
                    run.then(&style.run),
                    paragraph.then(&style.paragraph),
                    style.shade.or(shade),
                )
            },
        )
    }
}

/// What a paragraph gives its runs and its lines.
struct Paragraph {
    run: RunProperties,
    properties: ParagraphProperties,
    /// The fill under its runs.
    shade: Option<Shade>,
}

/// A paragraph being laid out.
struct Open<'a, 'input> {
    paragraph: Paragraph,
    lines: Lines,
    line: Line,
    /// Its text boxes, read after it, each with the depth of its layer.
    boxes: Vec<(TextBox<'a, 'input>, Depth, Backing)>,
}

/// A frame of exact height, shared by the paragraphs with the same frame properties.
struct Frame {
    key: Vec<(String, String)>,
    bottom: f64,
}

/// What a table style gives the cells of one table.
struct Table {
    shading: TableShading<Layer>,
    runs: HashMap<Condition, RunProperties>,
}

struct Reader<'a> {
    styles: Styles<'a>,
    theme: Theme,
    /// The fonts the font table declares symbol encoded.
    symbol_fonts: Vec<String>,
    /// The `w:fitText` regions of the current paragraph that are too narrow to read.
    squeezed: Vec<String>,
    /// What the style of the table being read gives its cells, and the index of its next row.
    table: Option<(Table, usize)>,
    /// What that style gives the runs of the cell being read.
    cell_run: RunProperties,
    sections: Vec<Section>,
    section: usize,
    frame: Option<Frame>,
    /// The page each section of the body starts on.
    starts: Vec<usize>,
    /// The headers, footers and notes laid out, by the number their pieces carry.
    parts: Vec<Part>,
    /// The notes the text read refers to, in the order of the references.
    notes: Vec<Reference>,
    /// Whether the footnotes and the endnotes have been laid out.
    notes_read: [bool; 2],
    /// Whether the document has a shape or picture that could lie under text.
    layered: bool,
    items: Vec<Item>,
    shapes: Vec<Shape>,
    /// The text boxes being read, one inside another.
    boxes: usize,
    /// The characters laid out, so that the limit stops the first pass too.
    characters: usize,
    unchecked: Vec<HiddenTextLimit>,
}

impl Reader<'_> {
    /// Notes a construct that can change how text is seen and is not read (§6.2). The text
    /// is kept.
    fn unread(&mut self) {
        note(&mut self.unchecked, HiddenTextLimit::UnreadConstruct);
    }

    /// What the style of a table gives its cells.
    fn table_style(&self, table: Node<'_, '_>) -> Table {
        let properties = child(table, "tblPr");
        let style = properties
            .and_then(|properties| child(properties, "tblStyle"))
            .and_then(|style| value(style, "val"))
            .or(self.styles.default_table);
        let chain = self.styles.chain(style);
        let mut shades = HashMap::new();
        let mut runs: HashMap<Condition, RunProperties> = HashMap::new();
        for style in chain.iter().rev() {
            for (condition, over) in &style.cell_runs {
                let run = runs.entry(*condition).or_default();
                *run = std::mem::take(run).then(over);
            }
        }
        for style in chain.iter().rev() {
            shades.extend(
                style
                    .cells
                    .iter()
                    .map(|(condition, shade)| (*condition, *shade)),
            );
        }
        if let Some(shade) = shading(properties, &self.theme) {
            shades.insert(Condition::Whole, shade);
        }
        let look = properties.and_then(|properties| child(properties, "tblLook"));
        let bits = look
            .and_then(|look| value(look, "val"))
            .and_then(|bits| u32::from_str_radix(bits, 16).ok())
            .unwrap_or_default();
        let flag = |name, bit: u32| {
            look.and_then(|look| value(look, name))
                .map_or(bits & bit != 0, |set| !matches!(set, "0" | "false" | "off"))
        };
        let shading = TableShading {
            shades,
            look: Look {
                first_row: flag("firstRow", 0x20),
                last_row: flag("lastRow", 0x40),
                first_column: flag("firstColumn", 0x80),
                last_column: flag("lastColumn", 0x100),
                row_bands: look.is_some() && !flag("noHBand", 0x200),
                column_bands: look.is_some() && !flag("noVBand", 0x400),
            },
            band: (
                chain.iter().find_map(|style| style.bands.0).unwrap_or(1),
                chain.iter().find_map(|style| style.bands.1).unwrap_or(1),
            ),
            rows: rows(table).len(),
        };
        Table { shading, runs }
    }

    /// Body content, down to its paragraphs. `cell` is the shading of the enclosing table cell.
    fn blocks(
        &mut self,
        node: Node<'_, '_>,
        flow: &mut Flow,
        cell: Option<Shade>,
        depth: usize,
    ) -> Result<(), ExtractError> {
        if depth > MAX_DEPTH {
            return Err(ExtractError::Unreadable);
        }
        // Where the text stood before the positioned frames of a header.
        let mut beside = None;
        for node in elements(node) {
            if flow.floats_aside && is_w(node, "p") && is_positioned_frame(node) {
                beside.get_or_insert(flow.y);
            } else if let Some(y) = beside.take() {
                flow.y = y;
            }
            if is_pattern(node) {
                note(&mut self.unchecked, HiddenTextLimit::PictureBackground);
            }
            if is_w(node, "tblpPr") {
                note(&mut self.unchecked, HiddenTextLimit::UnplacedLine);
            }
            if is_w(node, "p") {
                self.paragraph_block(node, flow, cell, depth)?;
            } else if is_w(node, "tr") {
                self.frame = None;
                self.row(node, flow, cell, depth + 1)?;
            } else if is_w(node, "tbl") {
                let table = (self.table_style(node), 0);
                let outer = self.table.replace(table);
                let floating = flow.floats_aside
                    && child(node, "tblPr")
                        .is_some_and(|properties| child(properties, "tblpPr").is_some());
                let y = flow.y;
                self.blocks(node, flow, cell, depth + 1)?;
                if floating {
                    flow.y = y;
                }
                self.table = outer;
            } else {
                self.blocks(node, flow, cell, depth + 1)?;
            }
        }
        if let Some(y) = beside {
            flow.y = y;
        }
        Ok(())
    }

    /// The cells of a row side by side. A row of exact height clips what does not fit.
    fn row(
        &mut self,
        node: Node<'_, '_>,
        flow: &mut Flow,
        cell: Option<Shade>,
        depth: usize,
    ) -> Result<(), ExtractError> {
        let row = self.table.as_mut().map(|(_, next)| {
            *next += 1;
            *next - 1
        });
        let height = child(node, "trPr").and_then(|properties| child(properties, "trHeight"));
        let exact = height.is_some_and(|height| value(height, "hRule") == Some("exact"));
        let height = height
            .and_then(|height| value(height, "val"))
            .and_then(|v| v.parse::<f64>().ok());
        if flow.y >= flow.section.height - flow.section.bottom {
            flow.new_page();
        }
        let cells = cells(node);
        #[expect(
            clippy::cast_precision_loss,
            reason = "a row holds far fewer cells than an f64 counts exactly"
        )]
        let share = flow.width / cells.len().max(1) as f64;
        let (top, mut left) = (flow.y, flow.left);
        let (mut bottom, mut page) = (flow.y, flow.page);
        let columns = cells.len();
        for (column, node) in cells.into_iter().enumerate() {
            let width = child(node, "tcPr")
                .and_then(|properties| child(properties, "tcW"))
                .filter(|width| value(*width, "type") != Some("pct"))
                .and_then(|width| value(width, "w"))
                .and_then(|v| v.parse::<f64>().ok())
                .filter(|width| *width > 0.0)
                .unwrap_or(share);
            let clip = height.filter(|_| exact).map(|height| top + height);
            let mut inner = Flow {
                left,
                width,
                paged: false,
                clip: [flow.clip, clip].into_iter().flatten().reduce(f64::min),
                ..*flow
            };
            let conditions = self
                .table
                .as_ref()
                .zip(row)
                .map(|((table, _), row)| table.shading.conditions(row, column, columns))
                .unwrap_or_default();
            let (mut styled, mut run) = (None, RunProperties::default());
            if let Some((table, _)) = &self.table {
                styled = conditions
                    .iter()
                    .find_map(|condition| table.shading.shades.get(condition).copied());
                run = conditions
                    .iter()
                    .rev()
                    .filter_map(|condition| table.runs.get(condition))
                    .fold(run, RunProperties::then);
            }
            let fill = shading(child(node, "tcPr"), &self.theme)
                .or(styled)
                .flatten()
                .or(cell);
            let outer = std::mem::replace(&mut self.cell_run, run);
            self.blocks(node, &mut inner, fill, depth + 1)?;
            self.cell_run = outer;
            left += width;
            bottom = bottom.max(inner.y);
            page = page.max(inner.page);
        }
        flow.page = page;
        flow.y = match height {
            Some(height) if exact => top + height,
            Some(height) => bottom.max(top + height),
            None => bottom,
        };
        Ok(())
    }

    fn paragraph(&self, node: Node<'_, '_>, cell: Option<Shade>) -> Paragraph {
        let properties = child(node, "pPr");
        let style = properties
            .and_then(|properties| child(properties, "pStyle"))
            .and_then(|style| value(style, "val"))
            .or(self.styles.default_paragraph);
        let (run, style_properties, style_shade) = self.styles.resolve(style);
        Paragraph {
            run,
            properties: style_properties.then(&ParagraphProperties::read(properties)),
            shade: shading(properties, &self.theme)
                .or(style_shade)
                .flatten()
                .or(cell),
        }
    }

    /// Opens, continues or leaves the frame of exact height a paragraph is in.
    fn enter_frame(&mut self, node: Node<'_, '_>, flow: &Flow) -> Option<f64> {
        let frame = child(node, "pPr")
            .and_then(|properties| child(properties, "framePr"))
            .filter(|frame| value(*frame, "hRule") == Some("exact"));
        let Some(frame) = frame else {
            self.frame = None;
            return None;
        };
        let key: Vec<(String, String)> = frame
            .attributes()
            .map(|a| (a.name().to_owned(), a.value().to_owned()))
            .collect();
        if self.frame.as_ref().is_none_or(|open| open.key != key) {
            let height = value(frame, "h")
                .and_then(|v| v.parse::<f64>().ok())
                .unwrap_or_default();
            self.frame = Some(Frame {
                key,
                bottom: flow.y + height,
            });
        }
        self.frame.as_ref().map(|frame| frame.bottom)
    }

    fn paragraph_block(
        &mut self,
        node: Node<'_, '_>,
        flow: &mut Flow,
        cell: Option<Shade>,
        depth: usize,
    ) -> Result<(), ExtractError> {
        let paragraph = self.paragraph(node, cell);
        if let Some(properties) = child(node, "pPr") {
            if child(properties, "shd").is_some_and(is_pattern) {
                note(&mut self.unchecked, HiddenTextLimit::PictureBackground);
            }
            // A frame placed by coordinates is not where the flow puts it.
            if is_positioned_frame(node) {
                note(&mut self.unchecked, HiddenTextLimit::UnplacedLine);
            }
        }
        self.squeezed = self.squeezed_regions(node, &paragraph);
        let properties = paragraph.properties;
        if properties.page_break_before == Some(true) {
            flow.new_page();
        }
        flow.y += properties.before.unwrap_or_default();
        let outer = flow.clip;
        let frame = self.enter_frame(node, flow);
        flow.clip = [outer, frame].into_iter().flatten().reduce(f64::min);

        let lines = properties.lines();
        let line = lines.start(&self.items);
        let empty = self.items.len();
        let mut open = Open {
            paragraph,
            lines,
            line,
            boxes: Vec::new(),
        };
        self.inline(node, &mut open, flow, depth + 1)?;
        // The paragraph mark takes a line of its own when nothing else did.
        let mark = self.base_run().then(&open.paragraph.run);
        if self.items.len() == empty {
            open.lines.add(
                flow,
                &mut self.items,
                &mut open.line,
                " ",
                (0.0, mark.size()),
                &|_| Piece::empty(),
            );
        }
        open.lines.end(flow, &mut self.items, &mut open.line);
        self.items.push(Item::EndLine);
        flow.y += properties.after.unwrap_or_default();
        flow.clip = outer;

        let ends_section =
            child(node, "pPr").is_some_and(|properties| child(properties, "sectPr").is_some());
        for (text_box, level, fill) in open.boxes {
            self.text_box(&text_box, flow, level, fill, depth + 1)?;
        }
        if ends_section && flow.part.is_none() && !flow.boxed {
            self.starts.push(flow.page);
            self.section = (self.section + 1).min(self.sections.len() - 1);
            flow.section = self.sections[self.section];
            flow.left = flow.section.left;
            flow.width = flow.section.text_width();
        }
        Ok(())
    }

    /// What runs have before their paragraph style: the defaults, then the table style.
    fn base_run(&self) -> RunProperties {
        self.styles.defaults.clone().then(&self.cell_run)
    }

    fn text_box(
        &mut self,
        text_box: &TextBox<'_, '_>,
        anchor: &Flow,
        level: Depth,
        fill: Backing,
        depth: usize,
    ) -> Result<(), ExtractError> {
        if self.boxes == MAX_BOXES {
            return Err(ExtractError::Unreadable);
        }
        let area = text_box.area;
        let mut flow = Flow {
            left: area.x0,
            width: (area.x1 - area.x0).max(1.0),
            y: area.y0,
            clip: text_box.fixed.then_some(area.y1),
            paged: false,
            level,
            boxed: true,
            fill,
            ..*anchor
        };
        self.boxes += 1;
        let frame = self.frame.take();
        // The table around the anchor does not format the text of the box.
        let outer = (self.table.take(), std::mem::take(&mut self.cell_run));
        self.blocks(text_box.content, &mut flow, None, depth)?;
        (self.table, self.cell_run) = outer;
        self.frame = frame;
        self.boxes -= 1;
        Ok(())
    }

    /// The runs of a paragraph, inside hyperlinks, fields and insertions too. Deleted and
    /// moved-away revisions are not shown, so they are not read.
    fn inline<'n, 'input>(
        &mut self,
        node: Node<'n, 'input>,
        open: &mut Open<'n, 'input>,
        flow: &mut Flow,
        depth: usize,
    ) -> Result<(), ExtractError> {
        if depth > MAX_DEPTH {
            return Err(ExtractError::Unreadable);
        }
        for node in elements(node) {
            if is_w(node, "r") {
                self.run(node, open, flow, depth)?;
            } else if !["pPr", "del", "moveFrom"]
                .iter()
                .any(|name| is_w(node, name))
            {
                self.inline(node, open, flow, depth + 1)?;
            }
        }
        Ok(())
    }

    /// The properties of a run after the style hierarchy.
    fn effective(&self, run: Node<'_, '_>, paragraph: &Paragraph) -> RunProperties {
        let properties = child(run, "rPr");
        let character = properties
            .and_then(|properties| child(properties, "rStyle"))
            .and_then(|style| value(style, "val"));
        let (character, ..) = self.styles.resolve(character);
        let direct = RunProperties::read(properties, &self.theme);
        let mut effective = self
            .base_run()
            .then(&paragraph.run)
            .then(&character)
            .then(&direct);
        // A toggle is on when an odd number of styles set it, unless direct formatting says
        // (ECMA-376 17.7.3).
        let set = [&self.cell_run, &paragraph.run, &character]
            .iter()
            .filter(|style| style.vanish == Some(true))
            .count();
        if direct.vanish.is_none() && set > 0 {
            effective.vanish = Some(set % 2 == 1);
        }
        if effective.rtl == Some(true) || effective.complex_script == Some(true) {
            effective.half_points = effective.complex_half_points;
        }
        effective
    }

    /// The `w:fitText` regions whose runs, together, are squeezed past legibility.
    fn squeezed_regions(&self, node: Node<'_, '_>, paragraph: &Paragraph) -> Vec<String> {
        // Per region: its width and the natural width of its runs, in twips.
        let mut regions: HashMap<&str, (f64, f64)> = HashMap::new();
        for run in node.descendants().filter(|node| is_w(*node, "r")) {
            let Some(fit) = child(run, "rPr").and_then(|properties| child(properties, "fitText"))
            else {
                continue;
            };
            let Some(width) = value(fit, "val").and_then(|v| v.parse::<f64>().ok()) else {
                continue;
            };
            let characters: usize = elements(run)
                .into_iter()
                .filter(|content| is_w(*content, "t"))
                .map(|content| content.text().unwrap_or_default().chars().count())
                .sum();
            let region = regions
                .entry(value(fit, "id").unwrap_or_default())
                .or_insert((width, 0.0));
            #[expect(
                clippy::cast_precision_loss,
                reason = "a run holds far fewer characters than an f64 counts exactly"
            )]
            let characters = characters as f64;
            region.1 += characters * self.effective(run, paragraph).advance();
        }
        regions
            .into_iter()
            .filter(|(_, (width, natural))| *width < natural * MIN_HORIZONTAL_SCALE)
            .map(|(id, _)| id.to_owned())
            .collect()
    }

    /// Whether a font draws symbols instead of the characters it is given.
    fn is_symbol_font(&self, name: &str) -> bool {
        SYMBOL_FONTS
            .iter()
            .copied()
            .chain(self.symbol_fonts.iter().map(String::as_str))
            .any(|font| font.eq_ignore_ascii_case(name))
    }

    fn run<'n, 'input>(
        &mut self,
        node: Node<'n, 'input>,
        open: &mut Open<'n, 'input>,
        flow: &mut Flow,
        depth: usize,
    ) -> Result<(), ExtractError> {
        if child(node, "rPr")
            .and_then(|properties| child(properties, "shd"))
            .is_some_and(is_pattern)
        {
            note(&mut self.unchecked, HiddenTextLimit::PictureBackground);
        }
        let effective = self.effective(node, &open.paragraph);
        let squeezed = child(node, "rPr")
            .and_then(|properties| child(properties, "fitText"))
            .is_some_and(|fit| {
                let id = value(fit, "id").unwrap_or_default();
                self.squeezed.iter().any(|region| region == id)
            });
        let hidden = squeezed || effective.illegible();
        let symbols = [ASCII, H_ANSI, EAST_ASIA, COMPLEX].map(|slot| {
            matches!(&effective.fonts[slot], Some(Font::Named(name)) if self.is_symbol_font(name))
        });
        // The slots of a theme font that does not resolve to one readable typeface.
        let unresolved = [ASCII, H_ANSI, EAST_ASIA, COMPLEX].map(|slot| {
            matches!(&effective.fonts[slot], Some(Font::Scripts(names))
                if names.is_empty() || names.iter().any(|name| self.is_symbol_font(name)))
        });
        let complex = effective.rtl == Some(true) || effective.complex_script == Some(true);
        let hint = effective.east_asian_hint == Some(true);
        let in_symbol_font = |c: char| {
            // A symbol font's own characters are private use, whatever slot holds the font.
            if ('\u{f000}'..='\u{f0ff}').contains(&c) {
                symbols.contains(&true)
            } else {
                slots(c, complex, hint).iter().all(|slot| symbols[*slot])
            }
        };
        if effective.unhandled {
            self.unread();
        }
        let shade = effective
            .highlight
            .flatten()
            .map(Shade::Color)
            .or(effective.shade.flatten())
            .or(open.paragraph.shade);
        let paint = effective.paint();
        let unread = effective.unread;
        let raise = effective.raise.unwrap_or_default();
        let (level, boxed, fill) = (flow.level, flow.boxed, flow.fill);
        let piece = |hidden: bool| {
            let paint = paint.clone();
            move |text| Piece {
                text,
                level,
                boxed,
                hidden,
                unread,
                raise,
                paint: paint.clone(),
                shade,
                fill,
                ..Piece::empty()
            }
        };
        for content in elements(node) {
            let mut buffer = [0; 4];
            let (text, symbol) = if is_w(content, "t") {
                (content.text().unwrap_or_default(), false)
            } else if is_w(content, "tab") || is_w(content, "ptab") {
                ("\t", false)
            } else if is_w(content, "noBreakHyphen") {
                ("-", false)
            } else if is_w(content, "br") && value(content, "type") == Some("page") {
                open.lines.end(flow, &mut self.items, &mut open.line);
                flow.new_page();
                ("\n", false)
            } else if is_w(content, "br") || is_w(content, "cr") {
                ("\n", false)
            } else if is_w(content, "sym") {
                // A symbol character is never what a reader reads as text.
                let symbol = value(content, "char")
                    .and_then(|code| u32::from_str_radix(code, 16).ok())
                    .and_then(char::from_u32)
                    .unwrap_or(char::REPLACEMENT_CHARACTER);
                (&*symbol.encode_utf8(&mut buffer), true)
            } else if is_w(content, "ruby") {
                if hidden {
                    // Whether the base is hidden with the run is not known.
                    self.unread();
                }
                self.ruby(content, open, flow, depth + 1)?;
                continue;
            } else if is_w(content, "footnoteReference") || is_w(content, "endnoteReference") {
                self.refer(content, flow.concealed || effective.vanished());
                continue;
            } else {
                // What else a run holds paints nothing over text.
                let silent = [
                    "rPr",
                    "instrText",
                    "delInstrText",
                    "delText",
                    "fldChar",
                    "lastRenderedPageBreak",
                    "softHyphen",
                    "footnoteRef",
                    "endnoteRef",
                    "annotationRef",
                    "commentReference",
                    "separator",
                    "continuationSeparator",
                    "pgNum",
                    "dayShort",
                    "dayLong",
                    "monthShort",
                    "monthLong",
                    "yearShort",
                    "yearLong",
                ];
                if !silent.iter().any(|name| is_w(content, name))
                    && !is_w(content, "drawing")
                    && !is_w(content, "pict")
                {
                    self.unread();
                    self.layered |= is_w(content, "object");
                }
                if is_w(content, "drawing") {
                    self.drawing(content, open, flow);
                } else if is_w(content, "pict") {
                    self.layered = true;
                    // A VML text box is read where it is met.
                    note(&mut self.unchecked, HiddenTextLimit::VmlShape);
                    open.boxes.extend(
                        content
                            .descendants()
                            .filter(|node| is_w(*node, "txbxContent"))
                            .map(|content| {
                                let area = layout::Rect {
                                    x0: flow.left,
                                    y0: flow.y,
                                    x1: flow.left + flow.width,
                                    y1: flow.y,
                                };
                                let text_box = TextBox {
                                    content,
                                    area,
                                    fixed: false,
                                };
                                (text_box, flow.level, flow.fill)
                            }),
                    );
                }
                continue;
            };
            self.characters += text.chars().count();
            if self.characters > MAX_CHARACTERS {
                return Err(ExtractError::TooLarge);
            }
            // Split only where the characters are judged differently.
            let mut rest = text;
            while let Some(first) = rest.chars().next() {
                let symbol_part = in_symbol_font(first);
                let end = rest
                    .find(|c| in_symbol_font(c) != symbol_part)
                    .unwrap_or(rest.len());
                let (part, after) = rest.split_at(end);
                if !hidden
                    && !symbol
                    && !symbol_part
                    && part.chars().any(|c| {
                        !c.is_whitespace() && slots(c, complex, hint).iter().any(|s| unresolved[*s])
                    })
                {
                    self.unread();
                }
                open.lines.add(
                    flow,
                    &mut self.items,
                    &mut open.line,
                    part,
                    effective.extent(),
                    &piece(hidden || symbol || symbol_part),
                );
                rest = after;
            }
        }
        Ok(())
    }

    fn drawing<'n, 'input>(
        &mut self,
        node: Node<'n, 'input>,
        open: &mut Open<'n, 'input>,
        flow: &Flow,
    ) {
        for node in elements(node) {
            let Drawing {
                area,
                anchor,
                fill,
                text_boxes,
                unplaced,
                grouped,
                unread,
            } = drawing::read(node, flow, &self.theme);
            if unplaced {
                note(&mut self.unchecked, HiddenTextLimit::UnplacedLine);
            }
            self.layered |= anchor.is_some();
            if flow.unplaced {
                if let Some(anchor) =
                    anchor.filter(|anchor| fill.is_some() || unread || grouped && anchor.behind)
                {
                    // Where it lies is not known, so it deletes nothing.
                    self.shapes.push(Shape {
                        page: flow.page,
                        part: flow.part,
                        area: self.unplaced_area(flow, area),
                        level: anchor.level(flow.layers),
                        wrapped: false,
                        color: None,
                        alpha: 1.0,
                        unread: true,
                    });
                }
            } else if let (Some(anchor), Some(fill)) = (anchor, fill) {
                self.shapes.push(Shape {
                    page: flow.page,
                    part: flow.part,
                    area,
                    level: anchor.level(flow.layers),
                    wrapped: !anchor.overlaps,
                    color: fill.color,
                    alpha: fill.alpha,
                    unread: false,
                });
            }
            if let Some(anchor) = anchor.filter(|anchor| {
                !flow.unplaced && (unread && anchor.overlaps || grouped && anchor.behind)
            }) {
                // Behind the text it is a background of no one colour, as a picture is. So is
                // a group there, whose shapes are not placed.
                self.shapes.push(Shape {
                    page: flow.page,
                    part: flow.part,
                    area,
                    level: anchor.level(flow.layers),
                    wrapped: false,
                    color: None,
                    alpha: 1.0,
                    unread: true,
                });
            }
            // An anchored box is a layer of its own; an inline one stays in the text's.
            let level = anchor.map_or(flow.level, |anchor| anchor.level(flow.layers));
            let fill = match fill {
                _ if grouped => Backing::Unjudged,
                Some(Fill {
                    color: Some(color),
                    alpha,
                }) if alpha >= 1.0 => Backing::Uniform(color),
                Some(Fill {
                    color: Some(color),
                    alpha,
                }) => Backing::Translucent(color, alpha),
                Some(Fill { color: None, .. }) => Backing::Mixed,
                None => Backing::None,
            };
            open.boxes.extend(
                text_boxes
                    .into_iter()
                    .map(|text_box| (text_box, level, fill)),
            );
        }
    }
}

/// What a table style shades, by the condition it shades it under.
fn table_cells(style: Node<'_, '_>, theme: &Theme) -> HashMap<Condition, Layer> {
    let whole = shading(child(style, "tcPr"), theme).map(|shade| (Condition::Whole, shade));
    elements(style)
        .into_iter()
        .filter(|node| is_w(*node, "tblStylePr"))
        .filter_map(|node| {
            let condition = value(node, "type").and_then(Condition::named)?;
            Some((condition, shading(child(node, "tcPr"), theme)?))
        })
        .chain(whole)
        .collect()
}

/// How a table style formats runs, by the condition it formats them under.
fn table_runs(style: Node<'_, '_>, theme: &Theme) -> HashMap<Condition, RunProperties> {
    let mut runs = HashMap::new();
    runs.insert(
        Condition::Whole,
        RunProperties::read(child(style, "rPr"), theme),
    );
    for node in elements(style)
        .into_iter()
        .filter(|node| is_w(*node, "tblStylePr"))
    {
        let Some(condition) = value(node, "type").and_then(Condition::named) else {
            continue;
        };
        let run = runs.entry(condition).or_default();
        *run = std::mem::take(run).then(&RunProperties::read(child(node, "rPr"), theme));
    }
    runs
}

/// The rows of a table, through content controls but not the tables inside its cells.
fn rows<'a, 'input>(table: Node<'a, 'input>) -> Vec<Node<'a, 'input>> {
    let mut rows = Vec::new();
    let mut pending = elements(table);
    pending.reverse();
    while let Some(node) = pending.pop() {
        if is_w(node, "tr") {
            rows.push(node);
        } else if !is_w(node, "tbl") {
            pending.extend(elements(node).into_iter().rev());
        }
    }
    rows
}

/// The cells of a row, through content controls.
fn cells<'a, 'input>(row: Node<'a, 'input>) -> Vec<Node<'a, 'input>> {
    let mut cells = Vec::new();
    let mut pending = elements(row);
    pending.reverse();
    while let Some(node) = pending.pop() {
        if is_w(node, "tc") {
            cells.push(node);
        } else {
            pending.extend(elements(node).into_iter().rev());
        }
    }
    cells
}

/// The names of the symbol encoded fonts of the font table.
fn symbol_fonts(document: &Document<'_>) -> Vec<String> {
    elements(document.root_element())
        .into_iter()
        .filter(|font| {
            child(*font, "charset").and_then(|charset| value(charset, "val")) == Some("02")
        })
        .filter_map(|font| value(font, "name").map(str::to_owned))
        .collect()
}
