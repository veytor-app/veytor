//! The line estimate (ADR 0016 A1): where each line sits on its page, from the section, the
//! paragraph order, the font size and the line spacing. Lengths are in twips. Nothing is
//! rendered, so it is an estimate, used only to judge what is covered, clipped or off the page.

use roxmltree::Node;

use super::compat::elements;
use super::paint::{Paint, Rgb, Shade};

/// Where something lies in the stack of a page, the higher over the lower: the layer (behind
/// the text, the text, in front of it), then the order within the layer.
pub(super) type Depth = (u8, i64);
/// Body text lies over every shape behind it and under every shape in front of it.
pub(super) const BODY: Depth = (BODY_LAYERS + 1, 0);
/// The first layer of the body. The three below it are those of the headers and footers,
/// which lie under everything in the body.
pub(super) const BODY_LAYERS: u8 = 3;
/// The text of a header or footer, between its own shapes.
const PART_TEXT: Depth = (1, 0);
/// Single line spacing as a share of the font size.
const LINE_EM: f64 = 1.15;
/// The distance between default tab stops.
const TAB: f64 = 720.0;
/// How close to the edge of its page the reach of a moved run stops: a point, so that a shape
/// over the whole page still holds it when its own size was rounded.
const PAGE_EDGE: f64 = 20.0;

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Rect {
    pub(super) x0: f64,
    pub(super) y0: f64,
    pub(super) x1: f64,
    pub(super) y1: f64,
}

impl Rect {
    pub(super) fn contains(self, other: Self) -> bool {
        self.x0 <= other.x0 && self.y0 <= other.y0 && self.x1 >= other.x1 && self.y1 >= other.y1
    }

    /// What of `self` lies outside `other`, as rectangles.
    fn without(self, other: Self) -> Vec<Self> {
        if !self.overlaps(other) {
            return vec![self];
        }
        let (top, bottom) = (self.y0.max(other.y0), self.y1.min(other.y1));
        [
            Self { y1: top, ..self },
            Self { y0: bottom, ..self },
            Self {
                x1: other.x0,
                y0: top,
                y1: bottom,
                ..self
            },
            Self {
                x0: other.x1,
                y0: top,
                y1: bottom,
                ..self
            },
        ]
        .into_iter()
        .filter(|part| part.x0 < part.x1 && part.y0 < part.y1)
        .collect()
    }

    /// Whether `areas` together leave nothing of `self` showing.
    pub(super) fn buried(self, areas: impl Iterator<Item = Self>) -> bool {
        /// Past this many fragments, the answer is taken to be no.
        const MAX_PARTS: usize = 64;
        let mut left = vec![self];
        for area in areas {
            left = left
                .into_iter()
                .flat_map(|part| part.without(area))
                .collect();
            if left.is_empty() || left.len() > MAX_PARTS {
                break;
            }
        }
        left.is_empty()
    }

    pub(super) fn overlaps(self, other: Self) -> bool {
        self.x0 < other.x1 && other.x0 < self.x1 && self.y0 < other.y1 && other.y0 < self.y1
    }
}

/// The page size and margins of a section.
#[derive(Debug, Clone, Copy)]
pub(super) struct Section {
    pub(super) width: f64,
    pub(super) height: f64,
    pub(super) top: f64,
    pub(super) bottom: f64,
    pub(super) left: f64,
    pub(super) right: f64,
    /// Where the text of a page starts: the top margin, or below a taller header.
    pub(super) start: f64,
    /// Whether `w:top` is negative, which lets the header lie over the body.
    pub(super) overlapped: bool,
    /// The distance of the header from the top edge, and of the footer from the bottom one.
    pub(super) header: f64,
    pub(super) footer: f64,
}

impl Default for Section {
    fn default() -> Self {
        Self {
            width: 12_240.0,
            height: 15_840.0,
            top: 1440.0,
            bottom: 1440.0,
            left: 1440.0,
            right: 1440.0,
            start: 1440.0,
            overlapped: false,
            header: 720.0,
            footer: 720.0,
        }
    }
}

impl Section {
    fn page(self) -> Rect {
        Rect {
            x0: 0.0,
            y0: 0.0,
            x1: self.width,
            y1: self.height,
        }
    }

    pub(super) fn text_width(self) -> f64 {
        (self.width - self.left - self.right).max(1.0)
    }
}

