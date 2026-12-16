//! Candidate records (consent and privacy spec §5.1, §6.3, §6.4, §7.1): validating a candidate's
//! fields, the effective privacy profile that governs a candidate, the retention date it gives,
//! and the cursor of the candidate list.
//!
//! No country rule lives here: every one comes from [`CountryPackRegistry`] (REL-06).
//!
//! A candidate's name, email, and phone are personal data. The types that carry them redact them
//! in their `Debug` output, so neither a log line nor a panic message can show them (REL-08).

use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jiff::{SignedDuration, Timestamp};
use uuid::Uuid;

use crate::business_units::FieldIssue;
use crate::country_packs::{CountryCode, CountryPackRegistry, NoticeLocale, PrivacyProfile};
use crate::ids::CandidateId;

/// The longest full name, in characters, after trimming.
pub const MAX_FULL_NAME_CHARS: usize = 200;
/// The longest email address, in characters.
pub const MAX_EMAIL_CHARS: usize = 254;

/// A candidate's fields as a request gives them, before validation.
#[derive(Clone, PartialEq, Eq)]
pub struct CandidateDraft {
    pub full_name: String,
    pub email: String,
    pub phone: Option<String>,
    pub country_code: Option<String>,
    /// `en-US` when missing.
    pub locale: Option<String>,
}

impl fmt::Debug for CandidateDraft {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CandidateDraft")
            .field("full_name", &"[REDACTED]")
            .field("email", &"[REDACTED]")
            .field("phone", &self.phone.as_ref().map(|_| "[REDACTED]"))
            .field("country_code", &self.country_code)
            .field("locale", &self.locale)
            .finish()
    }
}

/// A validated candidate, ready to store.
#[derive(Clone, PartialEq, Eq)]
pub struct ValidCandidate {
    /// Trimmed, 1 to 200 characters.
    pub full_name: String,
    /// Trimmed and lowercased.
    pub email: String,
    /// E.164.
    pub phone: Option<String>,
    /// The country of residence.
    pub country: Option<CountryCode>,
    pub locale: NoticeLocale,
}

impl fmt::Debug for ValidCandidate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ValidCandidate")
            .field("full_name", &"[REDACTED]")
            .field("email", &"[REDACTED]")
            .field("phone", &self.phone.as_ref().map(|_| "[REDACTED]"))
            .field("country", &self.country)
            .field("locale", &self.locale)
            .finish()
    }
}

/// Whether `phone` is an E.164 number: `+`, a first digit from 1 to 9, and 2 to 15 digits in
/// all.
pub fn is_e164(phone: &str) -> bool {
    let Some(digits) = phone.strip_prefix('+') else {
        return false;
    };
    (2..=15).contains(&digits.len())
        && digits.bytes().all(|b| b.is_ascii_digit())
        && !digits.starts_with('0')
}

/// The full name trimmed, if it has 1 to 200 characters and no control character.
fn valid_full_name(value: &str) -> Result<String, FieldIssue> {
    let trimmed = value.trim();
    let chars = trimmed.chars().count();
    if !(1..=MAX_FULL_NAME_CHARS).contains(&chars) {
        return Err(FieldIssue {
            pointer: "/full_name",
            code: "full_name.invalid_length",
            message: "Enter 1 to 200 characters.",
        });
    }
    if trimmed.chars().any(char::is_control) {
        return Err(FieldIssue {
            pointer: "/full_name",
            code: "full_name.control_characters",
            message: "Remove control characters.",
        });
    }
    Ok(trimmed.to_owned())
}

