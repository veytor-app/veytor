//! DOCX extraction (spec §6.2, ADR 0016 A1). Package parts are read directly and only from
//! memory: no relationship is followed, and a document type declaration is refused.

use std::collections::HashMap;
use std::io::{Cursor, Read};

use ats_core::resumes::{
    MIN_CONTRAST_RATIO, MIN_EFFECTIVE_SIZE_PT, MIN_HORIZONTAL_SCALE, MIN_OPACITY,
};
use roxmltree::{Document, Node};
use zip::ZipArchive;
use zip::result::ZipError;

mod compat;
mod paint;

use compat::elements;
use paint::{BLACK, Paint, Rgb, Stop, Theme, WHITE};

use super::ExtractError;
use super::text::Collector;

pub use super::Extraction;
pub use super::text::MAX_CHARACTERS;

/// The most the parts of one package may expand to, together (ADR 0016 A1).
pub const MAX_EXPANDED_BYTES: usize = 50 * 1024 * 1024;
/// The deepest nesting of body elements that is read.
const MAX_DEPTH: usize = 256;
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
    let page = settings
        .filter(|settings| child(settings.root_element(), "displayBackgroundShape").is_some())
        .and_then(|_| page_background(document.root_element(), &theme))
        .unwrap_or(WHITE);

    let body = child(document.root_element(), "body").ok_or(ExtractError::Unreadable)?;
    let mut reader = Reader {
        styles,
        theme,
        page,
        symbol_fonts,
        squeezed: Vec::new(),
        text: Collector::default(),
    };
    reader.blocks(body, None, 0)?;
    reader.text.finish()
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

    /// Whether a reader cannot see a run with these effective properties on `block`, the
    /// background of its paragraph.
    fn hides(&self, block: Rgb) -> bool {
        let background = self.highlight.flatten().or(self.shade).unwrap_or(block);
        self.vanish == Some(true)
            || self.spec_vanish == Some(true)
            || self
                .half_points
                .is_some_and(|size| size / 2.0 < MIN_EFFECTIVE_SIZE_PT)
            || self
                .scale_percent
                .is_some_and(|scale| scale / 100.0 < MIN_HORIZONTAL_SCALE)
            || self.overprints()
            || !self.paint(background).iter().any(|stop| {
                stop.alpha >= MIN_OPACITY
                    && stop.color.over(background, stop.alpha).contrast(background)
                        >= MIN_CONTRAST_RATIO
            })
    }

    /// The width of one glyph, in twips, by the line estimate.
    fn advance(&self) -> f64 {
        // A half-point is ten twips.
        self.half_points.unwrap_or(DEFAULT_HALF_POINTS) * 10.0 * ADVANCE_EM
    }

    /// Whether the glyphs print over one another.
    fn overprints(&self) -> bool {
        self.spacing
            .is_some_and(|spacing| spacing < 0.0 && -spacing >= self.advance())
    }

    /// What draws the glyphs: a text fill replaces the colour, and when it paints nothing
    /// the outline is what is seen.
    fn paint(&self, background: Rgb) -> Paint {
        match &self.text_fill {
            Some(fill) if fill.is_empty() => self.text_outline.clone().unwrap_or_default(),
            Some(fill) => fill.clone(),
            None => {
                let color = self.color.flatten().unwrap_or(
                    // `auto`: black on a light background and white on a dark one.
                    if background.contrast(BLACK) >= background.contrast(WHITE) {
                        BLACK
                    } else {
                        WHITE
                    },
                );
                vec![Stop { color, alpha: 1.0 }]
            }
        }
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
    fn read(document: &'a Document<'_>, theme: &Theme) -> Self {
        let root = document.root_element();
        let mut styles = Styles {
            defaults: RunProperties::read(
                child(root, "docDefaults")
                    .and_then(|node| child(node, "rPrDefault"))
                    .and_then(|node| child(node, "rPr")),
                theme,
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
                shade: shading(child(node, "pPr"), theme),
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
                (run.then(&style.run), style.shade.or(shade))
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
    theme: Theme,
    /// The displayed page background, else white.
    page: Rgb,
    /// The fonts the font table declares symbol encoded.
    symbol_fonts: Vec<String>,
    /// The `w:fitText` regions of the current paragraph that are too narrow to read.
    squeezed: Vec<String>,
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
        for node in elements(node) {
            if is_w(node, "p") {
                let paragraph = self.paragraph(node, cell);
                self.squeezed = self.squeezed_regions(node, &paragraph);
                self.inline(node, &paragraph, depth + 1)?;
                self.text.end_line();
            } else if is_w(node, "tc") {
                let fill = shading(child(node, "tcPr"), &self.theme).or(cell);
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
            background: shading(properties, &self.theme)
                .or(style_shade)
                .or(cell)
                .unwrap_or(self.page),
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
        for node in elements(node) {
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

    /// The properties of a run after the style hierarchy.
    fn effective(&self, run: Node<'_, '_>, paragraph: &Paragraph) -> RunProperties {
        let properties = child(run, "rPr");
        let character = properties
            .and_then(|properties| child(properties, "rStyle"))
            .and_then(|style| value(style, "val"));
        let (character, _) = self.styles.resolve(character);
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

    fn run(&mut self, node: Node<'_, '_>, paragraph: &Paragraph) -> Result<(), ExtractError> {
        let effective = self.effective(node, paragraph);
        let squeezed = child(node, "rPr")
            .and_then(|properties| child(properties, "fitText"))
            .is_some_and(|fit| {
                let id = value(fit, "id").unwrap_or_default();
                self.squeezed.iter().any(|region| region == id)
            });
        let hidden = squeezed
            || effective.hides(paragraph.background)
            || effective
                .fonts
                .iter()
                .flatten()
                .any(|font| self.is_symbol_font(font));
        for content in elements(node) {
            if is_w(content, "t") {
                self.text.push(content.text().unwrap_or_default(), hidden)?;
            } else if is_w(content, "tab") {
                self.text.push("\t", hidden)?;
            } else if is_w(content, "br") || is_w(content, "cr") {
                self.text.push("\n", hidden)?;
            } else if is_w(content, "sym") {
                // A symbol character is never what a reader reads as text.
                let symbol = value(content, "char")
                    .and_then(|code| u32::from_str_radix(code, 16).ok())
                    .and_then(char::from_u32)
                    .unwrap_or(char::REPLACEMENT_CHARACTER);
                self.text.push(symbol.encode_utf8(&mut [0; 4]), true)?;
            }
        }
        Ok(())
    }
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
