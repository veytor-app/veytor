//! What a font's codes stand for: the characters a model would read, the glyph a reader sees,
//! and whether the two can be checked against each other.

use std::collections::HashMap;

use ats_core::resumes::HiddenTextLimit;
use lopdf::content::Content;
use lopdf::{Dictionary, Document, Object, Stream};
use ttf_parser::{Face, GlyphId, OutlineBuilder, cff};

use super::geometry::{Matrix, Point, curve};
use super::{Budget, number, resolve};
use crate::extraction::ExtractError;

/// The most mappings read from one `ToUnicode` map or width array.
const MAX_MAPPINGS: usize = 70_000;
/// The advance of a glyph whose font does not give one, over the font size.
const ADVANCE_EM: f64 = 0.5;

/// One code of a font as it is shown.
pub(super) struct GlyphShape {
    /// The characters a model would read.
    pub(super) text: String,
    /// The advance over the font size.
    pub(super) width: f64,
    /// The height of its outline over the font size, for a letter or a digit whose outline is
    /// read.
    pub(super) outline_height: Option<f64>,
    /// The text mapping gives other characters than the glyph shows.
    pub(super) disagrees: bool,
    /// Its paint is not the page's and is not read, so contrast is not judged.
    pub(super) unread: bool,
    /// Its advance is not known, so neither is where it and what follows it lie.
    pub(super) unplaced: bool,
    pub(super) limits: Vec<HiddenTextLimit>,
}

/// An embedded font program.
enum Program {
    /// TrueType or OpenType.
    Sfnt(Vec<u8>),
    /// A bare compact font.
    Cff(Vec<u8>),
}

pub(super) struct Font {
    /// A composite font: two bytes a code.
    composite: bool,
    /// Whether a code of the font may differ from the CID it stands for.
    coded: bool,
    to_unicode: HashMap<u32, String>,
    /// For a simple font, the glyph name of each code and its characters.
    names: HashMap<u32, (Option<Vec<u8>>, Option<String>)>,
    widths: HashMap<u32, f64>,
    default_width: f64,
    program: Option<Program>,
    /// Composite fonts: the glyph of each character code, when the map is not the identity.
    cid_to_gid: Option<Vec<u16>>,
    /// The characters each glyph has in the font's own character map.
    characters: HashMap<u16, Vec<char>>,
    /// Type 3: what each code's procedure paints.
    paints: Option<HashMap<u32, Procedure>>,
    /// Type 3: whether the em is that of the tallest glyph.
    scaled_by_tallest: bool,
    /// Type 3: how the font's matrix scales the height of its glyphs.
    height_factor: f64,
}

/// A Type 3 glyph procedure as far as it is read.
#[derive(Debug, Clone, Copy)]
struct Procedure {
    painted: Painted,
    /// Whether it sets how it is painted, instead of taking the page's colour.
    own_paint: bool,
}

/// What a Type 3 glyph procedure paints.
#[derive(Debug, Clone, Copy)]
enum Painted {
    Nothing,
    /// Paths and images, this high over the font size.
    Height(f64),
    /// A form, a shading or text, whose paint is not measured.
    Unchecked,
}

impl Font {
    pub(super) fn height_factor(&self) -> f64 {
        self.height_factor
    }

    pub(super) fn two_byte(&self) -> bool {
        self.composite
    }

