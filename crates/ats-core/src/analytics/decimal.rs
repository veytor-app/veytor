//! The exact two-decimal value of every rate and duration (spec §6.2; ADR 0021 A2).

use std::fmt;
use std::str::FromStr;

use serde::{Serialize, Serializer};
use utoipa::ToSchema;

/// A number of hundredths. No floating point takes part in making or printing one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, ToSchema)]
#[schema(value_type = String, pattern = r"^-?[0-9]+\.[0-9]{2}$")]
pub struct Decimal2(i128);

impl Decimal2 {
    /// `num / den` rounded once to hundredths, half away from zero; `None` when `den` is zero
    /// or negative, or when the ratio is too large to hold.
    pub fn from_ratio(num: i128, den: i128) -> Option<Self> {
        if den <= 0 {
            return None;
        }
        let magnitude = num.checked_abs()?.checked_mul(200)?.checked_add(den)?;
        Some(Self(num.signum() * (magnitude / den.checked_mul(2)?)))
    }
}

impl fmt::Display for Decimal2 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let sign = if self.0 < 0 { "-" } else { "" };
        let hundredths = self.0.unsigned_abs();
        write!(f, "{sign}{}.{:02}", hundredths / 100, hundredths % 100)
    }
}

/// The text is not a two-decimal number.
#[derive(Debug, thiserror::Error)]
#[error("not a two-decimal number")]
pub struct InvalidDecimal;

impl FromStr for Decimal2 {
    type Err = InvalidDecimal;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let (negative, digits) = match text.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, text),
        };
        let (whole, fraction) = digits.split_once('.').ok_or(InvalidDecimal)?;
        let numeric = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
        if !numeric(whole) || !numeric(fraction) || fraction.len() != 2 {
            return Err(InvalidDecimal);
        }
        let hundredths: i128 = format!("{whole}{fraction}")
            .parse()
            .map_err(|_| InvalidDecimal)?;
        Ok(Self(if negative { -hundredths } else { hundredths }))
    }
}

impl Serialize for Decimal2 {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(num: i128, den: i128) -> Option<String> {
        Decimal2::from_ratio(num, den).map(|value| value.to_string())
    }

    #[test]
    fn rounds_once_half_away_from_zero() {
        assert_eq!(text(5, 1000).as_deref(), Some("0.01"));
        assert_eq!(text(-5, 1000).as_deref(), Some("-0.01"));
        assert_eq!(text(4999, 1_000_000).as_deref(), Some("0.00"));
        assert_eq!(text(-4999, 1_000_000).as_deref(), Some("0.00"));
        assert_eq!(text(300, 7).as_deref(), Some("42.86"));
        assert_eq!(text(1, 0), None);
    }

    #[test]
    fn parses_only_two_decimals() {
        assert_eq!("-12.05".parse::<Decimal2>().unwrap().to_string(), "-12.05");
        for text in ["1", "1.5", "1.500", ".50", "1.-5", "+1.00", ""] {
            assert!(text.parse::<Decimal2>().is_err(), "{text}");
        }
    }
}
