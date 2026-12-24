//! Colours as a reader sees them, shared by both formats (spec §6.2).

pub(crate) const WHITE: Rgb = Rgb(0xFF, 0xFF, 0xFF);
pub(crate) const BLACK: Rgb = Rgb(0, 0, 0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Rgb(pub(crate) u8, pub(crate) u8, pub(crate) u8);

impl Rgb {
    /// Six hexadecimal digits; `auto` and anything else give nothing.
    pub(crate) fn parse(hex: &str) -> Option<Self> {
        if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let [_, red, green, blue] = u32::from_str_radix(hex, 16).ok()?.to_be_bytes();
        Some(Self(red, green, blue))
    }

    pub(crate) fn highlight(name: &str) -> Option<Self> {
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

    pub(crate) fn contrast(self, other: Self) -> f64 {
        let (a, b) = (self.luminance(), other.luminance());
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    /// `self` painted over `under` with `alpha` (source-over, in sRGB).
    pub(crate) fn over(self, under: Self, alpha: f64) -> Self {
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
    pub(crate) fn modified(self, name: &str, amount: f64) -> Self {
        match name {
            "tint" => self.relight(|l| l * amount + (1.0 - amount)),
            "shade" | "lumMod" => self.relight(|l| l * amount),
            "lumOff" => self.relight(|l| l + amount),
            _ => self,
        }
    }

    /// `self` with its HSL lightness replaced by `change` of it.
    pub(crate) fn relight(self, change: impl FnOnce(f64) -> f64) -> Self {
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