    pub(super) fn codes<'b>(&self, bytes: &'b [u8]) -> impl Iterator<Item = u32> + 'b {
        bytes
            .chunks(if self.composite { 2 } else { 1 })
            .map(|code| {
                code.iter()
                    .fold(0, |code, byte| code << 8 | u32::from(*byte))
            })
    }

    pub(super) fn read(
        document: &Document,
        budget: &Budget,
        dictionary: &Dictionary,
    ) -> Result<Self, ExtractError> {
        let get = |dictionary: &'_ Dictionary, key: &[u8]| {
            dictionary
                .get(key)
                .ok()
                .and_then(|object| resolve(document, object))
                .cloned()
        };
        let subtype = get(dictionary, b"Subtype");
        let subtype = subtype.as_ref().and_then(|s| s.as_name().ok());
        let composite = subtype == Some(b"Type0");
        let mut font = Self {
            composite,
            coded: false,
            to_unicode: HashMap::new(),
            names: HashMap::new(),
            widths: HashMap::new(),
            default_width: if composite { 1.0 } else { ADVANCE_EM },
            program: None,
            cid_to_gid: None,
            characters: HashMap::new(),
            paints: None,
            scaled_by_tallest: false,
            height_factor: 1.0,
        };
        if let Some(Object::Stream(map)) = get(dictionary, b"ToUnicode") {
            font.to_unicode = to_unicode(&budget.read(&map)?);
        }

        let descendant = if composite {
            get(dictionary, b"DescendantFonts")
                .and_then(|fonts| fonts.as_array().ok().and_then(|f| f.first().cloned()))
                .and_then(|font| resolve(document, &font).and_then(|f| f.as_dict().ok().cloned()))
        } else {
            None
        };
        let described = descendant.as_ref().unwrap_or(dictionary);
        let descriptor = get(described, b"FontDescriptor").and_then(|d| d.as_dict().ok().cloned());
        if let Some(descriptor) = &descriptor {
            for key in [b"FontFile2".as_slice(), b"FontFile3"] {
                if let Some(Object::Stream(file)) = get(descriptor, key) {
                    font.program = Some(program(document, budget, &file)?);
                }
            }
        }

        if composite {
            // Only under the identity maps is a code its CID.
            font.coded = !matches!(
                get(dictionary, b"Encoding")
                    .as_ref()
                    .and_then(|encoding| encoding.as_name().ok()),
                Some(b"Identity-H" | b"Identity-V")
            );
            font.read_composite(document, budget, described)?;
        } else {
            let embedded = descriptor
                .as_ref()
                .is_some_and(|d| d.has(b"FontFile") || d.has(b"FontFile2") || d.has(b"FontFile3"));
            let symbolic = descriptor
                .as_ref()
                .and_then(|d| get(d, b"Flags"))
                .and_then(|flags| flags.as_i64().ok())
                .is_some_and(|flags| flags & 4 != 0);
            font.read_simple(document, dictionary, embedded && symbolic);
            if subtype == Some(b"Type3") {
                font.read_type3(document, budget, dictionary)?;
            }
        }
        Ok(font)
    }

    fn read_composite(
        &mut self,
        document: &Document,
        budget: &Budget,
        descendant: &Dictionary,
    ) -> Result<(), ExtractError> {
        let get = |key: &[u8]| {
            descendant
                .get(key)
                .ok()
                .and_then(|object| resolve(document, object))
        };
        if let Some(width) = get(b"DW").and_then(number) {
            self.default_width = width / 1000.0;
        }
        // `c [w1 w2 ...]` or `first last w`.
        let widths = get(b"W")
            .filter(|_| !self.coded)
            .and_then(|w| w.as_array().ok())
            .map_or(&[][..], Vec::as_slice);
        let mut rest = widths.iter().filter_map(|w| resolve(document, w));
        while let (Some(first), Some(second)) = (rest.next(), rest.next()) {
            let Some(first) = number(first).and_then(code) else {
                break;
            };
            if let Object::Array(list) = second {
                for (code, width) in (first..).zip(list) {
                    if let Some(width) = resolve(document, width).and_then(number) {
                        self.widths.insert(code, width / 1000.0);
                    }
                }
            } else if let (Some(last), Some(width)) =
                (number(second).and_then(code), rest.next().and_then(number))
            {
                for code in first..=last.min(0xFFFF) {
                    self.widths.insert(code, width / 1000.0);
                }
            }
            if self.widths.len() > MAX_MAPPINGS {
                return Err(ExtractError::TooLarge);
            }
        }
        if let Some(Object::Stream(map)) = get(b"CIDToGIDMap") {
            self.cid_to_gid = Some(
                budget
                    .read(map)?
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|pair| u16::from_be_bytes(*pair))
                    .collect(),
            );
        }
        if let Some(Program::Sfnt(data)) = &self.program
            && let Ok(face) = Face::parse(data, 0)
        {
            self.characters = character_map(&face);
        }
        Ok(())
    }

    fn read_simple(&mut self, document: &Document, dictionary: &Dictionary, own_encoding: bool) {
        let get = |dictionary: &'_ Dictionary, key: &[u8]| {
            dictionary
                .get(key)
                .ok()
                .and_then(|object| resolve(document, object))
                .cloned()
        };
        let first = get(dictionary, b"FirstChar")
            .and_then(|c| c.as_i64().ok())
            .and_then(|c| u32::try_from(c).ok())
            .unwrap_or(0)
            .min(255);
        if let Some(Object::Array(widths)) = get(dictionary, b"Widths") {
            for (code, width) in (first..256).zip(widths) {
                if let Some(width) = resolve(document, &width).and_then(number) {
                    self.widths.insert(code, width / 1000.0);
                }
            }
        }

        let encoding = get(dictionary, b"Encoding");
        let (base, differences) = match &encoding {
            Some(Object::Name(name)) => (Some(name.clone()), Vec::new()),
            Some(Object::Dictionary(encoding)) => (
                get(encoding, b"BaseEncoding").and_then(|b| b.as_name().ok().map(<[u8]>::to_vec)),
                get(encoding, b"Differences")
                    .and_then(|d| d.as_array().ok().cloned())
                    .unwrap_or_default(),
            ),
            _ => (None, Vec::new()),
        };
        // An embedded symbol font without a base encoding has its own, which is not read.
        if base.is_some() || !own_encoding {
            for code in 0..=255_u8 {
                if let Some(character) = base_character(base.as_deref(), code) {
                    self.names
                        .insert(u32::from(code), (None, Some(character.to_string())));
                }
            }
        }
        let mut code = 0_u32;
        for entry in differences.iter().filter_map(|d| resolve(document, d)) {
            if let Object::Name(name) = entry {
                let characters = glyph_name(name);
                self.names.insert(code, (Some(name.clone()), characters));
                code = code.saturating_add(1);
            } else if let Some(next) = number(entry).and_then(self::code) {
                code = next;
            }
        }
    }

    /// Type 3 widths are in the font's own units, and a glyph is a content stream.
    fn read_type3(
        &mut self,
        document: &Document,
        budget: &Budget,
        dictionary: &Dictionary,
    ) -> Result<(), ExtractError> {
        let get = |dictionary: &'_ Dictionary, key: &[u8]| {
            dictionary
                .get(key)
                .ok()
                .and_then(|object| resolve(document, object))
                .cloned()
        };
        let numbers = |key: &[u8]| -> Vec<f64> {
            get(dictionary, key)
                .and_then(|array| array.as_array().ok().cloned())
                .unwrap_or_default()
                .iter()
                .filter_map(|value| resolve(document, value).and_then(number))
                .collect()
        };
        let [a, b, c, d] = match numbers(b"FontMatrix")[..] {
            [a, b, c, d, ..] => [a, b, c, d],
            _ => [0.001, 0.0, 0.0, 0.001],
        };
        let unit = a;
        for width in self.widths.values_mut() {
            *width *= 1000.0 * unit;
        }
        let procedures = get(dictionary, b"CharProcs")
            .and_then(|p| p.as_dict().ok().cloned())
            .unwrap_or_default();
        let images = get(dictionary, b"Resources")
            .and_then(|r| r.as_dict().ok().cloned())
            .and_then(|r| get(&r, b"XObject"))
            .and_then(|x| x.as_dict().ok().cloned())
            .unwrap_or_default();
        // For an image, whether it is a mask.
        let image = |selected: &[u8]| match get(&images, selected) {
            Some(Object::Stream(image))
                if get(&image.dict, b"Subtype")
                    .is_some_and(|s| s.as_name().ok() == Some(b"Image")) =>
            {
                Some(matches!(
                    get(&image.dict, b"ImageMask"),
                    Some(Object::Boolean(true))
                ))
            }
            _ => None,
        };
        let mut paints = HashMap::new();
        let mut tallest = 0.0_f64;
        for (code, (name, _)) in &self.names {
            let Some(Object::Stream(procedure)) =
                name.as_ref().and_then(|name| get(&procedures, name))
            else {
                continue;
            };
            let content =
                Content::decode(&budget.read(&procedure)?).map_err(|_| ExtractError::Unreadable)?;
            let painted = painted(&content, Matrix([a, b, c, d, 0.0, 0.0]), &image);
            if let Painted::Height(height) = painted {
                tallest = tallest.max(height);
            }
            let own_paint = own_paint(&content, &image);
            paints.insert(*code, Procedure { painted, own_paint });
        }
        // The height of an em in text space: that of a thousand units, as an ordinary font
        // has, or of the tallest glyph when the font's units are finer than that. The box the
        // font declares is not checked by anything, so it is not read.
        let along = a.hypot(b);
        let em = if along > 0.0 {
            (a * d - b * c).abs() / along * 1000.0
        } else {
            0.0
        };
        self.height_factor = em.max(tallest);
        self.scaled_by_tallest = tallest > em;
        self.paints = Some(paints);
        Ok(())
    }

    pub(super) fn glyph(&self, code: u32) -> GlyphShape {
        if self.composite {
            self.composite_glyph(code)
        } else {
            self.simple_glyph(code)
        }
    }

    fn width(&self, code: u32) -> f64 {
        self.widths
            .get(&code)
            .copied()
            .unwrap_or(self.default_width)
    }

    fn simple_glyph(&self, code: u32) -> GlyphShape {
        let (name, named) = self.names.get(&code).map_or((None, None), |(name, text)| {
            (name.as_deref(), text.as_deref())
        });
        let mapped = self.to_unicode.get(&code).map(String::as_str);
        let mut limits = Vec::new();
        let (text, disagrees) = match (mapped, named) {
            (Some(mapped), Some(named)) => (mapped, !same(mapped, named)),
            (Some(mapped), None) => {
                limits.push(HiddenTextLimit::UnverifiedEncoding);
                (mapped, false)
            }
            (None, Some(named)) => (named, false),
            (None, None) => {
                limits.push(HiddenTextLimit::UnverifiedEncoding);
                ("", false)
            }
        };
        let blank = text.chars().all(char::is_whitespace);
        let shown = named.or(mapped).and_then(|text| text.chars().next());
        let mut outline = shown.and_then(|character| self.outline(None, name, character));
        let mut unread = false;
        if let Some(paints) = &self.paints {
            let procedure = paints.get(&code).copied();
            unread = procedure.is_some_and(|procedure| procedure.own_paint);
            // A height over an em no file declares says nothing of a sign that is not judged.
            let unmeasured =
                self.scaled_by_tallest && text.chars().any(|c| !has_x_height(c) && !is_flat(c));
            // A procedure that was not measured is reported below as having no paint.
            let reported = !blank
                && procedure
                    .is_some_and(|procedure| matches!(procedure.painted, Painted::Unchecked));
            if (unread && !reported) || unmeasured {
                limits.push(HiddenTextLimit::UnreadConstruct);
            }
            match procedure.map_or(Painted::Nothing, |procedure| procedure.painted) {
                Painted::Height(height) => outline = Some(Some(height)),
                Painted::Nothing | Painted::Unchecked if !blank => {
                    limits.push(HiddenTextLimit::Type3NoPaint);
                }
                Painted::Nothing | Painted::Unchecked => {}
            }
        }
        let mut shape = self.shape(code, text, disagrees, limits, outline);
        shape.unread = unread;
        shape
    }

    fn composite_glyph(&self, code: u32) -> GlyphShape {
        // A code that is not a CID names no glyph here, so nothing is judged against one.
        let gid = match &self.cid_to_gid {
            _ if self.coded => None,
            Some(map) => map.get(code as usize).copied(),
            None => u16::try_from(code).ok(),
        };
        let own = gid.and_then(|gid| self.characters.get(&gid));
        let mapped = self.to_unicode.get(&code);
        let mut limits = Vec::new();
        let (text, disagrees) = match (mapped, own) {
            (Some(mapped), Some(own)) => {
                let agrees = own
                    .iter()
                    .any(|character| same(mapped, &character.to_string()));
                (mapped.clone(), !agrees)
            }
            (Some(mapped), None) => {
                limits.push(HiddenTextLimit::UnverifiedEncoding);
                (mapped.clone(), false)
            }
            (None, own) => {
                limits.push(HiddenTextLimit::UnverifiedEncoding);
                let own = own.and_then(|own| own.first());
                (own.map(char::to_string).unwrap_or_default(), false)
            }
        };
        let shown = own
            .and_then(|own| own.first().copied())
            .or_else(|| text.chars().next());
        let outline = shown
            .filter(|_| !self.coded)
            .and_then(|character| self.outline(Some((code, gid)), None, character));
        let mut shape = self.shape(code, &text, disagrees, limits, outline);
        shape.unplaced = self.coded;
        shape
    }

    fn shape(
        &self,
        code: u32,
        text: &str,
        disagrees: bool,
        mut limits: Vec<HiddenTextLimit>,
        outline: Option<Option<f64>>,
    ) -> GlyphShape {
        let blank = text.chars().all(char::is_whitespace);
        if outline == Some(None) && !blank {
            limits.push(HiddenTextLimit::EmptyGlyph);
        }
        GlyphShape {
            text: text.to_owned(),
            width: self.width(code),
            // Punctuation is small in every font.
            outline_height: outline.flatten().filter(|_| text.chars().all(has_x_height)),
            disagrees,
            unread: false,
            unplaced: false,
            limits,
        }
    }

    /// The height of the glyph's outline over the font size. `None` when the outline cannot be
    /// read, `Some(None)` when it is empty.
    fn outline(
        &self,
        composite: Option<(u32, Option<u16>)>,
        name: Option<&[u8]>,
        character: char,
    ) -> Option<Option<f64>> {
        match self.program.as_ref()? {
            Program::Sfnt(data) => {
                let face = Face::parse(data, 0).ok()?;
                let glyph = match composite {
                    Some((_, gid)) => GlyphId(gid?),
                    None => face.glyph_index(character)?,
                };
                let units = f64::from(face.units_per_em());
                Some(
                    face.glyph_bounding_box(glyph)
                        .map(|bounds| f64::from(bounds.height()) / units),
                )
            }
            Program::Cff(data) => {
                let table = cff::Table::parse(data)?;
                let glyph = match composite {
                    Some((cid, _)) => {
                        let cid = u16::try_from(cid).ok()?;
                        (0..table.number_of_glyphs())
                            .map(GlyphId)
                            .find(|glyph| table.glyph_cid(*glyph) == Some(cid))?
                    }
                    None => table.glyph_index_by_name(std::str::from_utf8(name?).ok()?)?,
                };
                let units = f64::from(table.matrix().sy);
                Some(
                    table
                        .outline(glyph, &mut Ignore)
                        .ok()
                        .map(|bounds| f64::from(bounds.height()) * units),
                )
            }
        }
    }
}

