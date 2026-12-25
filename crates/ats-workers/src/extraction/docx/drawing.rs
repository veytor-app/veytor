//! `DrawingML` shapes, pictures and text boxes (spec §6.2): where they sit, what they fill,
//! and the text they hold.

use roxmltree::Node;

use super::compat::elements;
use super::layout::{Depth, Flow, Rect, named};
use super::paint::{self, Rgb, Theme};

const EMU_PER_TWIP: f64 = 635.0;
/// The default insets of a text box, in EMU.
const INSET_X: f64 = 91_440.0;
const INSET_Y: f64 = 45_720.0;

pub(super) struct Drawing<'a, 'input> {
    pub(super) area: Rect,
    /// `None` when it sits in the line and covers nothing.
    pub(super) anchor: Option<Anchor>,
    pub(super) fill: Option<Fill>,
    pub(super) text_boxes: Vec<TextBox<'a, 'input>>,
    /// Whether the estimate cannot place it, or a part of it.
    pub(super) unplaced: bool,
    /// Whether it is a group or a canvas, whose shapes are not placed.
    pub(super) grouped: bool,
    /// Whether it holds a graphic that is not read, such as a chart or a diagram.
    pub(super) unread: bool,
}

#[derive(Clone, Copy)]
pub(super) struct Anchor {
    pub(super) behind: bool,
    pub(super) z: i64,
    /// Whether text does not flow around it, so that the two can overlap.
    pub(super) overlaps: bool,
}

impl Anchor {
    /// `layers` is the first layer of the part it is in.
    pub(super) fn level(self, layers: u8) -> Depth {
        (layers + if self.behind { 0 } else { 2 }, self.z)
    }
}

/// A fill that is not one colour (a picture, a gradient, a pattern) has no colour.
#[derive(Clone, Copy)]
pub(super) struct Fill {
    pub(super) color: Option<Rgb>,
    pub(super) alpha: f64,
}

pub(super) struct TextBox<'a, 'input> {
    pub(super) content: Node<'a, 'input>,
    pub(super) area: Rect,
    /// Whether it does not grow with its text.
    pub(super) fixed: bool,
}

fn twips(node: Option<Node<'_, '_>>, attribute: &str) -> f64 {
    node.and_then(|node| node.attribute(attribute))
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or_default()
        / EMU_PER_TWIP
}

/// The offset along one axis of an anchor, from the page's edge. `edges` are the page size
/// and the two margins of that axis; `relative` is where the paragraph is.
fn offset(
    position: Option<Node<'_, '_>>,
    size: f64,
    (page, before, after): (f64, f64, f64),
    relative: f64,
) -> f64 {
    let Some(position) = position else {
        return before;
    };
    let (start, end) = match position.attribute("relativeFrom") {
        Some("page") => (0.0, page),
        Some("paragraph" | "line" | "character") => (relative, page - after),
        _ => (before, page - after),
    };
    if let Some(align) = named(position, "align").and_then(|node| node.text()) {
        match align {
            "center" => f64::midpoint(start, end) - size / 2.0,
            "right" | "bottom" | "outside" => end - size,
            _ => start,
        }
    } else {
        let offset = named(position, "posOffset")
            .and_then(|node| node.text())
            .and_then(|v| v.trim().parse::<f64>().ok())
            .unwrap_or_default();
        start + offset / EMU_PER_TWIP
    }
}

/// A `wp:anchor` or `wp:inline`, met at the paragraph that `flow` is at.
pub(super) fn read<'a, 'input>(
    node: Node<'a, 'input>,
    flow: &Flow,
    theme: &Theme,
) -> Drawing<'a, 'input> {
    let extent = named(node, "extent");
    let (width, height) = (twips(extent, "cx"), twips(extent, "cy"));
    let anchor = (node.tag_name().name() == "anchor").then(|| Anchor {
        behind: matches!(node.attribute("behindDoc"), Some("1" | "true")),
        z: node
            .attribute("relativeHeight")
            .and_then(|v| v.parse().ok())
            .unwrap_or_default(),
        overlaps: named(node, "wrapNone").is_some(),
    });
    let section = flow.section;
    let (x, y) = if anchor.is_none() {
        (flow.left, flow.y)
    } else if matches!(node.attribute("simplePos"), Some("1" | "true")) {
        let point = named(node, "simplePos");
        (twips(point, "x"), twips(point, "y"))
    } else {
        (
            offset(
                named(node, "positionH"),
                width,
                (section.width, section.left, section.right),
                flow.left,
            ),
            offset(
                named(node, "positionV"),
                height,
                (section.height, section.top, section.bottom),
                flow.y,
            ),
        )
    };
    let area = Rect {
        x0: x,
        y0: y,
        x1: x + width,
        y1: y + height,
    };
    let data = named(node, "graphic").and_then(|graphic| named(graphic, "graphicData"));
    let mut drawing = Drawing {
        area,
        anchor,
        fill: None,
        text_boxes: Vec::new(),
        unplaced: ["positionH", "positionV"]
            .iter()
            .filter_map(|axis| named(node, axis))
            .any(|position| !is_placed(position)),
        grouped: false,
        unread: false,
    };
    for graphic in data.into_iter().flat_map(elements) {
        match graphic.tag_name().name() {
            "pic" => drawing.fill = Some(picture(graphic)),
            "wsp" => {
                drawing.fill = shape_fill(graphic, theme);
                drawing.text_boxes.extend(text_box(graphic, area));
            }
            // A group or a canvas: its text boxes are read at the place of the whole.
            "wgp" | "wpc" => {
                drawing.unplaced = true;
                drawing.grouped = true;
                drawing.text_boxes.extend(
                    graphic
                        .descendants()
                        .filter(|node| node.tag_name().name() == "wsp")
                        .filter_map(|shape| text_box(shape, area)),
                );
            }
            // A chart or a diagram holds no body text, but it may lie over some.
            _ => drawing.unread = true,
        }
    }
    drawing
}

