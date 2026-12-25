//! The colour of a run as it is seen (spec §6.2): theme colours, tints and shades, the
//! `w14` text effects, and contrast. All arithmetic, nothing is rendered.

use roxmltree::{Document, Node};

use super::compat::elements;
pub(super) use crate::extraction::color::{BLACK, Rgb, WHITE};

const A: &str = "http://schemas.openxmlformats.org/drawingml/2006/main";
const W14: &str = "http://schemas.microsoft.com/office/word/2010/wordml";

/// What a shading paints.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum Shade {
    Color(Rgb),
    /// A pattern, which is no one colour.
    Pattern,
    /// A colour that is not read.
    Unread,
}

/// The names `w:themeColor` uses for what `w:clrSchemeMapping` can move, and the attribute
/// of the mapping that moves each.
const MAPPED: [(&str, &str, &str); 12] = [
    ("text1", "tx1", "t1"),
    ("background1", "bg1", "bg1"),
    ("text2", "tx2", "t2"),
    ("background2", "bg2", "bg2"),
    ("accent1", "accent1", "accent1"),
    ("accent2", "accent2", "accent2"),
    ("accent3", "accent3", "accent3"),
    ("accent4", "accent4", "accent4"),
    ("accent5", "accent5", "accent5"),
    ("accent6", "accent6", "accent6"),
    ("hyperlink", "hlink", "hyperlink"),
    ("followedHyperlink", "folHlink", "followedHyperlink"),
];

/// A system colour is what the system says, whatever it was when last saved.
pub(super) fn system(value: Option<&str>, last: Option<&str>) -> Option<Rgb> {
    match value {
        Some("window") => Some(WHITE),
        Some("windowText") => Some(BLACK),
        _ => last.and_then(Rgb::parse),
    }
}

/// The names of the colour scheme, in the order [`Theme`] keeps them.
const SCHEME: [&str; 12] = [
    "dk1", "lt1", "dk2", "lt2", "accent1", "accent2", "accent3", "accent4", "accent5", "accent6",
    "hlink", "folHlink",
];

/// The typeface a font slot names.
#[derive(Debug, Clone)]
pub(super) enum Font {
    Named(String),
    /// A theme font without a typeface of its own: the application takes one of the theme's
    /// fonts for scripts, and which is not known. Empty when the theme names none.
    Scripts(Vec<String>),
}

impl Default for Font {
    fn default() -> Self {
        Self::Scripts(Vec::new())
    }
}

/// The typefaces of a theme, the major and the minor font, each latin, East Asian and complex.
const TYPEFACES: [&str; 3] = ["latin", "ea", "cs"];

/// The colour scheme and the fonts of the document. A package without a theme part has white,
/// black and no font.
pub(super) struct Theme {
    colors: [Option<Rgb>; 12],
    /// The scheme colour each name of [`MAPPED`] stands for, when the settings say.
    mapping: [Option<String>; 12],
    /// The colours the theme defines in a way that is not read.
    unread: [bool; 12],
    fonts: [[Font; 3]; 2],
}