/// Measures what a glyph procedure paints: how far its paths and images reach at right angles
/// to the baseline, after the font's matrix.
fn painted(content: &Content, font: Matrix, image: &dyn Fn(&[u8]) -> Option<bool>) -> Painted {
    let [a, b, ..] = font.0;
    let along = a.hypot(b);
    let upward = |point: Point| {
        let text = font.apply(point.x, point.y);
        if along > 0.0 {
            (a * text.y - b * text.x) / along
        } else {
            0.0
        }
    };
    let mut ctm = Matrix::IDENTITY;
    let mut saved = Vec::new();
    // The lowest and highest reach of the current path, and of what was painted.
    let (mut path, mut marks) = (None::<(f64, f64)>, None::<(f64, f64)>);
    let reach = |span: &mut Option<(f64, f64)>, height: f64| {
        *span = Some(span.map_or((height, height), |(low, high)| {
            (low.min(height), high.max(height))
        }));
    };
    let mut current = None;
    let mut unchecked = false;
    for operation in &content.operations {
        let values: Vec<f64> = operation.operands.iter().filter_map(number).collect();
        match operation.operator.as_str() {
            "q" => saved.push(ctm),
            "Q" => ctm = saved.pop().unwrap_or(ctm),
            "cm" => {
                if let Ok(matrix) = <[f64; 6]>::try_from(values) {
                    ctm = Matrix(matrix).then(ctm);
                }
            }
            "m" | "l" => {
                if let [x, y] = values[..] {
                    let point = ctm.apply(x, y);
                    reach(&mut path, upward(point));
                    current = Some(point);
                }
            }
            operator @ ("c" | "v" | "y") => {
                let points: Vec<Point> = values
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|&[x, y]| ctm.apply(x, y))
                    .collect();
                let Some(from) = current else {
                    continue;
                };
                let control = match (operator, &points[..]) {
                    ("c", &[first, second, to]) => Some((first, second, to)),
                    ("v", &[second, to]) => Some((from, second, to)),
                    ("y", &[first, to]) => Some((first, to, to)),
                    _ => None,
                };
                if let Some((first, second, to)) = control {
                    for point in curve(from, first, second, to) {
                        reach(&mut path, upward(point));
                    }
                    current = Some(to);
                }
            }
            "re" => {
                if let [x, y, width, height] = values[..] {
                    for point in ctm.quad(x, y, x + width, y + height) {
                        reach(&mut path, upward(point));
                    }
                }
            }
            "S" | "s" | "f" | "F" | "f*" | "B" | "B*" | "b" | "b*" => {
                if let Some((low, high)) = path.take() {
                    reach(&mut marks, low);
                    reach(&mut marks, high);
                }
            }
            "n" => path = None,
            operator @ ("BI" | "Do") => {
                let is_image = operator == "BI"
                    || operation
                        .operands
                        .first()
                        .and_then(|selected| selected.as_name().ok())
                        .is_some_and(|selected| image(selected).is_some());
                if is_image {
                    for point in ctm.quad(0.0, 0.0, 1.0, 1.0) {
                        reach(&mut marks, upward(point));
                    }
                } else {
                    unchecked = true;
                }
            }
            "sh" | "Tj" | "TJ" | "'" | "\"" => unchecked = true,
            _ => {}
        }
    }
    match marks {
        _ if unchecked => Painted::Unchecked,
        Some((low, high)) => Painted::Height(high - low),
        None => Painted::Nothing,
    }
}

