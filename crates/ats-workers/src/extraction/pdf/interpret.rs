//! Runs the content of a page: places every glyph and every fill, in drawing order, with the
//! graphics state that applies to it.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use ats_core::resumes::{
    HiddenTextLimit, MIN_EFFECTIVE_SIZE_PT, MIN_HORIZONTAL_SCALE, MIN_OPACITY,
};
use lopdf::content::Content;
use lopdf::{Dictionary, Document, Object, ObjectId, Stream};

use super::fonts::Font;
use super::geometry::{Coverage, Matrix, Path, Point, curve};
use super::{Budget, note, number, resolve};
use crate::extraction::color::{BLACK, Rgb};
use crate::extraction::{ExtractError, MAX_CHARACTERS};

/// The deepest nesting of forms and of saved graphics states.
const MAX_DEPTH: usize = 16;
const MAX_STATES: usize = 512;
/// The most fills and images of one page, and points of one path.
const MAX_FILLS: usize = 20_000;
const MAX_POINTS: usize = 20_000;

/// The colour and alpha a glyph is filled or stroked with. No colour: a pattern, a shading or
/// a colour space the rules do not convert.
#[derive(Debug, Clone, Copy)]
pub(super) struct GlyphPaint {
    pub(super) color: Option<Rgb>,
    pub(super) alpha: f64,
}

pub(super) struct Glyph {
    pub(super) text: String,
    pub(super) quad: [Point; 4],
    pub(super) origin: Point,
    pub(super) end: Point,
    /// The unit vector along the baseline.
    pub(super) direction: (f64, f64),
    /// The height of the font on the page, in points.
    pub(super) size: f64,
    pub(super) order: usize,
    pub(super) paints: Vec<GlyphPaint>,
    /// Hidden whatever is around it.
    pub(super) hidden: bool,
    /// Its text mapping gives other characters than it shows.
    pub(super) disagrees: bool,
    /// Its paint is not read, so contrast is not judged.
    pub(super) unread: bool,
    /// Its place is not known, so no rule that needs one hides it.
    pub(super) unplaced: bool,
    pub(super) limits: Vec<HiddenTextLimit>,
}

/// A filled path, an image or a shading.
pub(super) struct Fill {
    pub(super) area: Path,
    pub(super) clips: Rc<Vec<Path>>,
    /// No colour: what it paints is not one uniform colour.
    pub(super) color: Option<Rgb>,
    pub(super) alpha: f64,
    pub(super) order: usize,
    /// A dashed stroke, which what lies under shows through.
    pub(super) dashed: bool,
    /// Set when how it paints is not judged.
    pub(super) limit: Option<HiddenTextLimit>,
}

impl Fill {
    pub(super) fn contains(&self, point: Point) -> bool {
        self.area.contains(point) && self.clips.iter().all(|clip| clip.contains(point))
    }

    pub(super) fn coverage(&self, quad: &[Point; 4]) -> Coverage {
        if !bounds_meet(&self.area, quad) {
            return Coverage::Outside;
        }
        let inside = super::geometry::samples(quad)
            .filter(|point| self.contains(*point))
            .count();
        match inside {
            0 => Coverage::Outside,
            25 => Coverage::Inside,
            _ => Coverage::Partly,
        }
    }
}

/// Whether the bounding boxes of a path and a quad meet: the cheap test before sampling.
fn bounds_meet(area: &Path, quad: &[Point; 4]) -> bool {
    let bounds = |points: &mut dyn Iterator<Item = &Point>| {
        points.fold(
            [
                f64::INFINITY,
                f64::INFINITY,
                f64::NEG_INFINITY,
                f64::NEG_INFINITY,
            ],
            |b, p| [b[0].min(p.x), b[1].min(p.y), b[2].max(p.x), b[3].max(p.y)],
        )
    };
    let a = bounds(&mut area.0.iter().flatten());
    let b = bounds(&mut quad.iter());
    a[0] <= b[2] && b[0] <= a[2] && a[1] <= b[3] && b[1] <= a[3]
}

#[derive(Default)]
pub(super) struct PageContent {
    pub(super) glyphs: Vec<Glyph>,
    pub(super) fills: Vec<Fill>,
    pub(super) limits: Vec<HiddenTextLimit>,
}

#[derive(Debug, Clone, Copy)]
enum Space {
    Gray,
    Rgb,
    Cmyk,
    Other,
}

impl Space {
    fn color(self, parts: &[f64]) -> Option<Rgb> {
        let unit = |value: f64| channel(value);
        match (self, parts) {
            (Self::Gray, [g]) => Some(Rgb(unit(*g), unit(*g), unit(*g))),
            (Self::Rgb, [r, g, b]) => Some(Rgb(unit(*r), unit(*g), unit(*b))),
            (Self::Cmyk, [c, m, y, k]) => {
                let mix = |ink: f64| unit((1.0 - ink) * (1.0 - k));
                Some(Rgb(mix(*c), mix(*m), mix(*y)))
            }
            _ => None,
        }
    }
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the value is clamped to 0..=255 first"
)]
fn channel(unit: f64) -> u8 {
    (unit * 255.0).round().clamp(0.0, 255.0) as u8
}