/// A column that text flows down: the page body, a table cell, a frame or a text box.
#[derive(Debug, Clone, Copy)]
pub(super) struct Flow {
    pub(super) section: Section,
    pub(super) left: f64,
    pub(super) width: f64,
    pub(super) y: f64,
    pub(super) page: usize,
    /// Lines below this are not shown.
    pub(super) clip: Option<f64>,
    /// Whether text past the bottom margin goes to the next page.
    pub(super) paged: bool,
    pub(super) level: Depth,
    /// Whether this is the text of a box, which does not flow around shapes.
    pub(super) boxed: bool,
    /// The fill of the enclosing text box.
    pub(super) fill: Backing,
    /// The header, footer or note being laid out; `None` is the body.
    pub(super) part: Option<usize>,
    /// Whether floating content leaves the text where it was, as in a header. A footer is
    /// placed by its height, so there it counts.
    pub(super) floats_aside: bool,
    /// The first layer of its shapes.
    pub(super) layers: u8,
    /// Whether the estimate has no place for it on a page.
    pub(super) unplaced: bool,
    /// Whether it is hidden text as a whole: a note whose reference is hidden.
    pub(super) concealed: bool,
}

impl Flow {
    pub(super) fn body(section: Section) -> Self {
        Self {
            section,
            left: section.left,
            width: section.text_width(),
            y: section.start,
            page: 0,
            clip: None,
            paged: true,
            level: BODY,
            boxed: false,
            fill: Backing::None,
            part: None,
            floats_aside: false,
            layers: BODY_LAYERS,
            unplaced: false,
            concealed: false,
        }
    }

    /// The column of a header, footer or note, which stays on one page, from `y` down.
    pub(super) fn part(section: Section, part: usize, y: f64) -> Self {
        Self {
            y,
            paged: false,
            level: PART_TEXT,
            part: Some(part),
            layers: 0,
            ..Self::body(section)
        }
    }

    pub(super) fn new_page(&mut self) {
        if self.paged {
            self.page += 1;
            self.y = self.section.start;
        }
    }
}

/// What a line is drawn on.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Backing {
    /// Nothing of its own: the page and what lies under it.
    None,
    Uniform(Rgb),
    Translucent(Rgb, f64),
    /// A picture, gradient or pattern: no one colour to judge contrast against.
    Mixed,
    /// A group's own shapes are not placed, so contrast is not judged.
    Unjudged,
    /// A colour that is not read, so contrast is not judged.
    Unread,
}

/// A run, or the part of it that falls on one line.
pub(super) struct Piece {
    pub(super) text: String,
    /// The line box.
    pub(super) line: Rect,
    pub(super) page: usize,
    pub(super) level: Depth,
    pub(super) boxed: bool,
    pub(super) part: Option<usize>,
    pub(super) unplaced: bool,
    /// A reader cannot see it, whatever lies under or over it.
    pub(super) hidden: bool,
    /// How it is painted is not read, so contrast is not judged.
    pub(super) unread: bool,
    /// How far `w:position` raises it off its line, in twips; negative lowers it.
    pub(super) raise: f64,
    /// The height of the page its line is on.
    pub(super) page_height: f64,
    /// `None` is the automatic colour.
    pub(super) paint: Option<Paint>,
    /// The highlight or shading it is drawn on.
    pub(super) shade: Option<Shade>,
    pub(super) fill: Backing,
}

impl Piece {
    /// A piece with no text: it only gives its line a height.
    pub(super) fn empty() -> Self {
        Self {
            text: String::new(),
            line: Rect::default(),
            page: 0,
            level: BODY,
            boxed: false,
            part: None,
            unplaced: false,
            hidden: false,
            unread: false,
            raise: 0.0,
            page_height: 0.0,
            paint: None,
            shade: None,
            fill: Backing::None,
        }
    }
}

impl Piece {
    /// The line box, extended by the distance the run is moved off it. Where in it the run
    /// is drawn is not certain, so only what holds all of it covers the run. Nothing shows
    /// past the page, so the distance ends at its edge.
    pub(super) fn reach(&self) -> Rect {
        let top = self.line.y0.min(PAGE_EDGE);
        let bottom = self.line.y1.max(self.page_height - PAGE_EDGE);
        Rect {
            y0: (self.line.y0 - self.raise.max(0.0)).max(top),
            y1: (self.line.y1 - self.raise.min(0.0)).min(bottom),
            ..self.line
        }
    }
}

pub(super) enum Item {
    Piece(Piece),
    EndLine,
}