/// Whether a procedure decides how it is painted: it has no `d1`, which would give it the
/// page's colour, and sets a colour, a graphics state or a clip, or paints a shading, a form
/// or an image in its own colours.
fn own_paint(content: &Content, image: &dyn Fn(&[u8]) -> Option<bool>) -> bool {
    let operations = &content.operations;
    !operations
        .iter()
        .any(|operation| operation.operator == "d1")
        && operations
            .iter()
            .any(|operation| match operation.operator.as_str() {
                "g" | "G" | "rg" | "RG" | "k" | "K" | "cs" | "CS" | "sc" | "SC" | "scn" | "SCN"
                | "gs" | "sh" | "W" | "W*" => true,
                "Do" => operation
                    .operands
                    .first()
                    .and_then(|selected| selected.as_name().ok())
                    .is_some_and(|selected| image(selected) != Some(true)),
                "BI" => !operation.operands.iter().any(|operand| {
                    operand.as_stream().is_ok_and(|stream| {
                        [b"IM".as_slice(), b"ImageMask"]
                            .iter()
                            .any(|key| matches!(stream.dict.get(key), Ok(Object::Boolean(true))))
                    })
                }),
                _ => false,
            })
}

/// A blank or punctuation, which is small in every font.
fn is_flat(character: char) -> bool {
    character.is_whitespace()
        || character.is_ascii_punctuation()
        || matches!(u32::from(character), 0xA1..=0xBF | 0x2000..=0x206F | 0x3000..=0x303F)
}

