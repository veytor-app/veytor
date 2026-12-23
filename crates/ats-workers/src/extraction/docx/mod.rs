//! DOCX extraction (spec §6.2, ADR 0016 A1). Package parts are read directly and only from
//! memory: no relationship is followed, and a document type declaration is refused.

use std::collections::HashMap;
use std::io::{Cursor, Read};

use ats_core::resumes::{
    HiddenTextLimit, MIN_CONTRAST_RATIO, MIN_COVERED_OPACITY, MIN_EFFECTIVE_SIZE_PT,
    MIN_HORIZONTAL_SCALE, MIN_OPACITY, PageSpan,
};
use roxmltree::{Document, Node};
use zip::ZipArchive;
use zip::result::ZipError;

mod compat;
mod drawing;
mod layout;
mod paint;

use compat::elements;
use drawing::{Drawing, TextBox};
use layout::{Align, BODY_Z, Flow, Item, Line, Lines, Piece, Section, Shape};
use paint::{BLACK, Paint, Rgb, Stop, Theme, WHITE};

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
    let document = package.part("word/document.xml")?;
    let document = document.ok_or(ExtractError::Unreadable)?;
    let styles = package.part("word/styles.xml")?;
    let theme = package.part("word/theme/theme1.xml")?;
    let settings = package.part("word/settings.xml")?;
    let fonts = package.part("word/fontTable.xml")?;
    let symbol_fonts = fonts
        .as_deref()
        .map(parse)
        .transpose()?
        .map(|fonts| symbol_fonts(&fonts))
        .unwrap_or_default();
    let document = parse(&document)?;
    let theme = theme
        .as_deref()
        .map(parse)
        .transpose()?
        .map(|theme| Theme::read(&theme))
        .unwrap_or_default();
    let styles_document = styles.as_deref().map(parse).transpose()?;
    let styles = styles_document
        .as_ref()
        .map(|styles| Styles::read(styles, &theme))
        .unwrap_or_default();
    let settings = settings.as_deref().map(parse).transpose()?;
    let settings_shown = settings
        .as_ref()
        .is_some_and(|settings| child(settings.root_element(), "displayBackgroundShape").is_some());
    let page = Some(())
        .filter(|()| settings_shown)
        .and_then(|_| page_background(document.root_element(), &theme))
        .unwrap_or(WHITE);

    let body = child(document.root_element(), "body").ok_or(ExtractError::Unreadable)?;
    let sections = sections(body);
    let mut flow = Flow::body(sections[0]);
    let mut reader = Reader {
        styles,
        theme,
        symbol_fonts,
        squeezed: Vec::new(),
        sections,
        section: 0,
        frame: None,
        items: Vec::new(),
        shapes: Vec::new(),
        boxes: 0,
        characters: 0,
        unchecked: Vec::new(),
    };
    reader.blocks(body, &mut flow, None, 0)?;
    if fonts
        .as_deref()
        .is_some_and(|fonts| fonts.contains(":embed"))
    {
        note(&mut reader.unchecked, HiddenTextLimit::EmbeddedFont);
    }
    if settings_shown && child(document.root_element(), "background").is_some_and(has_elements) {
        note(&mut reader.unchecked, HiddenTextLimit::PictureBackground);
    }
    if styles_document
        .as_ref()
        .is_some_and(|styles| styles.descendants().any(is_pattern))
    {
        note(&mut reader.unchecked, HiddenTextLimit::PictureBackground);
    }
    emit(&reader.items, &reader.shapes, page, reader.unchecked)
}