#[derive(Clone)]
struct State {
    ctm: Matrix,
    fill_space: Space,
    stroke_space: Space,
    fill: Option<Rgb>,
    stroke: Option<Rgb>,
    fill_alpha: f64,
    stroke_alpha: f64,
    blend: bool,
    soft_mask: bool,
    group_alpha: bool,
    line_width: f64,
    dashed: bool,
    clips: Rc<Vec<Path>>,
    character_spacing: f64,
    word_spacing: f64,
    horizontal_scale: f64,
    leading: f64,
    font: Option<Rc<Font>>,
    font_size: f64,
    mode: i64,
    rise: f64,
    /// Nothing drawn in this state is seen.
    concealed: bool,
}

#[derive(Clone, Copy)]
struct TextMatrices {
    text: Matrix,
    line: Matrix,
    /// Text was placed with an unknown advance since the line matrix was last set.
    adrift: bool,
}

impl TextMatrices {
    const IDENTITY: Self = Self {
        text: Matrix::IDENTITY,
        line: Matrix::IDENTITY,
        adrift: false,
    };

    fn next_line(&mut self, x: f64, y: f64) {
        self.line = Matrix::translation(x, y).then(self.line);
        self.text = self.line;
        self.adrift = false;
    }
}

pub(super) struct Reader<'a> {
    document: &'a Document,
    budget: &'a Budget,
    fonts: HashMap<ObjectId, Rc<Font>>,
    /// The optional content groups that are off by default.
    off: HashSet<ObjectId>,
    crop: Path,
    page: PageContent,
    order: usize,
    characters: usize,
    /// The strings, shapes and images drawn, seen or not.
    drawn: usize,
}

fn numbers(objects: &[Object]) -> Vec<f64> {
    objects.iter().filter_map(number).collect()
}

fn name(object: &Object) -> Option<&[u8]> {
    object.as_name().ok()
}

impl<'a> Reader<'a> {
    pub(super) fn new(document: &'a Document, budget: &'a Budget) -> Self {
        let mut reader = Self {
            document,
            budget,
            fonts: HashMap::new(),
            off: HashSet::new(),
            crop: Path::default(),
            page: PageContent::default(),
            order: 0,
            characters: 0,
            drawn: 0,
        };
        reader.off = reader.groups_off();
        reader
    }