/// Whether a character stands at least as high as a Latin lower case letter in an ordinary
/// font: the letters of the Latin, Greek and Cyrillic scripts, and the digits. Other scripts
/// have marks and signs that are flat by design.
fn has_x_height(character: char) -> bool {
    character.is_ascii_digit()
        || (character.is_alphabetic()
            && matches!(
                u32::from(character),
                0x41..=0x24F | 0x370..=0x52F | 0x1E00..=0x1FFF
            ))
}

struct Ignore;

impl OutlineBuilder for Ignore {
    fn move_to(&mut self, _: f32, _: f32) {}
    fn line_to(&mut self, _: f32, _: f32) {}
    fn quad_to(&mut self, _: f32, _: f32, _: f32, _: f32) {}
    fn curve_to(&mut self, _: f32, _: f32, _: f32, _: f32, _: f32, _: f32) {}
    fn close(&mut self) {}
}

fn program(document: &Document, budget: &Budget, stream: &Stream) -> Result<Program, ExtractError> {
    let data = budget.read(stream)?;
    let bare = stream
        .dict
        .get(b"Subtype")
        .ok()
        .and_then(|subtype| resolve(document, subtype))
        .and_then(|subtype| subtype.as_name().ok())
        .is_some_and(|subtype| subtype != b"OpenType");
    Ok(if bare {
        Program::Cff(data)
    } else {
        Program::Sfnt(data)
    })
}

