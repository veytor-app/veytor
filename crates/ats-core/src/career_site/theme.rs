//! Accessible colors for public career sites.
use super::document::CareerSiteThemeMode;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct CareerSitePalette {
    pub primary: String,
    pub on_primary: String,
    pub adjusted: bool,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct CareerSiteSurface {
    pub surface: String,
    pub body_text: String,
}

#[derive(Clone, Deserialize, Serialize, ToSchema)]
pub struct CareerSiteSurfaces {
    pub light: CareerSiteSurface,
    pub dark: CareerSiteSurface,
}

pub fn surfaces() -> CareerSiteSurfaces {
    let light = CareerSiteSurface {
        surface: "#FFFFFF".into(),
        body_text: "#151B24".into(),
    };
    let dark = CareerSiteSurface {
        surface: light.body_text.clone(),
        body_text: light.surface.clone(),
    };
    CareerSiteSurfaces { light, dark }
}

impl CareerSiteSurfaces {
    pub fn for_mode(self, mode: CareerSiteThemeMode) -> CareerSiteSurface {
        match mode {
            CareerSiteThemeMode::Light => self.light,
            CareerSiteThemeMode::Dark => self.dark,
        }
    }
}

fn parse(brand: &str) -> Option<[u8; 3]> {
    let hex = brand.strip_prefix('#')?;
    if hex.len() != 6 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let [_, r, g, b] = u32::from_str_radix(hex, 16).ok()?.to_be_bytes();
    Some([r, g, b])
}

fn luminance([r, g, b]: [u8; 3]) -> f64 {
    0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
}

fn linear(channel: u8) -> f64 {
    let c = f64::from(channel) / 255.;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn encode(c: f64) -> u8 {
    let c = c.clamp(0., 1.);
    let encoded = if c <= 0.0031308 {
        12.92 * c
    } else {
        1.055 * c.powf(1. / 2.4) - 0.055
    };
    (255. * encoded).round() as u8
}

// In OKLab, changing only L preserves the polar hue and chroma of OKLCH.
// A lightness delta adds the same offset to each cube-root LMS component.
fn shift([r, g, b]: [f64; 3], delta: f64) -> [u8; 3] {
    let l = ((0.4122214708 * r + 0.5363325363 * g + 0.0514459929 * b).cbrt() + delta).powi(3);
    let m = ((0.2119034982 * r + 0.6806995451 * g + 0.1073969566 * b).cbrt() + delta).powi(3);
    let s = ((0.0883024619 * r + 0.2817188376 * g + 0.6299787005 * b).cbrt() + delta).powi(3);
    [
        4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s,
        -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s,
        -0.0041960863 * l - 0.7034186147 * m + 1.7076147010 * s,
    ]
    .map(encode)
}

pub fn resolve(brand: &str, mode: CareerSiteThemeMode) -> Option<CareerSitePalette> {
    let input = parse(brand)?;
    let rgb = input.map(linear);
    let light = mode == CareerSiteThemeMode::Light;
    let surface = surfaces().for_mode(mode).surface;
    let background = luminance(parse(&surface)?);
    for step in 0..=100 {
        let delta = f64::from(step) * if light { -0.01 } else { 0.01 };
        let candidate = if step == 0 { input } else { shift(rgb, delta) };
        let [r, g, b] = candidate;
        let y = luminance(candidate);
        let ratio = (background.max(y) + 0.05) / (background.min(y) + 0.05);
        if ratio >= 4.5 {
            return Some(CareerSitePalette {
                primary: if step == 0 {
                    brand.to_owned()
                } else {
                    format!("#{r:02X}{g:02X}{b:02X}")
                },
                on_primary: surface,
                adjusted: step != 0,
            });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::resolve;
    use crate::career_site::document::CareerSiteThemeMode::{Dark, Light};

    #[test]
    fn respects_the_unrounded_aa_threshold() {
        let pass = resolve("#767676", Light).unwrap();
        assert_eq!(pass.primary, "#767676");
        assert!(!pass.adjusted);
        let fail = resolve("#777777", Light).unwrap();
        assert!(fail.adjusted);
        assert_eq!(fail.on_primary, "#FFFFFF");
        assert!(resolve("#000000", Dark).unwrap().adjusted);
    }

    fn luminance(hex: &str) -> f64 {
        let channel = |i| {
            let n = u8::from_str_radix(&hex[i..i + 2], 16).unwrap();
            let x = f64::from(n) / 255.;
            if n <= 10 {
                x / 12.92
            } else {
                ((x + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * channel(1) + 0.7152 * channel(3) + 0.0722 * channel(5)
    }

    fn check([r, g, b]: [u8; 3]) {
        let brand = format!("#{r:02x}{g:02x}{b:02x}");
        for mode in [Light, Dark] {
            let palette = resolve(&brand, mode).unwrap();
            let surface = super::surfaces().for_mode(mode);
            let contrast = |a: &str, b: &str| {
                let (x, y) = (luminance(a), luminance(b));
                (x.max(y) + 0.05) / (x.min(y) + 0.05)
            };
            assert!(contrast(&surface.body_text, &surface.surface) >= 7.);
            assert!(contrast(&palette.primary, &surface.surface) >= 4.5);
            assert!(contrast(&palette.on_primary, &palette.primary) >= 4.5);
            assert_eq!(palette.adjusted, contrast(&brand, &surface.surface) < 4.5);
            assert_eq!(palette.adjusted, palette.primary != brand);
            let again = resolve(&palette.primary, mode).unwrap();
            assert_eq!(again.primary, palette.primary);
            assert!(!again.adjusted);
        }
    }

    proptest::proptest! {
        #[test]
        fn accessible_and_idempotent(rgb in proptest::arbitrary::any::<[u8;3]>()) {
            check(rgb);
        }
    }

    #[test]
    fn boundary_colors() {
        let channels = [0, 1, 127, 128, 254, 255];
        for r in channels {
            for g in channels {
                for b in channels {
                    check([r, g, b]);
                }
            }
        }
    }
}