/// Whether [`offset`] knows what this position is relative to.
fn is_placed(position: Node<'_, '_>) -> bool {
    let relative = matches!(
        position.attribute("relativeFrom"),
        Some("page" | "margin" | "column" | "paragraph" | "line" | "character")
    );
    let aligned = named(position, "align").and_then(|node| node.text());
    relative && !matches!(aligned, Some("inside" | "outside"))
}

fn picture(node: Node<'_, '_>) -> Fill {
    Fill {
        color: None,
        // Only the picture's own fill: a shadow's alpha says nothing of it.
        alpha: named(node, "blipFill").map_or(1.0, lowest_alpha),
    }
}

/// A `DrawingML` fraction, in thousandths of a percent.
fn fraction(node: Node<'_, '_>, attribute: &str) -> Option<f64> {
    node.attribute(attribute)?
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
        .map(|value| value / 100_000.0)
}

/// The lowest alpha that an `a:alpha*` inside `node` leaves, else opaque. An alpha that is not
/// read counts as 0, so that nothing under the fill is deleted.
fn lowest_alpha(node: Node<'_, '_>) -> f64 {
    node.descendants()
        .filter_map(|node| {
            let name = node.tag_name().name();
            if !name.starts_with("alpha") {
                return None;
            }
            let alpha = match name {
                "alpha" => fraction(node, "val"),
                // Its amount is optional and is then 100 %.
                "alphaModFix" if node.attribute("amt").is_none() => Some(1.0),
                "alphaModFix" => fraction(node, "amt"),
                // These two are read only as far as they cannot lower the alpha.
                "alphaMod" => fraction(node, "val")
                    .filter(|amount| *amount >= 1.0)
                    .map(|_| 1.0),
                "alphaOff" => fraction(node, "val")
                    .filter(|amount| *amount >= 0.0)
                    .map(|_| 1.0),
                _ => None,
            };
            Some(alpha.map_or(0.0, |alpha| alpha.clamp(0.0, 1.0)))
        })
        .fold(1.0, f64::min)
}

/// The fill of the shape properties, else of the shape style.
fn shape_fill(shape: Node<'_, '_>, theme: &Theme) -> Option<Fill> {
    // A fill whose colour is not read still fills.
    let unread = |fill| Fill {
        color: None,
        alpha: lowest_alpha(fill),
    };
    for fill in named(shape, "spPr").into_iter().flat_map(elements) {
        match fill.tag_name().name() {
            "noFill" => return None,
            "solidFill" => return Some(color(fill, theme).unwrap_or_else(|| unread(fill))),
            "gradFill" | "blipFill" | "pattFill" => return Some(unread(fill)),
            _ => {}
        }
    }
    let reference = named(named(shape, "style")?, "fillRef")?;
    (reference.attribute("idx") != Some("0"))
        .then(|| color(reference, theme).unwrap_or_else(|| unread(reference)))
}

/// The `DrawingML` colour inside `holder`, with its modifiers. A colour that is not known, or
/// has a modifier that is not handled, is `None` and keeps the alpha that was read.
fn color(holder: Node<'_, '_>, theme: &Theme) -> Option<Fill> {
    let node = elements(holder).into_iter().next()?;
    let mut color = match node.tag_name().name() {
        "srgbClr" => node.attribute("val").and_then(Rgb::parse),
        "sysClr" => paint::system(node.attribute("val"), node.attribute("lastClr")),
        "schemeClr" => node.attribute("val").and_then(|name| theme.color(name)),
        "prstClr" => match node.attribute("val") {
            Some("white") => Some(paint::WHITE),
            Some("black") => Some(paint::BLACK),
            _ => None,
        },
        _ => None,
    };
    let mut alpha = 1.0_f64;
    let mut unread_alpha = false;
    for modifier in elements(node) {
        let name = modifier.tag_name().name();
        let Some(amount) = fraction(modifier, "val") else {
            color = None;
            unread_alpha |= name.starts_with("alpha");
            continue;
        };
        match name {
            "alpha" => alpha = amount.clamp(0.0, 1.0),
            "tint" | "shade" | "lumMod" | "lumOff" => {
                color = color.map(|color| color.modified(name, amount));
            }
            _ => {
                color = None;
                // These two still say how see-through the colour is.
                match name {
                    "alphaMod" => alpha = (alpha * amount).clamp(0.0, 1.0),
                    "alphaOff" => alpha = (alpha + amount).clamp(0.0, 1.0),
                    _ => {}
                }
            }
        }
    }
    if unread_alpha {
        alpha = 0.0;
    }
    Some(Fill { color, alpha })
}

fn text_box<'a, 'input>(shape: Node<'a, 'input>, area: Rect) -> Option<TextBox<'a, 'input>> {
    let content = named(named(shape, "txbx")?, "txbxContent")?;
    let body = named(shape, "bodyPr");
    let inset = |name, default: f64| {
        body.and_then(|body| body.attribute(name))
            .and_then(|v: &str| v.parse::<f64>().ok())
            .unwrap_or(default)
            / EMU_PER_TWIP
    };
    Some(TextBox {
        content,
        area: Rect {
            x0: area.x0 + inset("lIns", INSET_X),
            y0: area.y0 + inset("tIns", INSET_Y),
            x1: area.x1 - inset("rIns", INSET_X),
            y1: area.y1 - inset("bIns", INSET_Y),
        },
        fixed: body.is_none_or(|body| named(body, "spAutoFit").is_none()),
    })
}