fn character_map(face: &Face<'_>) -> HashMap<u16, Vec<char>> {
    let mut characters: HashMap<u16, Vec<char>> = HashMap::new();
    let mut seen = 0_usize;
    let subtables = face
        .tables()
        .cmap
        .into_iter()
        .flat_map(|cmap| cmap.subtables);
    for subtable in subtables.into_iter().filter(|table| table.is_unicode()) {
        subtable.codepoints(|point| {
            seen += 1;
            if seen <= MAX_MAPPINGS
                && let (Some(glyph), Some(character)) =
                    (subtable.glyph_index(point), char::from_u32(point))
            {
                characters.entry(glyph.0).or_default().push(character);
            }
        });
    }
    characters
}

/// A character code from a number of the file.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the value is checked to be a small whole number first"
)]
fn code(value: f64) -> Option<u32> {
    (0.0..=65_535.0).contains(&value).then_some(value as u32)
}

/// Whether two mappings read the same: ligatures spelled out, and the spaces and hyphens that
/// look alike taken as one.
fn same(left: &str, right: &str) -> bool {
    let plain = |text: &str| -> String {
        text.chars()
            .map(|c| match c {
                '\u{A0}' => " ".to_owned(),
                '\u{AD}' | '\u{2010}' | '\u{2011}' => "-".to_owned(),
                '\u{FB00}' => "ff".to_owned(),
                '\u{FB01}' => "fi".to_owned(),
                '\u{FB02}' => "fl".to_owned(),
                '\u{FB03}' => "ffi".to_owned(),
                '\u{FB04}' => "ffl".to_owned(),
                c => c.to_string(),
            })
            .collect()
    };
    plain(left) == plain(right)
}