/// A filled area anchored on a page. A fill that is not one colour has none.
pub(super) struct Shape {
    pub(super) page: usize,
    /// The header, footer or note that holds it, whose pages it then is on.
    pub(super) part: Option<usize>,
    pub(super) area: Rect,
    pub(super) level: Depth,
    /// Whether body text flows around it.
    pub(super) wrapped: bool,
    pub(super) color: Option<Rgb>,
    pub(super) alpha: f64,
    /// A graphic that is not read: it covers nothing, and lying over a line it is a limit.
    pub(super) unread: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Align {
    #[default]
    Left,
    Center,
    Right,
}

/// The line being filled. Its pieces get their line box when it ends.
pub(super) struct Line {
    /// Its first piece in the items.
    first: usize,
    used: f64,
    size: f64,
}

/// The lines of one paragraph.
pub(super) struct Lines {
    pub(super) indent_left: f64,
    pub(super) indent_right: f64,
    pub(super) align: Align,
    /// `w:line` in twips, and whether it is a height rather than a multiple of 240.
    pub(super) spacing: (Option<f64>, bool),
}

impl Lines {
    fn width(&self, flow: &Flow) -> f64 {
        (flow.width - self.indent_left - self.indent_right).max(1.0)
    }

    fn height(&self, size: f64) -> f64 {
        let single = size * LINE_EM;
        match self.spacing {
            (Some(line), true) => line,
            (Some(line), false) => single * line / 240.0,
            (None, _) => single,
        }
    }

    pub(super) fn start(&self, items: &[Item]) -> Line {
        Line {
            first: items.len(),
            used: 0.0,
            size: 0.0,
        }
    }

    /// Adds `text` of one run, breaking it where the line is full. `advance` is the width of
    /// one glyph and `size` the height of the font, zero for text that takes no room.
    pub(super) fn add(
        &self,
        flow: &mut Flow,
        items: &mut Vec<Item>,
        line: &mut Line,
        text: &str,
        (advance, size): (f64, f64),
        piece: &dyn Fn(String) -> Piece,
    ) {
        let width = self.width(flow);
        let mut part = String::new();
        for c in text.chars() {
            if c == '\n' {
                part.push(c);
                items.push(Item::Piece(piece(std::mem::take(&mut part))));
                line.size = line.size.max(size);
                self.end(flow, items, line);
                continue;
            }
            let step = match c {
                '\t' if advance > 0.0 => TAB - line.used % TAB,
                _ => advance,
            };
            if line.used > 0.0 && step > 0.0 && line.used + step > width {
                if !part.is_empty() {
                    items.push(Item::Piece(piece(std::mem::take(&mut part))));
                }
                self.end(flow, items, line);
            }
            line.used += step;
            line.size = line.size.max(size);
            part.push(c);
        }
        if !part.is_empty() {
            items.push(Item::Piece(piece(part)));
        }
    }

    /// Places the line and moves the flow past it.
    pub(super) fn end(&self, flow: &mut Flow, items: &mut [Item], line: &mut Line) {
        let height = self.height(line.size);
        if flow.y + height > flow.section.height - flow.section.bottom
            && flow.y > flow.section.start
        {
            flow.new_page();
        }
        let room = self.width(flow) - line.used;
        let shift = match self.align {
            Align::Left => 0.0,
            Align::Center => room / 2.0,
            Align::Right => room,
        };
        let x0 = flow.left + self.indent_left + shift;
        let area = Rect {
            x0,
            y0: flow.y,
            x1: x0 + line.used,
            y1: flow.y + height,
        };
        let clipped = flow
            .clip
            .is_some_and(|clip| f64::midpoint(area.y0, area.y1) > clip);
        let off_page = !flow.unplaced && line.used > 0.0 && !area.overlaps(flow.section.page());
        for item in &mut items[line.first..] {
            if let Item::Piece(piece) = item {
                piece.line = area;
                piece.page_height = flow.section.height;
                piece.page = flow.page;
                piece.part = flow.part;
                piece.unplaced = flow.unplaced;
                piece.hidden |= clipped || off_page || flow.concealed;
            }
        }
        flow.y += height;
        *line = self.start(items);
    }
}

/// The children of `node` with this local name, in any namespace.
pub(super) fn named<'a, 'input>(node: Node<'a, 'input>, name: &str) -> Option<Node<'a, 'input>> {
    elements(node)
        .into_iter()
        .find(|child| child.tag_name().name() == name)
}