    fn get(&self, dictionary: &'a Dictionary, key: &[u8]) -> Option<&'a Object> {
        resolve(self.document, dictionary.get(key).ok()?)
    }

    /// Notes on the page a construct that can change how text is seen and is not read
    /// (§6.2). The text is kept.
    fn unread(&mut self) {
        note(&mut self.page.limits, HiddenTextLimit::UnreadConstruct);
    }

    fn dictionary(&self, parent: &'a Dictionary, key: &[u8]) -> Option<&'a Dictionary> {
        match self.get(parent, key)? {
            Object::Dictionary(dictionary) => Some(dictionary),
            Object::Stream(stream) => Some(&stream.dict),
            _ => None,
        }
    }

    /// The numbers of an array, whether it or its elements are indirect.
    fn values(&self, objects: &'a [Object]) -> Vec<f64> {
        objects
            .iter()
            .filter_map(|object| resolve(self.document, object).and_then(number))
            .collect()
    }

    fn array(&self, parent: &'a Dictionary, key: &[u8]) -> &'a [Object] {
        self.get(parent, key)
            .and_then(|object| object.as_array().ok())
            .map_or(&[], Vec::as_slice)
    }

    /// The default configuration's `OFF` groups, or with `BaseState` off every group that is
    /// not `ON`.
    fn groups_off(&self) -> HashSet<ObjectId> {
        let Some(properties) = self
            .document
            .catalog()
            .ok()
            .and_then(|catalog| self.dictionary(catalog, b"OCProperties"))
        else {
            return HashSet::new();
        };
        let Some(default) = self.dictionary(properties, b"D") else {
            return HashSet::new();
        };
        let references = |objects: &[Object]| -> HashSet<ObjectId> {
            objects
                .iter()
                .filter_map(|object| object.as_reference().ok())
                .collect()
        };
        if self.get(default, b"BaseState").and_then(name) == Some(b"OFF") {
            let on = references(self.array(default, b"ON"));
            references(self.array(properties, b"OCGs"))
                .difference(&on)
                .copied()
                .collect()
        } else {
            references(self.array(default, b"OFF"))
        }
    }

    /// Whether an optional content group or membership is off.
    fn is_off(&self, object: &'a Object) -> bool {
        if let Ok(id) = object.as_reference()
            && self.off.contains(&id)
        {
            return true;
        }
        let Some(Object::Dictionary(membership)) = resolve(self.document, object) else {
            return false;
        };
        let groups: Vec<&Object> = match membership.get(b"OCGs") {
            Ok(group) => match resolve(self.document, group) {
                Some(Object::Array(groups)) => groups.iter().collect(),
                _ => vec![group],
            },
            Err(_) => return false,
        };
        let off = |group: &&Object| group.as_reference().is_ok_and(|id| self.off.contains(&id));
        !groups.is_empty()
            && match self.get(membership, b"P").and_then(name) {
                // Shown only when every group is on, any is off, or all are off.
                Some(b"AllOn") => groups.iter().any(off),
                Some(b"AnyOff") => !groups.iter().any(off),
                Some(b"AllOff") => !groups.iter().all(off),
                // `AnyOn`, the default.
                _ => groups.iter().all(off),
            }
    }

    /// An entry of a page, its own or inherited from the page tree.
    fn inherited(&self, page: &'a Dictionary, key: &[u8]) -> Option<&'a Object> {
        let mut node = page;
        for _ in 0..MAX_DEPTH {
            if let Some(object) = self.get(node, key) {
                return Some(object);
            }
            node = self.dictionary(node, b"Parent")?;
        }
        None
    }

    fn rectangle(&self, object: &'a Object) -> Option<[f64; 4]> {
        let values = self.values(object.as_array().ok()?);
        let [a, b, c, d] = values[..] else {
            return None;
        };
        Some([a.min(c), b.min(d), a.max(c), b.max(d)])
    }

    pub(super) fn page(&mut self, id: ObjectId) -> Result<PageContent, ExtractError> {
        let document = self.document;
        let page = document
            .get_dictionary(id)
            .map_err(|_| ExtractError::Unreadable)?;
        let media = self
            .inherited(page, b"MediaBox")
            .and_then(|object| self.rectangle(object))
            .unwrap_or([0.0, 0.0, 612.0, 792.0]);
        // What is seen of the page is the crop box, as far as it lies on the page. A crop box
        // that leaves nothing of the page is not applied, as viewers do not apply it.
        let [left, bottom, right, top] = self
            .inherited(page, b"CropBox")
            .and_then(|object| self.rectangle(object))
            .map_or(media, |crop| {
                [
                    crop[0].max(media[0]),
                    crop[1].max(media[1]),
                    crop[2].min(media[2]),
                    crop[3].min(media[3]),
                ]
            });
        let [left, bottom, right, top] = if left < right && bottom < top {
            [left, bottom, right, top]
        } else {
            media
        };
        self.crop = Path::of_quad(Matrix::IDENTITY.quad(left, bottom, right, top));

        let resources = match self.inherited(page, b"Resources") {
            Some(Object::Dictionary(resources)) => resources.clone(),
            _ => Dictionary::new(),
        };
        let mut content = Vec::new();
        let parts = match page.get(b"Contents").ok() {
            Some(object) => match resolve(document, object) {
                Some(Object::Array(parts)) => parts.iter().collect(),
                Some(_) => vec![object],
                None => Vec::new(),
            },
            None => Vec::new(),
        };
        for part in parts {
            if let Some(Object::Stream(stream)) = resolve(document, part) {
                content.extend(self.budget.read(stream)?);
                content.push(b'\n');
            }
        }
        let state = State {
            ctm: Matrix::IDENTITY,
            fill_space: Space::Gray,
            stroke_space: Space::Gray,
            fill: Some(BLACK),
            stroke: Some(BLACK),
            fill_alpha: 1.0,
            stroke_alpha: 1.0,
            blend: false,
            soft_mask: false,
            group_alpha: false,
            line_width: 1.0,
            dashed: false,
            clips: Rc::default(),
            character_spacing: 0.0,
            word_spacing: 0.0,
            horizontal_scale: 1.0,
            leading: 0.0,
            font: None,
            font_size: 0.0,
            mode: 0,
            rise: 0.0,
            concealed: false,
        };
        self.run(&content, &resources, state.clone(), 0)?;
        self.annotations(page, &state)?;
        Ok(std::mem::take(&mut self.page))
    }

    /// The appearance of each annotation. A printed form field is part of the page; the text
    /// of any other annotation is hidden.
    fn annotations(&mut self, page: &'a Dictionary, state: &State) -> Result<(), ExtractError> {
        const HIDDEN: i64 = 2;
        const PRINT: i64 = 4;
        const NO_VIEW: i64 = 32;
        let written = self.page.glyphs.len();
        for annotation in self.array(page, b"Annots") {
            let Some(Object::Dictionary(annotation)) = resolve(self.document, annotation) else {
                continue;
            };
            let flags = self
                .get(annotation, b"F")
                .and_then(|flags| flags.as_i64().ok())
                .unwrap_or_default();
            let normal = match self
                .dictionary(annotation, b"AP")
                .and_then(|appearance| self.get(appearance, b"N"))
            {
                Some(Object::Stream(stream)) => Some(stream),
                Some(Object::Dictionary(states)) => self
                    .get(annotation, b"AS")
                    .and_then(name)
                    .and_then(|selected| match self.get(states, selected) {
                        Some(Object::Stream(stream)) => Some(stream),
                        _ => None,
                    }),
                _ => None,
            };
            let rect = self.get(annotation, b"Rect");
            let area = rect.and_then(|object| self.rectangle(object));
            if rect.is_some() && area.is_none() {
                self.unread();
            }
            let Some([left, bottom, right, top]) = area else {
                continue;
            };
            let subtype = self.get(annotation, b"Subtype").and_then(name);
            let Some(stream) = normal else {
                // A viewer may draw it itself, over what the page holds.
                // A form field is drawn only when it has a background to paint.
                let quiet = match subtype {
                    Some(b"Link" | b"Popup" | b"Text") => true,
                    Some(b"Widget") => self
                        .dictionary(annotation, b"MK")
                        .is_none_or(|looks| !looks.has(b"BG")),
                    _ => false,
                };
                let area = Path::of_quad(Matrix::IDENTITY.quad(left, bottom, right, top));
                if !quiet
                    && flags & (HIDDEN | NO_VIEW) == 0
                    && self.page.glyphs[..written]
                        .iter()
                        .any(|glyph| area.coverage(&glyph.quad) != Coverage::Outside)
                {
                    self.unread();
                }
                continue;
            };
            let [x0, y0, x1, y1] = self
                .get(&stream.dict, b"BBox")
                .and_then(|object| self.rectangle(object))
                .unwrap_or([0.0, 0.0, right - left, top - bottom]);
            let scale = |from: f64, to: f64| if from > 0.0 { to / from } else { 1.0 };
            let (sx, sy) = (scale(x1 - x0, right - left), scale(y1 - y0, top - bottom));
            let mut inner = state.clone();
            inner.ctm = Matrix([sx, 0.0, 0.0, sy, left - x0 * sx, bottom - y0 * sy]);
            let widget = subtype == Some(b"Widget");
            inner.concealed = !widget || flags & PRINT == 0 || flags & (HIDDEN | NO_VIEW) != 0;
            let before = self.drawn;
            self.form(stream, &Dictionary::new(), inner, 1)?;
            // Also what is concealed here: an annotation's text is hidden, not what it covers.
            let drawn = self.drawn > before;
            let area = Path::of_quad(Matrix::IDENTITY.quad(left, bottom, right, top));
            if drawn
                && flags & (HIDDEN | NO_VIEW) == 0
                && self.page.glyphs[..written]
                    .iter()
                    .any(|glyph| area.coverage(&glyph.quad) != Coverage::Outside)
            {
                note(&mut self.page.limits, HiddenTextLimit::AnnotationOverText);
            }
        }
        Ok(())
    }

    /// Whether an image is a stencil mask, whose unpainted samples show what is under it.
    fn is_stencil(&self, image: &'a Dictionary) -> bool {
        [b"ImageMask".as_slice(), b"IM"]
            .into_iter()
            .any(|key| matches!(self.get(image, key), Some(Object::Boolean(true))))
    }

    /// Draws a form `XObject`: its matrix, its box as a clipping path, its own resources.
    fn form(
        &mut self,
        stream: &'a Stream,
        resources: &Dictionary,
        mut state: State,
        depth: usize,
    ) -> Result<(), ExtractError> {
        if depth > MAX_DEPTH {
            return Err(ExtractError::TooLarge);
        }
        let matrix = self.values(self.array(&stream.dict, b"Matrix"));
        if let Ok(matrix) = <[f64; 6]>::try_from(matrix) {
            state.ctm = Matrix(matrix).then(state.ctm);
        }
        if let Some([left, bottom, right, top]) = self
            .get(&stream.dict, b"BBox")
            .and_then(|object| self.rectangle(object))
        {
            let mut clips = state.clips.as_ref().clone();
            clips.push(Path::of_quad(state.ctm.quad(left, bottom, right, top)));
            state.clips = Rc::new(clips);
        }
        let transparency = self
            .dictionary(&stream.dict, b"Group")
            .is_some_and(|group| self.get(group, b"S").and_then(name) == Some(b"Transparency"));
        if transparency && (state.fill_alpha < 1.0 || state.stroke_alpha < 1.0) {
            state.group_alpha = true;
        }
        if let Ok(group) = stream.dict.get(b"OC")
            && self.is_off(group)
        {
            state.concealed = true;
        }
        let own = self.dictionary(&stream.dict, b"Resources").cloned();
        let content = self.budget.read(stream)?;
        self.run(&content, own.as_ref().unwrap_or(resources), state, depth)
    }

    /// The entry `key` of the resource category `category`.
    fn resource<'r>(
        &self,
        resources: &'r Dictionary,
        category: &[u8],
        key: &[u8],
    ) -> Option<&'r Object>
    where
        'a: 'r,
    {
        let category = match resources.get(category).ok()? {
            Object::Reference(id) => self.document.get_dictionary(*id).ok()?,
            object => object.as_dict().ok()?,
        };
        category.get(key).ok()
    }

    fn space(&self, resources: &Dictionary, selected: &[u8]) -> Space {
        let by_name = |selected: &[u8]| match selected {
            b"DeviceGray" | b"CalGray" | b"G" => Space::Gray,
            b"DeviceRGB" | b"CalRGB" | b"RGB" => Space::Rgb,
            b"DeviceCMYK" | b"CMYK" => Space::Cmyk,
            _ => Space::Other,
        };
        let Some(object) = self.resource(resources, b"ColorSpace", selected) else {
            return by_name(selected);
        };
        let object = match object {
            Object::Reference(id) => match self.document.get_object(*id) {
                Ok(object) => object,
                Err(_) => return Space::Other,
            },
            object => object,
        };
        match object {
            Object::Name(selected) => by_name(selected),
            Object::Array(parts) => match parts
                .first()
                .and_then(|part| resolve(self.document, part))
                .and_then(name)
            {
                Some(b"ICCBased") => {
                    let components = parts
                        .get(1)
                        .and_then(|profile| profile.as_reference().ok())
                        .and_then(|id| self.document.get_object(id).ok())
                        .and_then(|object| object.as_stream().ok())
                        .and_then(|stream| stream.dict.get(b"N").ok())
                        .and_then(|components| resolve(self.document, components))
                        .and_then(|components| components.as_i64().ok());
                    match components {
                        Some(1) => Space::Gray,
                        Some(3) => Space::Rgb,
                        Some(4) => Space::Cmyk,
                        _ => Space::Other,
                    }
                }
                Some(family) => by_name(family),
                None => Space::Other,
            },
            _ => Space::Other,
        }
    }

    fn font(&mut self, resources: &Dictionary, selected: &[u8]) -> Result<Rc<Font>, ExtractError> {
        let object = self.resource(resources, b"Font", selected);
        self.load_font(object)
    }

    fn load_font(&mut self, object: Option<&Object>) -> Result<Rc<Font>, ExtractError> {
        let id = object.and_then(|object| object.as_reference().ok());
        if let Some(font) = id.and_then(|id| self.fonts.get(&id)) {
            return Ok(font.clone());
        }
        let dictionary = match (id, object) {
            (Some(id), _) => self.document.get_dictionary(id).ok(),
            (None, Some(object)) => object.as_dict().ok(),
            (None, None) => None,
        };
        let font = Rc::new(Font::read(
            self.document,
            self.budget,
            dictionary.ok_or(ExtractError::Unreadable)?,
        )?);
        if let Some(id) = id {
            self.fonts.insert(id, font.clone());
        }
        Ok(font)
    }

    fn graphics_state(
        &mut self,
        resources: &Dictionary,
        selected: &[u8],
        state: &mut State,
    ) -> Result<(), ExtractError> {
        let document = self.document;
        let Some(dictionary) = self
            .resource(resources, b"ExtGState", selected)
            .and_then(|object| resolve(document, object))
            .and_then(|object| object.as_dict().ok())
        else {
            return Ok(());
        };
        let value = |key: &[u8]| {
            dictionary
                .get(key)
                .ok()
                .and_then(|object| resolve(document, object))
        };
        let mut unread = false;
        for (key, _) in dictionary {
            unread |= match key.as_slice() {
                b"ca" | b"CA" | b"LW" => value(key).and_then(number).is_none(),
                b"TR" | b"TR2" => {
                    !matches!(value(key).and_then(name), Some(b"Identity" | b"Default"))
                }
                b"D" | b"Font" => value(key).is_none_or(|v| v.as_array().is_err()),
                b"SMask" | b"BM" => value(key).is_none(),
                // These change nothing a reader sees of text on a screen.
                b"Type" | b"LC" | b"LJ" | b"ML" | b"RI" | b"OP" | b"op" | b"OPM" | b"BG"
                | b"BG2" | b"UCR" | b"UCR2" | b"FL" | b"SM" | b"SA" | b"AIS" | b"TK" | b"HT"
                | b"UseBlackPtComp" | b"AAPL:AA" => false,
                _ => true,
            };
        }
        if unread {
            self.unread();
        }
        if let Some(alpha) = value(b"ca").and_then(number) {
            state.fill_alpha = alpha.clamp(0.0, 1.0);
        }
        if let Some(alpha) = value(b"CA").and_then(number) {
            state.stroke_alpha = alpha.clamp(0.0, 1.0);
        }
        if let Some(width) = value(b"LW").and_then(number) {
            state.line_width = width;
        }
        // `[dashes phase]`.
        if let Some(dash) = value(b"D").and_then(|dash| dash.as_array().ok()) {
            state.dashed = dash
                .first()
                .and_then(|dashes| resolve(document, dashes))
                .and_then(|dashes| dashes.as_array().ok())
                .is_some_and(|dashes| !dashes.is_empty());
        }
        if let Some(mask) = value(b"SMask") {
            state.soft_mask = name(mask) != Some(b"None");
        }
        if let Some(mode) = value(b"BM") {
            let mode = match mode {
                Object::Array(modes) => modes
                    .first()
                    .and_then(|mode| resolve(document, mode))
                    .and_then(name),
                mode => name(mode),
            };
            state.blend = !matches!(mode, Some(b"Normal" | b"Compatible"));
        }
        // `[font size]`.
        if let Some([font, size]) = value(b"Font")
            .and_then(|font| font.as_array().ok())
            .map(Vec::as_slice)
        {
            state.font = Some(self.load_font(Some(font))?);
            state.font_size = resolve(document, size).and_then(number).unwrap_or_default();
        }
        Ok(())
    }

    fn fill(
        &mut self,
        area: Path,
        state: &State,
        (color, alpha): (Option<Rgb>, f64),
        soft_mask: bool,
        dashed: bool,
    ) -> Result<(), ExtractError> {
        self.drawn += 1;
        if state.concealed {
            return Ok(());
        }
        if self.page.fills.len() >= MAX_FILLS {
            return Err(ExtractError::TooLarge);
        }
        let limit = if soft_mask || state.soft_mask {
            Some(HiddenTextLimit::SoftMask)
        } else if state.blend {
            Some(HiddenTextLimit::BlendMode)
        } else if state.group_alpha {
            Some(HiddenTextLimit::GroupAlpha)
        } else {
            None
        };
        self.order += 1;
        self.page.fills.push(Fill {
            area,
            clips: state.clips.clone(),
            color,
            alpha,
            order: self.order,
            dashed,
            limit,
        });
        Ok(())
    }

    #[expect(clippy::too_many_lines, reason = "one arm per content operator")]
    fn run(
        &mut self,
        content: &[u8],
        resources: &Dictionary,
        mut state: State,
        depth: usize,
    ) -> Result<(), ExtractError> {
        let content = Content::decode(content).map_err(|_| ExtractError::Unreadable)?;
        let mut saved: Vec<State> = Vec::new();
        let mut matrices = TextMatrices::IDENTITY;
        let mut path = Path::default();
        let mut points = 0_usize;
        let mut clip_next: Option<bool> = None;
        // For each open marked content sequence, whether it was concealed before it.
        let mut marked: Vec<bool> = Vec::new();

        for operation in &content.operations {
            let operands = &operation.operands;
            let values = numbers(operands);
            let first = values.first().copied().unwrap_or_default();
            match operation.operator.as_str() {
                "q" => {
                    if saved.len() >= MAX_STATES {
                        return Err(ExtractError::TooLarge);
                    }
                    saved.push(state.clone());
                }
                "Q" => {
                    if let Some(previous) = saved.pop() {
                        // Marked content is not part of the graphics state.
                        let concealed = state.concealed;
                        state = previous;
                        state.concealed = concealed;
                    }
                }
                "cm" => {
                    if let Ok(matrix) = <[f64; 6]>::try_from(values) {
                        state.ctm = Matrix(matrix).then(state.ctm);
                    }
                }
                "gs" => {
                    if let Some(selected) = operands.first().and_then(name) {
                        self.graphics_state(resources, selected, &mut state)?;
                    }
                }
                "g" => (state.fill_space, state.fill) = (Space::Gray, Space::Gray.color(&values)),
                "G" => {
                    (state.stroke_space, state.stroke) = (Space::Gray, Space::Gray.color(&values));
                }
                "rg" => (state.fill_space, state.fill) = (Space::Rgb, Space::Rgb.color(&values)),
                "RG" => {
                    (state.stroke_space, state.stroke) = (Space::Rgb, Space::Rgb.color(&values));
                }
                "k" => (state.fill_space, state.fill) = (Space::Cmyk, Space::Cmyk.color(&values)),
                "K" => {
                    (state.stroke_space, state.stroke) = (Space::Cmyk, Space::Cmyk.color(&values));
                }
                operator @ ("cs" | "CS") => {
                    let space = operands
                        .first()
                        .and_then(name)
                        .map_or(Space::Other, |selected| self.space(resources, selected));
                    let initial = match space {
                        Space::Other => None,
                        _ => Some(BLACK),
                    };
                    if operator == "cs" {
                        (state.fill_space, state.fill) = (space, initial);
                    } else {
                        (state.stroke_space, state.stroke) = (space, initial);
                    }
                }
                // A pattern name leaves no numbers, so no colour.
                "sc" | "scn" => {
                    let pattern = operands.iter().any(|operand| name(operand).is_some());
                    state.fill = state.fill_space.color(&values).filter(|_| !pattern);
                }
                "SC" | "SCN" => {
                    let pattern = operands.iter().any(|operand| name(operand).is_some());
                    state.stroke = state.stroke_space.color(&values).filter(|_| !pattern);
                }
                "m" | "l" => {
                    if let [.., x, y] = values[..] {
                        points += 1;
                        let point = state.ctm.apply(x, y);
                        match path.0.last_mut() {
                            Some(subpath) if operation.operator != "m" => subpath.push(point),
                            _ => path.0.push(vec![point]),
                        }
                    }
                }
                operator @ ("c" | "v" | "y") => {
                    let control: Vec<Point> = values
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|&[x, y]| state.ctm.apply(x, y))
                        .collect();
                    if let Some(subpath) = path.0.last_mut()
                        && let Some(&from) = subpath.last()
                    {
                        // `v` starts its first control at the current point, `y` ends its
                        // second at the last one.
                        let control = match (operator, &control[..]) {
                            ("c", &[first, second, to]) => Some((first, second, to)),
                            ("v", &[second, to]) => Some((from, second, to)),
                            ("y", &[first, to]) => Some((first, to, to)),
                            _ => None,
                        };
                        if let Some((first, second, to)) = control {
                            let before = subpath.len();
                            subpath.extend(curve(from, first, second, to));
                            points += subpath.len() - before;
                        }
                    }
                }
                "h" => close(&mut path),
                "re" => {
                    if let [x, y, width, height] = values[..] {
                        points += 4;
                        path.0
                            .push(state.ctm.quad(x, y, x + width, y + height).to_vec());
                        close(&mut path);
                    }
                }
                operator @ ("W" | "W*") => clip_next = Some(operator == "W*"),
                "w" => state.line_width = first,
                "d" => {
                    state.dashed = operands
                        .first()
                        .and_then(|dashes| dashes.as_array().ok())
                        .is_some_and(|dashes| !dashes.is_empty());
                }
                operator @ ("S" | "s" | "f" | "F" | "f*" | "B" | "B*" | "b" | "b*" | "n") => {
                    if matches!(operator, "s" | "b" | "b*") {
                        close(&mut path);
                    }
                    let mut painted = std::mem::take(&mut path);
                    points = 0;
                    let outline = matches!(operator, "S" | "s" | "B" | "B*" | "b" | "b*")
                        .then(|| stroked(&painted, &state));
                    // A line or a move on its own encloses nothing.
                    painted.0.retain(|subpath| subpath.len() > 2);
                    let clip = clip_next.take().map(|even_odd| {
                        let mut clip = painted.clone();
                        clip.1 = even_odd;
                        clip
                    });
                    if !matches!(operator, "S" | "s" | "n") && !painted.0.is_empty() {
                        painted.1 = operator.ends_with('*');
                        self.fill(
                            painted,
                            &state,
                            (state.fill, state.fill_alpha),
                            false,
                            false,
                        )?;
                    }
                    if let Some(outline) = outline {
                        if outline.0.is_empty() {
                            // Too thin to cover anything, but drawn.
                            self.drawn += 1;
                        } else {
                            // Dashes are no one colour.
                            let color = state.stroke.filter(|_| !state.dashed);
                            let paint = (color, state.stroke_alpha);
                            self.fill(outline, &state, paint, false, state.dashed)?;
                        }
                    }
                    if let Some(clip) = clip {
                        let mut clips = state.clips.as_ref().clone();
                        if clips.len() >= MAX_STATES {
                            return Err(ExtractError::TooLarge);
                        }
                        clips.push(clip);
                        state.clips = Rc::new(clips);
                    }
                }
                "sh" => {
                    let area = state.clips.last().unwrap_or(&self.crop).clone();
                    self.fill(area, &state, (None, state.fill_alpha), false, false)?;
                }
                // An inline image.
                "BI" => {
                    let area = Path::of_quad(state.ctm.quad(0.0, 0.0, 1.0, 1.0));
                    let stencil = operands
                        .first()
                        .and_then(|image| image.as_stream().ok())
                        .is_some_and(|image| self.is_stencil(&image.dict));
                    self.fill(area, &state, (None, state.fill_alpha), stencil, false)?;
                }
                "Do" => {
                    let object = operands
                        .first()
                        .and_then(name)
                        .and_then(|selected| self.resource(resources, b"XObject", selected))
                        .and_then(|object| object.as_reference().ok());
                    let stream = object
                        .and_then(|id| self.document.get_object(id).ok())
                        .and_then(|object| object.as_stream().ok());
                    let Some(stream) = stream else {
                        continue;
                    };
                    match self.get(&stream.dict, b"Subtype").and_then(name) {
                        Some(b"Form") => {
                            self.form(stream, resources, state.clone(), depth + 1)?;
                        }
                        Some(b"Image") => {
                            let off = stream.dict.get(b"OC").is_ok_and(|oc| self.is_off(oc));
                            if !off {
                                let area = Path::of_quad(state.ctm.quad(0.0, 0.0, 1.0, 1.0));
                                let masked = stream.dict.has(b"SMask")
                                    || stream.dict.has(b"Mask")
                                    || self.is_stencil(&stream.dict);
                                self.fill(area, &state, (None, state.fill_alpha), masked, false)?;
                            }
                        }
                        _ => self.unread(),
                    }
                }
                "BMC" => marked.push(state.concealed),
                "BDC" => {
                    marked.push(state.concealed);
                    if operands.first().and_then(name) == Some(b"OC") {
                        let group = match operands.get(1) {
                            Some(Object::Name(selected)) => {
                                self.resource(resources, b"Properties", selected)
                            }
                            object => object,
                        };
                        if group.is_some_and(|group| self.is_off(group)) {
                            state.concealed = true;
                        }
                    }
                }
                "EMC" => {
                    if let Some(concealed) = marked.pop() {
                        state.concealed = concealed;
                    }
                }
                "BT" => matrices = TextMatrices::IDENTITY,
                "Tc" => state.character_spacing = first,
                "Tw" => state.word_spacing = first,
                "Tz" => state.horizontal_scale = first / 100.0,
                "TL" => state.leading = first,
                "Ts" => state.rise = first,
                "Tr" => {
                    let mode = operands.first().and_then(|o| o.as_i64().ok());
                    state.mode = mode
                        .filter(|mode| (0..=7).contains(mode))
                        .unwrap_or_else(|| {
                            self.unread();
                            0
                        });
                }
                "Tf" => {
                    if let Some(selected) = operands.first().and_then(name) {
                        state.font = Some(self.font(resources, selected)?);
                        state.font_size = first;
                    }
                }
                "Td" | "TD" => {
                    if let [x, y] = values[..] {
                        if operation.operator == "TD" {
                            state.leading = -y;
                        }
                        matrices.next_line(x, y);
                    }
                }
                "Tm" => {
                    if let Ok(matrix) = <[f64; 6]>::try_from(values) {
                        matrices.line = Matrix(matrix);
                        matrices.text = matrices.line;
                        matrices.adrift = false;
                    }
                }
                "T*" => matrices.next_line(0.0, -state.leading),
                operator @ ("Tj" | "'" | "\"" | "TJ") => {
                    if operator == "\""
                        && let [word, character] = values[..]
                    {
                        state.word_spacing = word;
                        state.character_spacing = character;
                    }
                    if matches!(operator, "'" | "\"") {
                        matrices.next_line(0.0, -state.leading);
                    }
                    let parts = match operands.last() {
                        Some(Object::Array(parts)) if operator == "TJ" => parts.as_slice(),
                        Some(last) => std::slice::from_ref(last),
                        None => &[],
                    };
                    for part in parts {
                        if let Object::String(bytes, _) = part {
                            self.show(bytes, &state, &mut matrices)?;
                        } else if let Some(adjust) = number(part) {
                            let x = -adjust / 1000.0 * state.font_size * state.horizontal_scale;
                            matrices.text = Matrix::translation(x, 0.0).then(matrices.text);
                        }
                    }
                }
                // These paint nothing and change nothing about how text is seen.
                "ET" | "j" | "J" | "M" | "i" | "ri" | "MP" | "DP" | "BX" | "EX" | "d0" | "d1"
                | "ID" | "EI" => {}
                _ => self.unread(),
            }
            if points > MAX_POINTS {
                return Err(ExtractError::TooLarge);
            }
        }
        Ok(())
    }

    /// Places the glyphs of one string.
    fn show(
        &mut self,
        bytes: &[u8],
        state: &State,
        matrices: &mut TextMatrices,
    ) -> Result<(), ExtractError> {
        let Some(font) = state.font.clone() else {
            return Ok(());
        };
        self.drawn += 1;
        let size = state.font_size;
        let scale = state.horizontal_scale;
        for code in font.codes(bytes) {
            let shape = font.glyph(code);
            let base = matrices.text.then(state.ctm);
            let width = shape.width * size * scale;
            let word = if code == 32 && !font.two_byte() {
                state.word_spacing
            } else {
                0.0
            };
            let advance = width + (state.character_spacing + word) * scale;
            matrices.text = Matrix::translation(advance, 0.0).then(matrices.text);
            let unplaced = shape.unplaced || matrices.adrift;
            matrices.adrift |= shape.unplaced;

            let count = shape.text.chars().count();
            if count == 0 {
                continue;
            }
            self.characters += count;
            if self.characters > MAX_CHARACTERS {
                return Err(ExtractError::TooLarge);
            }
            let [a, b, c, d, ..] = base.0;
            // The height is measured at right angles to the baseline: a slanted upright
            // adds nothing to it.
            let along = a.hypot(b);
            let upward = if along > 0.0 {
                (a * d - b * c).abs() / along
            } else {
                0.0
            };
            let height = (size * upward).abs() * font.height_factor();
            let narrow = (scale * along).abs() < MIN_HORIZONTAL_SCALE * upward.abs();
            // A glyph drawn much smaller than its font's size says is small too.
            let drawn = shape
                .outline_height
                .map(|outline| outline * (size * upward).abs() / X_HEIGHT);
            let small = height < MIN_EFFECTIVE_SIZE_PT
                || drawn.is_some_and(|drawn| drawn < MIN_EFFECTIVE_SIZE_PT);
            let quad = base.quad(
                0.0,
                state.rise - DESCENT * size,
                width,
                state.rise + ASCENT * size,
            );
            let paint = |color, alpha| GlyphPaint { color, alpha };
            let filled = paint(state.fill, state.fill_alpha);
            let stroked = paint(state.stroke, state.stroke_alpha);
            let paints = match state.mode {
                0 | 4 => vec![filled],
                1 | 5 => vec![stroked],
                2 | 6 => vec![filled, stroked],
                _ => Vec::new(),
            };
            let mut limits = shape.limits.clone();
            for (applies, limit) in [
                (state.soft_mask, HiddenTextLimit::SoftMask),
                (state.blend, HiddenTextLimit::BlendMode),
                (state.group_alpha, HiddenTextLimit::GroupAlpha),
            ] {
                if applies {
                    note(&mut limits, limit);
                }
            }
            // A glyph kept without the place rules is never kept without saying so.
            if unplaced && !limits.contains(&HiddenTextLimit::UnverifiedEncoding) {
                note(&mut limits, HiddenTextLimit::UnreadConstruct);
            }
            let mut clipped = false;
            let mut relevant = 0;
            let mut composite = false;
            for clip in state.clips.iter() {
                if clip.0.len() > 1 {
                    composite = true;
                    continue;
                }
                let coverage = clip.coverage(&quad);
                if coverage == Coverage::Inside {
                    continue;
                }
                relevant += 1;
                if coverage == Coverage::Outside {
                    clipped = true;
                }
            }
            if !unplaced && (composite || relevant > 1) {
                note(&mut limits, HiddenTextLimit::CompositeClip);
            }
            let unpainted = paints.iter().all(|paint| paint.alpha < MIN_OPACITY);
            let hidden = state.concealed
                || shape.disagrees
                || unpainted
                || small
                || narrow
                || (!unplaced && (clipped || self.crop.coverage(&quad) == Coverage::Outside));
            let origin = base.apply(0.0, state.rise);
            let end = base.apply(advance, state.rise);
            let direction = if along > 0.0 {
                (a / along, b / along)
            } else {
                (1.0, 0.0)
            };
            self.order += 1;
            self.page.glyphs.push(Glyph {
                text: shape.text,
                quad,
                origin,
                end,
                direction,
                size: height,
                order: self.order,
                paints,
                hidden,
                disagrees: shape.disagrees,
                unread: shape.unread,
                unplaced,
                limits,
            });
        }
        Ok(())
    }
}

/// Ends the last subpath where it began, so that a stroke draws the closing side.
fn close(path: &mut Path) {
    if let Some(subpath) = path.0.last_mut()
        && let Some(&start) = subpath.first()
    {
        subpath.push(start);
    }
}

/// The area a stroke of `path` paints: a quad of the line width along each segment. Caps and
/// joins are left out.
fn stroked(path: &Path, state: &State) -> Path {
    let [a, b, c, d, ..] = state.ctm.0;
    let determinant = a * d - b * c;
    let mut quads = Vec::new();
    for subpath in &path.0 {
        for segment in subpath.windows(2) {
            let &[from, to] = segment else {
                continue;
            };
            let (dx, dy) = (to.x - from.x, to.y - from.y);
            let length = dx.hypot(dy);
            // The length of the segment before the transformation, times the determinant.
            let source = (d * dx - c * dy).hypot(a * dy - b * dx);
            let half = state.line_width.abs() * source / length / 2.0;
            if length <= 0.0 || determinant == 0.0 || !half.is_finite() || half <= 0.0 {
                continue;
            }
            let (nx, ny) = (-dy / length * half, dx / length * half);
            let beside = |point: Point, side: f64| Point {
                x: point.x + nx * side,
                y: point.y + ny * side,
            };
            // All wound the same way, so that crossing segments do not cancel.
            quads.push(vec![
                beside(from, 1.0),
                beside(to, 1.0),
                beside(to, -1.0),
                beside(from, -1.0),
            ]);
        }
    }
    Path(quads, false)
}

/// The part of the font size a glyph's box reaches below and above its baseline.
const DESCENT: f64 = 0.2;
const ASCENT: f64 = 0.75;
/// The height of a lower case letter over its font size, in an ordinary font.
const X_HEIGHT: f64 = 0.45;