/// The character of a code in a base encoding.
fn base_character(encoding: Option<&[u8]>, code: u8) -> Option<char> {
    let decode = |table: &'static encoding_rs::Encoding| {
        table
            .decode_without_bom_handling(&[code])
            .0
            .chars()
            .next()
            .filter(|c| !c.is_control() && *c != '\u{FFFD}')
    };
    match encoding {
        Some(b"WinAnsiEncoding") => decode(encoding_rs::WINDOWS_1252),
        Some(b"MacRomanEncoding") => decode(encoding_rs::MACINTOSH),
        // StandardEncoding agrees with ASCII but for the two quotes.
        _ => match code {
            0x27 => Some('\u{2019}'),
            0x60 => Some('\u{2018}'),
            0x20..=0x7E => Some(char::from(code)),
            _ => None,
        },
    }
}

/// The names of the punctuation and digits of ASCII, in code order from the space.
const PUNCTUATION: &str = "space exclam quotedbl numbersign dollar percent ampersand \
    quotesingle parenleft parenright asterisk plus comma hyphen period slash zero one two three \
    four five six seven eight nine colon semicolon less equal greater question at";
/// The names of the Latin-1 characters, in code order from U+00A1.
const LATIN_1: &str = "exclamdown cent sterling currency yen brokenbar section dieresis \
    copyright ordfeminine guillemotleft logicalnot softhyphen registered macron degree plusminus \
    twosuperior threesuperior acute mu paragraph periodcentered cedilla onesuperior ordmasculine \
    guillemotright onequarter onehalf threequarters questiondown Agrave Aacute Acircumflex \
    Atilde Adieresis Aring AE Ccedilla Egrave Eacute Ecircumflex Edieresis Igrave Iacute \
    Icircumflex Idieresis Eth Ntilde Ograve Oacute Ocircumflex Otilde Odieresis multiply Oslash \
    Ugrave Uacute Ucircumflex Udieresis Yacute Thorn germandbls agrave aacute acircumflex atilde \
    adieresis aring ae ccedilla egrave eacute ecircumflex edieresis igrave iacute icircumflex \
    idieresis eth ntilde ograve oacute ocircumflex otilde odieresis divide oslash ugrave uacute \
    ucircumflex udieresis yacute thorn ydieresis";
const OTHERS: &[(&str, &str)] = &[
    ("bracketleft", "["),
    ("backslash", "\\"),
    ("bracketright", "]"),
    ("asciicircum", "^"),
    ("underscore", "_"),
    ("grave", "`"),
    ("braceleft", "{"),
    ("bar", "|"),
    ("braceright", "}"),
    ("asciitilde", "~"),
    ("quoteleft", "\u{2018}"),
    ("quoteright", "\u{2019}"),
    ("quotedblleft", "\u{201C}"),
    ("quotedblright", "\u{201D}"),
    ("quotesinglbase", "\u{201A}"),
    ("quotedblbase", "\u{201E}"),
    ("bullet", "\u{2022}"),
    ("endash", "\u{2013}"),
    ("emdash", "\u{2014}"),
    ("ellipsis", "\u{2026}"),
    ("dagger", "\u{2020}"),
    ("daggerdbl", "\u{2021}"),
    ("perthousand", "\u{2030}"),
    ("guilsinglleft", "\u{2039}"),
    ("guilsinglright", "\u{203A}"),
    ("trademark", "\u{2122}"),
    ("Euro", "\u{20AC}"),
    ("minus", "\u{2212}"),
    ("fraction", "\u{2044}"),
    ("florin", "\u{192}"),
    ("circumflex", "\u{2C6}"),
    ("tilde", "\u{2DC}"),
    ("dotlessi", "\u{131}"),
    ("OE", "\u{152}"),
    ("oe", "\u{153}"),
    ("Scaron", "\u{160}"),
    ("scaron", "\u{161}"),
    ("Zcaron", "\u{17D}"),
    ("zcaron", "\u{17E}"),
    ("Ydieresis", "\u{178}"),
    ("Lslash", "\u{141}"),
    ("lslash", "\u{142}"),
    ("ff", "ff"),
    ("fi", "fi"),
    ("fl", "fl"),
    ("ffi", "ffi"),
    ("ffl", "ffl"),
];

