//! DOCX extraction (spec §6.2, ADR 0016 A1). Package parts are read directly and only from
//! memory: no relationship is followed, and a document type declaration is refused.

use std::collections::HashMap;
use std::io::{Cursor, Read};

use ats_core::resumes::{MIN_CONTRAST_RATIO, MIN_EFFECTIVE_SIZE_PT, MIN_HORIZONTAL_SCALE};
use roxmltree::{Document, Node};
use zip::ZipArchive;
use zip::result::ZipError;

use super::text::Collector;
use super::{ExtractError, Extraction};

pub use super::text::MAX_CHARACTERS;

/// The most the parts of one package may expand to, together (ADR 0016 A1).
pub const MAX_EXPANDED_BYTES: usize = 50 * 1024 * 1024;
/// The deepest nesting of body elements that is read.
const MAX_DEPTH: usize = 256;
/// The longest chain of `w:basedOn` that is followed.
const MAX_STYLE_CHAIN: usize = 32;

const W: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
const WHITE: Rgb = Rgb(0xFF, 0xFF, 0xFF);
const BLACK: Rgb = Rgb(0, 0, 0);

pub fn extract(bytes: &[u8]) -> Result<Extraction, ExtractError> {
    let mut package = Package::open(bytes)?;
    let document = package.part("word/document.xml")?;
    let document = document.ok_or(ExtractError::Unreadable)?;
    let styles = package.part("word/styles.xml")?;
    let document = parse(&document)?;
    let styles_document = styles.as_deref().map(parse).transpose()?;
    let styles = styles_document
        .as_ref()
        .map(Styles::read)
        .unwrap_or_default();

    let body = child(document.root_element(), "body").ok_or(ExtractError::Unreadable)?;
    let mut reader = Reader {
        styles,
        text: Collector::default(),
    };
    reader.blocks(body, None, 0)?;
    reader.text.finish()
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
    node.children().find(|child| is_w(*child, name))
}

fn value<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    node.attribute((W, name))
}

#[derive(Debug, Clone, Copy)]
struct Rgb(u8, u8, u8);

impl Rgb {
    /// Six hexadecimal digits; `auto` and anything else give nothing.
    fn parse(hex: &str) -> Option<Self> {
        if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let [_, red, green, blue] = u32::from_str_radix(hex, 16).ok()?.to_be_bytes();
        Some(Self(red, green, blue))
    }

    fn highlight(name: &str) -> Option<Self> {
        Some(match name {
            "black" => BLACK,
            "blue" => Self(0, 0, 0xFF),
            "cyan" => Self(0, 0xFF, 0xFF),
            "green" => Self(0, 0xFF, 0),
            "magenta" => Self(0xFF, 0, 0xFF),
            "red" => Self(0xFF, 0, 0),
            "yellow" => Self(0xFF, 0xFF, 0),
            "white" => WHITE,
            "darkBlue" => Self(0, 0, 0x8B),
            "darkCyan" => Self(0, 0x8B, 0x8B),
            "darkGreen" => Self(0, 0x64, 0),
            "darkMagenta" => Self(0x8B, 0, 0x8B),
            "darkRed" => Self(0x8B, 0, 0),
            "darkYellow" => Self(0x80, 0x80, 0),
            "darkGray" => Self(0xA9, 0xA9, 0xA9),
            "lightGray" => Self(0xD3, 0xD3, 0xD3),
            _ => return None,
        })
    }

    /// WCAG 2 relative luminance.
    fn luminance(self) -> f64 {
        let linear = |channel: u8| {
            let c = f64::from(channel) / 255.0;
            if c <= 0.040_45 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(self.0) + 0.7152 * linear(self.1) + 0.0722 * linear(self.2)
    }

    fn contrast(self, other: Self) -> f64 {
        let (a, b) = (self.luminance(), other.luminance());
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }
}

/// The fill of the `w:shd` in a properties element.
fn shading(properties: Option<Node<'_, '_>>) -> Option<Rgb> {
    properties
        .and_then(|properties| child(properties, "shd"))
        .and_then(|shade| value(shade, "fill"))
        .and_then(Rgb::parse)
}

/// The run properties the rules judge, each absent until some level sets it.
#[derive(Debug, Clone, Copy, Default)]
struct RunProperties {
    vanish: Option<bool>,
    spec_vanish: Option<bool>,
    /// `Some(None)` is `auto`.
    color: Option<Option<Rgb>>,
    half_points: Option<f64>,
    scale_percent: Option<f64>,
    highlight: Option<Option<Rgb>>,
    shade: Option<Rgb>,
}

impl RunProperties {
    fn read(properties: Option<Node<'_, '_>>) -> Self {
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
            color: of("color").map(Rgb::parse),
            half_points: number("sz"),
            scale_percent: number("w"),
            highlight: of("highlight").map(Rgb::highlight),
            shade: shading(Some(properties)),
        }
    }

    /// `self` with every property `over` sets.
    fn then(self, over: Self) -> Self {
        Self {
            vanish: over.vanish.or(self.vanish),
            spec_vanish: over.spec_vanish.or(self.spec_vanish),
            color: over.color.or(self.color),
            half_points: over.half_points.or(self.half_points),
            scale_percent: over.scale_percent.or(self.scale_percent),
            highlight: over.highlight.or(self.highlight),
            shade: over.shade.or(self.shade),
        }
    }

