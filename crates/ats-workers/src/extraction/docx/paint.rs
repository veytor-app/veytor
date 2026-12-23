//! The colour of a run as it is seen (spec §6.2): theme colours, tints and shades, the
//! `w14` text effects, and contrast. All arithmetic, nothing is rendered.

use roxmltree::{Document, Node};

use super::compat::elements;

const A: &str = "http://schemas.openxmlformats.org/drawingml/2006/main";
const W14: &str = "http://schemas.microsoft.com/office/word/2010/wordml";

pub(super) const WHITE: Rgb = Rgb(0xFF, 0xFF, 0xFF);
pub(super) const BLACK: Rgb = Rgb(0, 0, 0);

/// The names of the colour scheme, in the order [`Theme`] keeps them.
const SCHEME: [&str; 12] = [
    "dk1", "lt1", "dk2", "lt2", "accent1", "accent2", "accent3", "accent4", "accent5", "accent6",
    "hlink", "folHlink",
];

#[derive(Debug, Clone, Copy)]
pub(super) struct Rgb(u8, u8, u8);

impl Rgb {
    /// Six hexadecimal digits; `auto` and anything else give nothing.
    pub(super) fn parse(hex: &str) -> Option<Self> {
        if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let [_, red, green, blue] = u32::from_str_radix(hex, 16).ok()?.to_be_bytes();
        Some(Self(red, green, blue))
    }

    pub(super) fn highlight(name: &str) -> Option<Self> {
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

    pub(super) fn contrast(self, other: Self) -> f64 {
        let (a, b) = (self.luminance(), other.luminance());
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    /// `self` painted over `under` with `alpha` (source-over, in sRGB).
    pub(super) fn over(self, under: Self, alpha: f64) -> Self {
        let blend = |top: u8, bottom: u8| {
            channel((f64::from(top) * alpha + f64::from(bottom) * (1.0 - alpha)) / 255.0)
        };
        Self(
            blend(self.0, under.0),
            blend(self.1, under.1),
            blend(self.2, under.2),
        )
    }

    /// `self` after a lightness modifier of `DrawingML`; others leave it as it is.
    pub(super) fn modified(self, name: &str, amount: f64) -> Self {
        match name {
            "tint" => self.relight(|l| l * amount + (1.0 - amount)),
            "shade" | "lumMod" => self.relight(|l| l * amount),
            "lumOff" => self.relight(|l| l + amount),
            _ => self,
        }
    }

    /// `self` with its HSL lightness replaced by `change` of it.
    fn relight(self, change: impl FnOnce(f64) -> f64) -> Self {
        let [r, g, b] = [self.0, self.1, self.2].map(|c| f64::from(c) / 255.0);
        let (max, min) = (r.max(g).max(b), r.min(g).min(b));
        let lightness = f64::midpoint(max, min);
        let span = 1.0 - (2.0 * lightness - 1.0).abs();
        let saturation = if span > 0.0 { (max - min) / span } else { 0.0 };
        let new = change(lightness).clamp(0.0, 1.0);
        // The same hue: each channel keeps its place between the darkest and the lightest.
        let chroma = (1.0 - (2.0 * new - 1.0).abs()) * saturation;
        let place = |c: f64| {
            let position = if max > min {
                (c - min) / (max - min)
            } else {
                0.5
            };
            channel(new + chroma * (position - 0.5))
        };
        Self(place(r), place(g), place(b))
    }
}

/// A channel from the unit interval.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the value is clamped to 0..=255 first"
)]
fn channel(unit: f64) -> u8 {
    (unit * 255.0).round().clamp(0.0, 255.0) as u8
}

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