/// The characters a glyph name stands for, for the names Latin fonts use.
fn glyph_name(name: &[u8]) -> Option<String> {
    let name = std::str::from_utf8(name).ok()?;
    if name.len() == 1 && name.bytes().all(|b| b.is_ascii_alphabetic()) {
        return Some(name.to_owned());
    }
    let listed = |list: &str, first: u32| {
        (first..)
            .zip(list.split_ascii_whitespace())
            .find(|(_, listed)| *listed == name)
            .and_then(|(code, _)| char::from_u32(code))
            .map(String::from)
    };
    listed(PUNCTUATION, 0x20)
        .or_else(|| listed(LATIN_1, 0xA1))
        .or_else(|| {
            OTHERS
                .iter()
                .find(|(listed, _)| *listed == name)
                .map(|(_, text)| (*text).to_owned())
        })
        .or_else(|| {
            let hex = name.strip_prefix("uni").filter(|hex| hex.len() == 4);
            let hex = hex.or_else(|| name.strip_prefix('u').filter(|hex| hex.len() >= 4))?;
            let point = u32::from_str_radix(hex, 16).ok()?;
            char::from_u32(point).map(String::from)
        })
}

/// The `bfchar` and `bfrange` mappings of a `ToUnicode` map.
fn to_unicode(map: &[u8]) -> HashMap<u32, String> {
    let mut mappings = HashMap::new();
    let mut pending: Vec<Vec<u8>> = Vec::new();
    let mut list: Option<Vec<Vec<u8>>> = None;
    let code = |bytes: &[u8]| {
        bytes
            .iter()
            .take(4)
            .fold(0_u32, |code, byte| code << 8 | u32::from(*byte))
    };
    let utf16 = |bytes: &[u8]| -> Vec<u16> {
        bytes
            .as_chunks::<2>()
            .0
            .iter()
            .take(32)
            .map(|pair| u16::from_be_bytes(*pair))
            .collect()
    };
    let mut ranged = false;
    for token in Tokens(map) {
        if mappings.len() > MAX_MAPPINGS {
            break;
        }
        match token {
            Token::Hex(bytes) => match &mut list {
                Some(list) => list.push(bytes),
                None => pending.push(bytes),
            },
            Token::Open => list = Some(Vec::new()),
            Token::Close => {
                if let (Some(list), [first, _]) = (list.take(), pending.as_slice()) {
                    for (source, target) in (code(first)..).zip(list) {
                        mappings.insert(source, String::from_utf16_lossy(&utf16(&target)));
                    }
                }
                pending.clear();
            }
            Token::Word(b"beginbfrange") => {
                ranged = true;
                pending.clear();
            }
            Token::Word(b"beginbfchar") => {
                ranged = false;
                pending.clear();
            }
            Token::Word(_) => pending.clear(),
        }
        if list.is_some() {
            continue;
        }
        if !ranged && let [source, target] = pending.as_slice() {
            mappings.insert(code(source), String::from_utf16_lossy(&utf16(target)));
            pending.clear();
        } else if ranged && let [first, last, target] = pending.as_slice() {
            let (first, last) = (code(first), code(last));
            let mut units = utf16(target);
            for source in first..=last.min(first.saturating_add(0xFFFF)) {
                mappings.insert(source, String::from_utf16_lossy(&units));
                if let Some(unit) = units.last_mut() {
                    *unit = unit.wrapping_add(1);
                }
                if mappings.len() > MAX_MAPPINGS {
                    break;
                }
            }
            pending.clear();
        }
    }
    mappings
}

enum Token<'a> {
    Hex(Vec<u8>),
    Open,
    Close,
    Word(&'a [u8]),
}

struct Tokens<'a>(&'a [u8]);

impl<'a> Iterator for Tokens<'a> {
    type Item = Token<'a>;

    fn next(&mut self) -> Option<Token<'a>> {
        self.0 = self.0.trim_ascii_start();
        let (first, rest) = self.0.split_first()?;
        match first {
            b'[' => {
                self.0 = rest;
                Some(Token::Open)
            }
            b']' => {
                self.0 = rest;
                Some(Token::Close)
            }
            b'<' if rest.first() != Some(&b'<') => {
                let end = rest.iter().position(|b| *b == b'>').unwrap_or(rest.len());
                let digits: Vec<u8> = rest[..end]
                    .iter()
                    .filter_map(|b| char::from(*b).to_digit(16))
                    .filter_map(|digit| u8::try_from(digit).ok())
                    .collect();
                self.0 = rest.get(end + 1..).unwrap_or_default();
                Some(Token::Hex(
                    digits
                        .chunks(2)
                        .map(|pair| pair[0] << 4 | pair.get(1).copied().unwrap_or(0))
                        .collect(),
                ))
            }
            _ => {
                let delimiter = |b: &u8| b.is_ascii_whitespace() || matches!(b, b'[' | b']' | b'<');
                let end = rest
                    .iter()
                    .position(delimiter)
                    .map_or(self.0.len(), |end| end + 1);
                let (word, tail) = self.0.split_at(end);
                self.0 = tail;
                Some(Token::Word(word))
            }
        }
    }
}