    /// Whether a reader cannot see a run with these effective properties on `block`, the
    /// background of its paragraph.
    fn hides(self, block: Rgb) -> bool {
        let background = self.highlight.flatten().or(self.shade).unwrap_or(block);
        let color = match self.color.flatten() {
            Some(color) => color,
            // `auto`: black on a light background and white on a dark one.
            None if background.contrast(BLACK) >= background.contrast(WHITE) => BLACK,
            None => WHITE,
        };
        self.vanish == Some(true)
            || self.spec_vanish == Some(true)
            || self
                .half_points
                .is_some_and(|size| size / 2.0 < MIN_EFFECTIVE_SIZE_PT)
            || self
                .scale_percent
                .is_some_and(|scale| scale / 100.0 < MIN_HORIZONTAL_SCALE)
            || color.contrast(background) < MIN_CONTRAST_RATIO
    }
}

#[derive(Default)]
struct Style<'a> {
    based_on: Option<&'a str>,
    run: RunProperties,
    shade: Option<Rgb>,
}

#[derive(Default)]
struct Styles<'a> {
    defaults: RunProperties,
    default_paragraph: Option<&'a str>,
    by_id: HashMap<&'a str, Style<'a>>,
}

impl<'a> Styles<'a> {
    fn read(document: &'a Document<'_>) -> Self {
        let root = document.root_element();
        let mut styles = Styles {
            defaults: RunProperties::read(
                child(root, "docDefaults")
                    .and_then(|node| child(node, "rPrDefault"))
                    .and_then(|node| child(node, "rPr")),
            ),
            ..Styles::default()
        };
        for node in root.children().filter(|node| is_w(*node, "style")) {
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
                run: RunProperties::read(child(node, "rPr")),
                shade: shading(child(node, "pPr")),
            };
            styles.by_id.insert(id, style);
        }
        styles
    }

    /// A style with what it inherits: its run properties and its paragraph shading.
    fn resolve(&self, id: Option<&str>) -> (RunProperties, Option<Rgb>) {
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
            .iter()
            .rev()
            .fold((RunProperties::default(), None), |(run, shade), style| {
                (run.then(style.run), style.shade.or(shade))
            })
    }
}

/// The style and the background a paragraph gives its runs.
struct Paragraph {
    run: RunProperties,
    background: Rgb,
}

struct Reader<'a> {
    styles: Styles<'a>,
    text: Collector,
}

impl Reader<'_> {
    /// Body content, down to its paragraphs. `cell` is the shading of the enclosing table cell.
    fn blocks(
        &mut self,
        node: Node<'_, '_>,
        cell: Option<Rgb>,
        depth: usize,
    ) -> Result<(), ExtractError> {
        if depth > MAX_DEPTH {
            return Err(ExtractError::Unreadable);
        }
        for node in node.children().filter(Node::is_element) {
            if is_w(node, "p") {
                let paragraph = self.paragraph(node, cell);
                self.inline(node, &paragraph, depth + 1)?;
                self.text.end_line();
            } else if is_w(node, "tc") {
                let fill = shading(child(node, "tcPr")).or(cell);
                self.blocks(node, fill, depth + 1)?;
            } else {
                self.blocks(node, cell, depth + 1)?;
            }
        }
        Ok(())
    }

    fn paragraph(&self, node: Node<'_, '_>, cell: Option<Rgb>) -> Paragraph {
        let properties = child(node, "pPr");
        let style = properties
            .and_then(|properties| child(properties, "pStyle"))
            .and_then(|style| value(style, "val"))
            .or(self.styles.default_paragraph);
        let (run, style_shade) = self.styles.resolve(style);
        Paragraph {
            run,
            background: shading(properties)
                .or(style_shade)
                .or(cell)
                .unwrap_or(WHITE),
        }
    }

    /// The runs of a paragraph, inside hyperlinks, fields and insertions too. Deleted and
    /// moved-away revisions are not shown, so they are not read.
    fn inline(
        &mut self,
        node: Node<'_, '_>,
        paragraph: &Paragraph,
        depth: usize,
    ) -> Result<(), ExtractError> {
        if depth > MAX_DEPTH {
            return Err(ExtractError::Unreadable);
        }
        for node in node.children().filter(Node::is_element) {
            if is_w(node, "r") {
                self.run(node, paragraph)?;
            } else if !["pPr", "del", "moveFrom"]
                .iter()
                .any(|name| is_w(node, name))
            {
                self.inline(node, paragraph, depth + 1)?;
            }
        }
        Ok(())
    }

    fn run(&mut self, node: Node<'_, '_>, paragraph: &Paragraph) -> Result<(), ExtractError> {
        let properties = child(node, "rPr");
        let character = properties
            .and_then(|properties| child(properties, "rStyle"))
            .and_then(|style| value(style, "val"));
        let (character, _) = self.styles.resolve(character);
        let direct = RunProperties::read(properties);
        let mut effective = self
            .styles
            .defaults
            .then(paragraph.run)
            .then(character)
            .then(direct);
        // A toggle that both styles set is off, unless direct formatting says (ECMA-376 17.7.3).
        if direct.vanish.is_none()
            && paragraph.run.vanish == Some(true)
            && character.vanish == Some(true)
        {
            effective.vanish = Some(false);
        }
        let hidden = effective.hides(paragraph.background);
        for content in node.children().filter(Node::is_element) {
            if is_w(content, "t") {
                self.text.push(content.text().unwrap_or_default(), hidden)?;
            } else if is_w(content, "tab") {
                self.text.push("\t", hidden)?;
            } else if is_w(content, "br") || is_w(content, "cr") {
                self.text.push("\n", hidden)?;
            }
        }
        Ok(())
    }
}