fn note(limits: &mut Vec<HiddenTextLimit>, limit: HiddenTextLimit) {
    if !limits.contains(&limit) {
        limits.push(limit);
    }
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

/// The sections of the body in order: each ends at the paragraph that holds its properties,
/// and the last one's sit at the end of the body.
fn sections(body: Node<'_, '_>) -> Vec<Section> {
    let read = |properties: Node<'_, '_>| {
        let mut section = Section::default();
        let of = |element, name| {
            child(properties, element)
                .and_then(|node| value(node, name))
                .and_then(|v| v.parse::<f64>().ok())
        };
        section.width = of("pgSz", "w").unwrap_or(section.width);
        section.height = of("pgSz", "h").unwrap_or(section.height);
        for (name, margin) in [
            ("top", &mut section.top),
            ("bottom", &mut section.bottom),
            ("left", &mut section.left),
            ("right", &mut section.right),
        ] {
            // A negative margin means the same distance, with the header allowed over it.
            *margin = of("pgMar", name).map_or(*margin, f64::abs);
        }
        section
    };
    let mut sections: Vec<Section> = body
        .descendants()
        .filter(|node| is_w(*node, "sectPr"))
        .map(read)
        .collect();
    if sections.is_empty() {
        sections.push(Section::default());
    }
    sections
}

/// The second pass: with every line and shape placed, judges what lies under and over each
/// piece and collects the text.
fn emit(
    items: &[Item],
    shapes: &[Shape],
    page: Rgb,
    mut unchecked: Vec<HiddenTextLimit>,
) -> Result<Extraction, ExtractError> {
    let mut text = Collector::default();
    for item in items {
        match item {
            Item::Piece(piece) => {
                let shown = shows(piece, shapes, page);
                if shown && !piece.text.trim().is_empty() {
                    for limit in limits_at(piece, shapes) {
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

/// The limits the shapes around a visible line bring.
fn limits_at(piece: &Piece, shapes: &[Shape]) -> impl Iterator<Item = HiddenTextLimit> {
    let near = || {
        shapes
            .iter()
            .filter(|shape| shape.page == piece.page && shape.area.overlaps(piece.line))
    };
    let picture = near().any(|shape| shape.color.is_none() && (shape.behind || shape.z > piece.z));
    let buried = piece.line.buried(
        near()
            .filter(|shape| !shape.behind && shape.z > piece.z && shape.alpha >= COVERS)
            .map(|shape| shape.area),
    );
    [
        picture.then_some(HiddenTextLimit::PictureBackground),
        buried.then_some(HiddenTextLimit::MultiShapeCover),
    ]
    .into_iter()
    .flatten()
}

/// Whether a reader sees `piece`: not covered, and in contrast with what is under it.
fn shows(piece: &Piece, shapes: &[Shape], page: Rgb) -> bool {
    if piece.hidden {
        return false;
    }
    let over: Vec<&Shape> = shapes
        .iter()
        .filter(|shape| shape.page == piece.page && shape.area.contains(piece.line))
        .collect();
    let mut veils: Vec<&&Shape> = over
        .iter()
        .filter(|shape| !shape.behind && shape.z > piece.z)
        .collect();
    if veils.iter().any(|shape| shape.alpha >= COVERS) {
        return false;
    }
    veils.sort_by_key(|shape| shape.z);
    let background = piece.shade.unwrap_or_else(|| {
        over.iter()
            .filter(|shape| shape.behind)
            .fold(piece.fill.unwrap_or(page), |under, shape| {
                shape
                    .color
                    .map_or(under, |color| color.over(under, shape.alpha))
            })
    });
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

struct Package<'a> {
    archive: ZipArchive<Cursor<&'a [u8]>>,
    /// What is left of [`MAX_EXPANDED_BYTES`].
    budget: usize,
}

impl<'a> Package<'a> {
    fn open(bytes: &'a [u8]) -> Result<Self, ExtractError> {
        let archive = ZipArchive::new(Cursor::new(bytes)).map_err(|_| ExtractError::Unreadable)?;
        Ok(Self {
            archive,
            budget: MAX_EXPANDED_BYTES,
        })
    }

    /// A part as text; `None` when the package has no such part. The declared size is not
    /// trusted: the budget bounds what is actually expanded.
    fn part(&mut self, name: &str) -> Result<Option<String>, ExtractError> {
        let file = match self.archive.by_name(name) {
            Ok(file) => file,
            Err(ZipError::FileNotFound) => return Ok(None),
            Err(_) => return Err(ExtractError::Unreadable),
        };
        let mut content = Vec::new();
        file.take(self.budget as u64 + 1)
            .read_to_end(&mut content)
            .map_err(|_| ExtractError::Unreadable)?;
        self.budget = self
            .budget
            .checked_sub(content.len())
            .ok_or(ExtractError::TooLarge)?;
        String::from_utf8(content)
            .map(Some)
            .map_err(|_| ExtractError::Unreadable)
    }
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

/// The fill of the `w:shd` in a properties element, its theme fill first.
fn shading(properties: Option<Node<'_, '_>>, theme: &Theme) -> Option<Rgb> {
    let shade = child(properties?, "shd")?;
    // A solid pattern paints its colour over the whole fill.
    if value(shade, "val") == Some("solid") {
        return theme
            .resolve(
                value(shade, "themeColor"),
                value(shade, "themeTint"),
                value(shade, "themeShade"),
            )
            .or_else(|| value(shade, "color").and_then(Rgb::parse))
            .or(Some(BLACK));
    }
    theme
        .resolve(
            value(shade, "themeFill"),
            value(shade, "themeFillTint"),
            value(shade, "themeFillShade"),
        )
        .or_else(|| value(shade, "fill").and_then(Rgb::parse))
}

/// A `w14` text effect of a properties element.
fn text_effect(properties: Node<'_, '_>, name: &str, theme: &Theme) -> Option<Paint> {
    elements(properties)
        .into_iter()
        .find(|node| node.has_tag_name((W14, name)))
        .and_then(|node| paint::effect(node, theme))
}

/// The run properties the rules judge, each absent until some level sets it.
#[derive(Debug, Clone, Default)]
struct RunProperties {
    vanish: Option<bool>,
    spec_vanish: Option<bool>,
    /// `Some(None)` is `auto`.
    color: Option<Option<Rgb>>,
    half_points: Option<f64>,
    scale_percent: Option<f64>,
    highlight: Option<Option<Rgb>>,
    shade: Option<Rgb>,
    text_fill: Option<Paint>,
    text_outline: Option<Paint>,
    /// The fonts of Latin and of other text: `w:ascii` and `w:hAnsi`.
    fonts: [Option<String>; 2],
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
        Self {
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
            scale_percent: number("w"),
            highlight: of("highlight").map(Rgb::highlight),
            shade: shading(Some(properties), theme),
            text_fill: text_effect(properties, "textFill", theme),
            text_outline: text_effect(properties, "textOutline", theme),
            fonts: ["ascii", "hAnsi"].map(|slot| {
                child(properties, "rFonts")
                    .and_then(|fonts| value(fonts, slot))
                    .map(str::to_owned)
            }),
            spacing: number("spacing"),
        }
    }

    /// `self` with every property `over` sets.
    fn then(self, over: &Self) -> Self {
        Self {
            vanish: over.vanish.or(self.vanish),
            spec_vanish: over.spec_vanish.or(self.spec_vanish),
            color: over.color.or(self.color),
            half_points: over.half_points.or(self.half_points),
            scale_percent: over.scale_percent.or(self.scale_percent),
            highlight: over.highlight.or(self.highlight),
            shade: over.shade.or(self.shade),
            text_fill: over.text_fill.clone().or(self.text_fill),
            text_outline: over.text_outline.clone().or(self.text_outline),
            fonts: {
                let [ascii, h_ansi] = self.fonts;
                [
                    over.fonts[0].clone().or(ascii),
                    over.fonts[1].clone().or(h_ansi),
                ]
            },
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
    shade: Option<Rgb>,
}

#[derive(Default)]
struct Styles<'a> {
    defaults: RunProperties,
    paragraph_defaults: ParagraphProperties,
    default_paragraph: Option<&'a str>,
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
            let style = Style {
                based_on: child(node, "basedOn").and_then(|node| value(node, "val")),
                run: RunProperties::read(child(node, "rPr"), theme),
                paragraph: ParagraphProperties::read(child(node, "pPr")),
                shade: shading(child(node, "pPr"), theme),
            };
            styles.by_id.insert(id, style);
        }
        styles
    }

    /// A style with what it inherits: its run properties, paragraph properties and shading.
    fn resolve(&self, id: Option<&str>) -> (RunProperties, ParagraphProperties, Option<Rgb>) {
        let mut chain = Vec::new();
        let mut next = id;
        while let Some(style) = next.and_then(|id| self.by_id.get(id)) {
            chain.push(style);
            if chain.len() == MAX_STYLE_CHAIN {
                break;
            }
            next = style.based_on;
        }
        chain.iter().rev().fold(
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
    shade: Option<Rgb>,
}

/// A paragraph being laid out.
struct Open<'a, 'input> {
    paragraph: Paragraph,
    lines: Lines,
    line: Line,
    /// Its text boxes, read after it, each with the depth of its layer.
    boxes: Vec<(TextBox<'a, 'input>, i64, Option<Rgb>)>,
}

/// A frame of exact height, shared by the paragraphs with the same frame properties.
struct Frame {
    key: Vec<(String, String)>,
    bottom: f64,
}

struct Reader<'a> {
    styles: Styles<'a>,
    theme: Theme,
    /// The fonts the font table declares symbol encoded.
    symbol_fonts: Vec<String>,
    /// The `w:fitText` regions of the current paragraph that are too narrow to read.
    squeezed: Vec<String>,
    sections: Vec<Section>,
    section: usize,
    frame: Option<Frame>,
    items: Vec<Item>,
    shapes: Vec<Shape>,
    /// The text boxes being read, one inside another.
    boxes: usize,
    /// The characters laid out, so that the limit stops the first pass too.
    characters: usize,
    unchecked: Vec<HiddenTextLimit>,
}

impl Reader<'_> {
    /// Body content, down to its paragraphs. `cell` is the shading of the enclosing table cell.
    fn blocks(
        &mut self,
        node: Node<'_, '_>,
        flow: &mut Flow,
        cell: Option<Rgb>,
        depth: usize,
    ) -> Result<(), ExtractError> {
        if depth > MAX_DEPTH {
            return Err(ExtractError::Unreadable);
        }
        for node in elements(node) {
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
            } else {
                self.blocks(node, flow, cell, depth + 1)?;
            }
        }
        Ok(())
    }

    /// The cells of a row side by side. A row of exact height clips what does not fit.
    fn row(
        &mut self,
        node: Node<'_, '_>,
        flow: &mut Flow,
        cell: Option<Rgb>,
        depth: usize,
    ) -> Result<(), ExtractError> {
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
        for node in cells {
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
            let fill = shading(child(node, "tcPr"), &self.theme).or(cell);
            self.blocks(node, &mut inner, fill, depth + 1)?;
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

    fn paragraph(&self, node: Node<'_, '_>, cell: Option<Rgb>) -> Paragraph {
        let properties = child(node, "pPr");
        let style = properties
            .and_then(|properties| child(properties, "pStyle"))
            .and_then(|style| value(style, "val"))
            .or(self.styles.default_paragraph);
        let (run, style_properties, style_shade) = self.styles.resolve(style);
        Paragraph {
            run,
            properties: style_properties.then(&ParagraphProperties::read(properties)),
            shade: shading(properties, &self.theme).or(style_shade).or(cell),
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
        cell: Option<Rgb>,
        depth: usize,
    ) -> Result<(), ExtractError> {
        let paragraph = self.paragraph(node, cell);
        if let Some(properties) = child(node, "pPr") {
            if child(properties, "shd").is_some_and(is_pattern) {
                note(&mut self.unchecked, HiddenTextLimit::PictureBackground);
            }
            // A frame placed by coordinates is not where the flow puts it.
            if child(properties, "framePr").is_some_and(|frame| {
                ["x", "y", "xAlign", "yAlign"]
                    .iter()
                    .any(|name| value(frame, name).is_some())
            }) {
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
        let mark = self.styles.defaults.clone().then(&open.paragraph.run);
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
        for (text_box, z, fill) in open.boxes {
            self.text_box(&text_box, flow, z, fill, depth + 1)?;
        }
        if ends_section {
            self.section = (self.section + 1).min(self.sections.len() - 1);
            flow.section = self.sections[self.section];
            flow.left = flow.section.left;
            flow.width = flow.section.text_width();
        }
        Ok(())
    }

    fn text_box(
        &mut self,
        text_box: &TextBox<'_, '_>,
        anchor: &Flow,
        z: i64,
        fill: Option<Rgb>,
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
            z,
            fill,
            ..*anchor
        };
        self.boxes += 1;
        let frame = self.frame.take();
        self.blocks(text_box.content, &mut flow, None, depth)?;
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
                self.run(node, open, flow)?;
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
            .styles
            .defaults
            .clone()
            .then(&paragraph.run)
            .then(&character)
            .then(&direct);
        // A toggle that both styles set is off, unless direct formatting says (ECMA-376 17.7.3).
        if direct.vanish.is_none()
            && paragraph.run.vanish == Some(true)
            && character.vanish == Some(true)
        {
            effective.vanish = Some(false);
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
        let hidden = squeezed
            || effective.illegible()
            || effective
                .fonts
                .iter()
                .flatten()
                .any(|font| self.is_symbol_font(font));
        let shade = effective
            .highlight
            .flatten()
            .or(effective.shade)
            .or(open.paragraph.shade);
        let paint = effective.paint();
        let (z, fill) = (flow.z, flow.fill);
        let piece = |hidden: bool| {
            let paint = paint.clone();
            move |text| Piece {
                text,
                z,
                hidden,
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
            } else if is_w(content, "tab") {
                ("\t", false)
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
            } else {
                if is_w(content, "drawing") {
                    self.drawing(content, open, flow);
                } else if is_w(content, "pict") {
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
                                (text_box, flow.z, flow.fill)
                            }),
                    );
                }
                continue;
            };
            self.characters += text.chars().count();
            if self.characters > MAX_CHARACTERS {
                return Err(ExtractError::TooLarge);
            }
            open.lines.add(
                flow,
                &mut self.items,
                &mut open.line,
                text,
                effective.extent(),
                &piece(hidden || symbol),
            );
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
            } = drawing::read(node, flow, &self.theme);
            if unplaced {
                note(&mut self.unchecked, HiddenTextLimit::UnplacedLine);
            }
            if let (Some(anchor), Some(fill)) = (anchor, fill) {
                self.shapes.push(Shape {
                    page: flow.page,
                    area,
                    z: anchor.z,
                    behind: anchor.behind,
                    color: fill.color,
                    alpha: fill.alpha,
                });
            }
            // An anchored box is a layer of its own; an inline one stays in the text's.
            let z = anchor.map_or(
                flow.z,
                |anchor| {
                    if anchor.behind { BODY_Z } else { anchor.z }
                },
            );
            let fill = fill.and_then(|fill| fill.color);
            open.boxes
                .extend(text_boxes.into_iter().map(|text_box| (text_box, z, fill)));
        }
    }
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