impl Default for Theme {
    fn default() -> Self {
        let mut colors = [None; 12];
        colors[0] = Some(BLACK);
        colors[1] = Some(WHITE);
        Self {
            colors,
            mapping: Default::default(),
            unread: [false; 12],
            fonts: Default::default(),
        }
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
                // A modifier of a theme colour is not read.
                if !elements(*color).is_empty() {
                    None
                } else if color.tag_name().name() == "sysClr" {
                    system(color.attribute("val"), color.attribute("lastClr"))
                } else {
                    color
                        .attribute("val")
                        .filter(|_| color.tag_name().name() == "srgbClr")
                        .and_then(Rgb::parse)
                }
            });
            theme.unread[slot] = theme.colors[slot].is_none();
        }
        for (group, name) in ["majorFont", "minorFont"].into_iter().enumerate() {
            let Some(fonts) = document
                .descendants()
                .find(|node| node.has_tag_name((A, name)))
            else {
                continue;
            };
            let fonts = elements(fonts);
            let typeface = |font: &Node<'_, '_>| {
                font.attribute("typeface")
                    .filter(|typeface| !typeface.is_empty())
                    .map(str::to_owned)
            };
            let scripts: Vec<String> = fonts
                .iter()
                .filter(|font| font.has_tag_name((A, "font")))
                .filter_map(&typeface)
                .collect();
            theme.fonts[group] = TYPEFACES.map(|face| {
                fonts
                    .iter()
                    .find(|font| font.has_tag_name((A, face)))
                    .and_then(&typeface)
                    .map_or_else(|| Font::Scripts(scripts.clone()), Font::Named)
            });
        }
        theme
    }

    /// The typeface of a theme font attribute, such as `minorEastAsia`.
    pub(super) fn font(&self, name: &str) -> Font {
        let group = ["major", "minor"]
            .iter()
            .enumerate()
            .find_map(|(group, prefix)| Some((group, name.strip_prefix(prefix)?)));
        let face = group.and_then(|(group, face)| {
            let face = match face {
                "Ascii" | "HAnsi" => 0,
                "EastAsia" => 1,
                "Bidi" => 2,
                _ => return None,
            };
            Some(self.fonts[group][face].clone())
        });
        face.unwrap_or_default()
    }

    /// Takes the `w:clrSchemeMapping` of the settings.
    pub(super) fn map(&mut self, mapping: Node<'_, '_>) {
        self.mapping = MAPPED.map(|(_, _, attribute)| {
            mapping
                .attribute((
                    mapping.tag_name().namespace().unwrap_or_default(),
                    attribute,
                ))
                .map(str::to_owned)
        });
    }

    /// The colour of a `w:themeColor` or `w14:schemeClr` name.
    pub(super) fn color(&self, name: &str) -> Option<Rgb> {
        self.colors[self.slot(name)?]
    }

    /// Whether the theme defines the colour of this name and it is not read.
    pub(super) fn is_unread(&self, name: Option<&str>) -> bool {
        name.and_then(|name| self.slot(name))
            .is_some_and(|slot| self.unread[slot])
    }

    fn slot(&self, name: &str) -> Option<usize> {
        let name = MAPPED
            .iter()
            .position(|(word, drawing, _)| name == *word || name == *drawing)
            .and_then(|at| self.mapping[at].as_deref())
            .unwrap_or(name);
        let slot = match name {
            "text1" | "dark1" | "tx1" => "dk1",
            "background1" | "light1" | "bg1" => "lt1",
            "text2" | "dark2" | "tx2" => "dk2",
            "background2" | "light2" | "bg2" => "lt2",
            "hyperlink" => "hlink",
            "followedHyperlink" => "folHlink",
            other => other,
        };
        SCHEME.iter().position(|known| *known == slot)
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

/// What a `w14` effect element says: its paint, when it can be told, and whether a part of it
/// is not read.
pub(super) struct Effect {
    pub(super) paint: Option<Paint>,
    pub(super) unread: bool,
}

/// The paint of a `w14` effect element. Only `w14:noFill` is no paint: a fill whose colour is
/// not read says nothing.
pub(super) fn effect(node: Node<'_, '_>, theme: &Theme) -> Effect {
    let mut effect = Effect {
        paint: None,
        unread: false,
    };
    for fill in elements(node) {
        if fill.tag_name().namespace() != Some(W14) {
            effect.unread = true;
            continue;
        }
        let holders = match fill.tag_name().name() {
            "noFill" => {
                effect.paint = Some(Vec::new());
                return effect;
            }
            "solidFill" => vec![fill],
            "gradFill" => elements(fill)
                .into_iter()
                .filter(|list| list.tag_name().name() == "gsLst")
                .flat_map(elements)
                .collect(),
            // The line of an outline, not its paint.
            "prstDash" | "round" | "bevel" | "miter" => continue,
            _ => {
                effect.unread = true;
                continue;
            }
        };
        let mut stops = Vec::new();
        for holder in &holders {
            match stop(*holder, theme) {
                Some((stop, unread)) => {
                    effect.unread |= unread;
                    stops.push(stop);
                }
                None => effect.unread = true,
            }
        }
        effect.unread |= holders.is_empty();
        effect.paint = (!stops.is_empty()).then_some(stops);
        return effect;
    }
    effect
}

/// The colour element inside `holder`, with its modifiers, and whether one is not read.
fn stop(holder: Node<'_, '_>, theme: &Theme) -> Option<(Stop, bool)> {
    elements(holder).into_iter().find_map(|node| {
        let value = node.attribute((W14, "val"))?;
        let mut color = match node.tag_name().name() {
            "srgbClr" => Rgb::parse(value)?,
            "schemeClr" => theme.color(value)?,
            _ => return None,
        };
        let (mut alpha, mut unread) = (1.0, false);
        for modifier in elements(node) {
            let name = modifier.tag_name().name();
            let amount = modifier
                .attribute((W14, "val"))
                .and_then(|v| v.parse::<f64>().ok())
                .map(|v| v / 100_000.0);
            match (name, amount) {
                // `w14` stores transparency, the opposite of `a:alpha`.
                ("alpha", Some(amount)) => alpha = 1.0 - amount.clamp(0.0, 1.0),
                ("tint" | "shade" | "lumMod" | "lumOff", Some(amount)) => {
                    color = color.modified(name, amount);
                }
                _ => unread = true,
            }
        }
        Some((Stop { color, alpha }, unread))
    })
}
