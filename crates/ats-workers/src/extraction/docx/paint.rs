//! The colour of a run as it is seen (spec §6.2): theme colours, tints and shades, the
//! `w14` text effects, and contrast. All arithmetic, nothing is rendered.

use roxmltree::{Document, Node};

use super::compat::elements;
pub(super) use crate::extraction::color::{BLACK, Rgb, WHITE};

const A: &str = "http://schemas.openxmlformats.org/drawingml/2006/main";
const W14: &str = "http://schemas.microsoft.com/office/word/2010/wordml";

/// The names of the colour scheme, in the order [`Theme`] keeps them.
const SCHEME: [&str; 12] = [
    "dk1", "lt1", "dk2", "lt2", "accent1", "accent2", "accent3", "accent4", "accent5", "accent6",
    "hlink", "folHlink",
];

/// The colour scheme of the document. A package without a theme part has white and black.
pub(super) struct Theme {
    colors: [Option<Rgb>; 12],
}

impl Default for Theme {
    fn default() -> Self {
        let mut colors = [None; 12];
        colors[0] = Some(BLACK);
        colors[1] = Some(WHITE);
        Self { colors }
    }
}

impl Theme {
    pub(super) fn read(document: &Document<'_>) -> Self {
        let mut theme = Self::default();
        let scheme = document
            .descendants()
            .find(|node| node.has_tag_name((A, "clrScheme")));
        for entry in scheme.into_iter().flat_map(elements) {
            let name = entry.tag_name().name();
            let Some(slot) = SCHEME.iter().position(|slot| *slot == name) else {
                continue;
            };
            theme.colors[slot] = elements(entry).first().and_then(|color| {
                color
                    .attribute("lastClr")
                    .or_else(|| color.attribute("val"))
                    .and_then(Rgb::parse)
            });
        }
        theme
    }

    /// The colour of a `w:themeColor` or `w14:schemeClr` name.
    pub(super) fn color(&self, name: &str) -> Option<Rgb> {
        let slot = match name {
            "text1" | "dark1" | "tx1" => "dk1",
            "background1" | "light1" | "bg1" => "lt1",
            "text2" | "dark2" | "tx2" => "dk2",
            "background2" | "light2" | "bg2" => "lt2",
            "hyperlink" => "hlink",
            "followedHyperlink" => "folHlink",
            other => other,
        };
        let slot = SCHEME.iter().position(|known| *known == slot)?;
        self.colors[slot]
    }

    /// A theme reference with its `tint` or `shade`, two hexadecimal digits out of 255.
    pub(super) fn resolve(
        &self,
        name: Option<&str>,
        tint: Option<&str>,
        shade: Option<&str>,
    ) -> Option<Rgb> {
        let fraction = |hex: &str| {
            u8::from_str_radix(hex, 16)
                .ok()
                .map(|v| f64::from(v) / 255.0)
        };
        let mut color = self.color(name?)?;
        if let Some(tint) = tint.and_then(fraction) {
            color = color.relight(|l| l * tint + (1.0 - tint));
        }
        if let Some(shade) = shade.and_then(fraction) {
            color = color.relight(|l| l * shade);
        }
        Some(color)
    }
}

/// One colour of a paint and its alpha.
#[derive(Debug, Clone, Copy)]
pub(super) struct Stop {
    pub(super) color: Rgb,
    pub(super) alpha: f64,
}

/// What a `w14:textFill` or `w14:textOutline` paints with: nothing for `w14:noFill`, one stop
/// for a solid fill, several for a gradient.
pub(super) type Paint = Vec<Stop>;

/// The paint of a `w14` effect element; `None` when it does not say.
pub(super) fn effect(node: Node<'_, '_>, theme: &Theme) -> Option<Paint> {
    for fill in elements(node) {
        if fill.tag_name().namespace() != Some(W14) {
            continue;
        }
        return match fill.tag_name().name() {
            "noFill" => Some(Vec::new()),
            "solidFill" => Some(stop(fill, theme).into_iter().collect()),
            "gradFill" => Some(
                elements(fill)
                    .into_iter()
                    .flat_map(elements)
                    .filter_map(|gradient_stop| stop(gradient_stop, theme))
                    .collect(),
            ),
            _ => continue,
        };
    }
    None
}

/// The colour element inside `holder`, with its modifiers.
fn stop(holder: Node<'_, '_>, theme: &Theme) -> Option<Stop> {
    elements(holder).into_iter().find_map(|node| {
        let value = node.attribute((W14, "val"))?;
        let mut color = match node.tag_name().name() {
            "srgbClr" => Rgb::parse(value)?,
            "schemeClr" => theme.color(value)?,
            _ => return None,
        };
        let mut alpha = 1.0;
        for modifier in elements(node) {
            let Some(amount) = modifier
                .attribute((W14, "val"))
                .and_then(|v| v.parse::<f64>().ok())
                .map(|v| v / 100_000.0)
            else {
                continue;
            };
            match modifier.tag_name().name() {
                // The spec reads it as the glyph's alpha.
                "alpha" => alpha = amount.clamp(0.0, 1.0),
                name => color = color.modified(name, amount),
            }
        }
        Some(Stop { color, alpha })
    })
}