/// Validates every field and reports every invalid one. Issues never carry a submitted value.
pub fn validate(draft: CandidateDraft) -> Result<ValidCandidate, Vec<FieldIssue>> {
    let mut issues = Vec::new();
    let full_name = valid_full_name(&draft.full_name).map_err(|issue| issues.push(issue));
    let email = crate::auth::validate::email(&draft.email)
        .ok()
        .filter(|email| email.chars().count() <= MAX_EMAIL_CHARS);
    if email.is_none() {
        issues.push(FieldIssue {
            pointer: "/email",
            code: "email.invalid",
            message: "Enter a valid email address.",
        });
    }
    let phone = draft.phone.map(|phone| phone.trim().to_owned());
    if phone.as_deref().is_some_and(|phone| !is_e164(phone)) {
        issues.push(FieldIssue {
            pointer: "/phone",
            code: "phone.invalid_format",
            message: "Enter the number in E.164 format, such as +14155550123.",
        });
    }
    let country = match draft.country_code.as_deref() {
        None => Ok(None),
        Some(code) => CountryCode::parse(code).map(Some).ok_or(()),
    };
    if country.is_err() {
        issues.push(FieldIssue {
            pointer: "/country_code",
            code: "country_code.unknown",
            message: "Choose an officially assigned ISO 3166-1 alpha-2 country code.",
        });
    }
    let locale = match draft.locale.as_deref() {
        None => Some(NoticeLocale::EnUs),
        Some(tag) => NoticeLocale::parse(tag),
    };
    if locale.is_none() {
        issues.push(FieldIssue {
            pointer: "/locale",
            code: "locale.unsupported",
            message: "Choose en-US or pt-BR.",
        });
    }
    match (full_name, email, country, locale) {
        (Ok(full_name), Some(email), Ok(country), Some(locale)) if issues.is_empty() => {
            Ok(ValidCandidate {
                full_name,
                email,
                phone,
                country,
                locale,
            })
        }
        _ => Err(issues),
    }
}

/// The privacy profile that governs a candidate of a unit in `unit_country` who lives in
/// `candidate_country` (spec §6.3): the unit's profile, combined with the profile of the
/// candidate's country when that country belongs to a different pack.
pub fn effective_profile(
    unit_country: CountryCode,
    candidate_country: Option<CountryCode>,
) -> PrivacyProfile {
    let unit = CountryPackRegistry::privacy_profile(unit_country);
    match candidate_country.map(CountryPackRegistry::privacy_profile) {
        Some(candidate) if candidate.pack != unit.pack => {
            PrivacyProfile::combine(&unit, &candidate)
        }
        _ => unit,
    }
}

/// The days a candidate's data is kept after their last activity under `profile` (spec §6.4):
/// the unit's own `unit_days`, or the profile's retention default, clamped into the profile's
/// bounds, or the legal hold when that is longer.
pub fn retention_days(profile: &PrivacyProfile, unit_days: Option<u32>) -> u32 {
    let rule = profile.retention;
    unit_days
        .unwrap_or(rule.default_days())
        .clamp(rule.min_days(), rule.max_days().max(rule.min_days()))
        .max(profile.legal_hold_days)
}

/// The retention days of [`retention_days`] for a candidate of a unit in `unit_country` with the
/// unit's own setting `unit_days`, by the candidate's country of residence: the shape
/// `repo::candidates::recompute_retention` takes.
pub fn retention_days_for(
    unit_country: CountryCode,
    unit_days: Option<u32>,
) -> impl Fn(Option<CountryCode>) -> u32 {
    move |country| retention_days(&effective_profile(unit_country, country), unit_days)
}

/// `last_activity_at` plus `days` whole days of 24 hours. Saturates at the latest timestamp.
pub fn retention_until(last_activity_at: Timestamp, days: u32) -> Timestamp {
    last_activity_at
        .checked_add(SignedDuration::from_hours(i64::from(days) * 24))
        .unwrap_or(Timestamp::MAX)
}

/// The position after which the next page of a unit's candidate list starts. The list runs from
/// the newest candidate to the oldest, by creation time and then ID.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListCursor {
    pub created_at: Timestamp,
    pub id: CandidateId,
}

impl ListCursor {
    /// The opaque text a client passes back: URL-safe Base64 of the position.
    pub fn encode(self) -> String {
        URL_SAFE_NO_PAD.encode(format!(
            "{}:{}",
            self.created_at.as_microsecond(),
            self.id.as_uuid()
        ))
    }

    /// The cursor `text` names, or `None` when it is not one [`ListCursor::encode`] wrote.
    pub fn decode(text: &str) -> Option<Self> {
        let bytes = URL_SAFE_NO_PAD.decode(text).ok()?;
        let text = std::str::from_utf8(&bytes).ok()?;
        let (micros, id) = text.split_once(':')?;
        let created_at = Timestamp::from_microsecond(micros.parse().ok()?).ok()?;
        let id = Uuid::try_parse(id).ok()?;
        Some(Self {
            created_at,
            id: CandidateId::from_uuid(id),
        })
    }
}

#[cfg(test)]
mod tests;
