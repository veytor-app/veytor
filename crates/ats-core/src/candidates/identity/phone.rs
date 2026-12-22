//! The phone normalizer (ADR 0010 section 2, decision A4: in-repo, no new dependency).

use crate::country_packs::{CountryCode, CountryPackRegistry};

/// Why a phone number was refused. Never carries the input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PhoneError {
    /// Not a phone number: a character that is no digit, or a length outside E.164.
    #[error("the phone number is not valid")]
    Invalid,
    /// A national number, and no country to read it in (or a country with no calling code in its
    /// pack): `422 phone.country_required`.
    #[error("the phone number needs a country")]
    CountryRequired,
}

impl PhoneError {
    pub fn code(self) -> &'static str {
        match self {
            Self::Invalid => "phone.invalid_format",
            Self::CountryRequired => "phone.country_required",
        }
    }
}

/// The E.164 form of `input` (`+`, then 2 to 15 digits, no leading zero).
///
/// Spaces, dots, dashes and parentheses are removed and a leading `00` becomes `+`. A number with
/// no international prefix drops the national trunk prefix and takes the calling code of
/// `default_country`; with no country, or one whose pack has no calling code, it is
/// [`PhoneError::CountryRequired`]. The shape is checked, not whether the number is assigned:
/// proof of control says that.
pub fn normalize_phone(
    input: &str,
    default_country: Option<CountryCode>,
) -> Result<String, PhoneError> {
    let compact: String = input
        .chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '.' | '-' | '(' | ')'))
        .collect();
    let (international, digits) = if let Some(rest) = compact.strip_prefix('+') {
        (true, rest.to_owned())
    } else if let Some(rest) = compact.strip_prefix("00") {
        (true, rest.to_owned())
    } else {
        (false, compact)
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(PhoneError::Invalid);
    }
    let full = if international {
        digits
    } else {
        let plan = default_country
            .and_then(CountryPackRegistry::phone_plan)
            .ok_or(PhoneError::CountryRequired)?;
        let national = digits
            .strip_prefix(plan.trunk_prefix)
            .filter(|rest| !rest.is_empty())
            .unwrap_or(&digits);
        format!("{}{national}", plan.calling_code)
    };
    if !(2..=15).contains(&full.len()) || full.starts_with('0') {
        return Err(PhoneError::Invalid);
    }
    Ok(format!("+{full}"))
}
