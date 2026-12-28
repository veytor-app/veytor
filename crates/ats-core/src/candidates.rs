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
use crate::ids::{CandidateId, OrganizationId};

pub mod identity;
pub mod preferences;
pub mod write;

/// What a write does to a candidate's last activity, and with it to the retention date
/// (ADR 0024 A2). It never changes the time of the write itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Activity {
    /// The write is the activity: every request of a person.
    Now,
    /// The activity happened at this time, such as the date of an imported row.
    At(Timestamp),
    /// `last_activity_at` and `retention_until` stay as they are.
    Keep,
}

/// The longest full name, in characters, after trimming.
pub const MAX_FULL_NAME_CHARS: usize = 200;
/// The longest email address, in characters.
pub const MAX_EMAIL_CHARS: usize = 254;

/// A tax ID as a request gives it, or as the candidate already holds it.
#[derive(Clone, PartialEq, Eq)]
pub enum TaxIdInput {
    /// A new value to validate with the Country Pack: its kind (such as `cpf`) and the number.
    Value { kind: String, value: String },
    /// The stored kind and digest, kept as they are: the value itself is never stored, so an
    /// update that does not name the tax ID cannot read it back.
    Stored(StoredTaxId),
}

impl fmt::Debug for TaxIdInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Value { kind, .. } => f
                .debug_struct("TaxIdInput::Value")
                .field("kind", kind)
                .field("value", &"[REDACTED]")
                .finish(),
            Self::Stored(stored) => stored.fmt(f),
        }
    }
}

/// The tax ID a candidate holds: the pack's kind and the keyed digest of the normalized value
/// (ADR 0010 section 2). Never the value.
#[derive(Clone, PartialEq, Eq)]
pub struct StoredTaxId {
    pub kind: String,
    pub digest: identity::Digest,
}

impl fmt::Debug for StoredTaxId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredTaxId")
            .field("kind", &self.kind)
            .field("digest", &"[REDACTED]")
            .finish()
    }
}

/// A candidate's fields as a request gives them, before validation.
#[derive(Clone, PartialEq, Eq)]
pub struct CandidateDraft {
    pub full_name: String,
    /// Optional: a candidate has at least one of the four identity keys (ADR 0010 section 1).
    pub email: Option<String>,
    pub phone: Option<String>,
    /// The country a national `phone` is read in (ADR 0010 section 2); else the candidate's
    /// `country_code`, else the unit's country.
    pub phone_country_code: Option<String>,
    pub tax_id: Option<TaxIdInput>,
    pub linkedin_url: Option<String>,
    /// Read in the pack of the country of residence, else of the unit's country.
    pub postal_code: Option<String>,
    pub country_code: Option<String>,
    /// `en-US` when missing.
    pub locale: Option<String>,
}

impl fmt::Debug for CandidateDraft {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted = |value: &Option<String>| value.as_ref().map(|_| "[REDACTED]");
        f.debug_struct("CandidateDraft")
            .field("full_name", &"[REDACTED]")
            .field("email", &redacted(&self.email))
            .field("phone", &redacted(&self.phone))
            .field("phone_country_code", &self.phone_country_code)
            .field("tax_id", &self.tax_id)
            .field("linkedin_url", &redacted(&self.linkedin_url))
            .field("postal_code", &redacted(&self.postal_code))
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
    pub email: Option<String>,
    /// E.164.
    pub phone: Option<String>,
    pub tax_id: Option<StoredTaxId>,
    /// The canonical form `https://www.linkedin.com/in/<slug>`.
    pub linkedin_url: Option<String>,
    /// Normalized by the pack of the country of residence, else of the unit's country.
    pub postal_code: Option<String>,
    /// The country of residence.
    pub country: Option<CountryCode>,
    pub locale: NoticeLocale,
}

impl ValidCandidate {
    /// Whether the candidate holds at least one identity key (ADR 0010 section 1).
    pub fn has_key(&self) -> bool {
        self.email.is_some()
            || self.phone.is_some()
            || self.tax_id.is_some()
            || self.linkedin_url.is_some()
    }
}

impl fmt::Debug for ValidCandidate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted = |value: &Option<String>| value.as_ref().map(|_| "[REDACTED]");
        f.debug_struct("ValidCandidate")
            .field("full_name", &"[REDACTED]")
            .field("email", &redacted(&self.email))
            .field("phone", &redacted(&self.phone))
            .field("tax_id", &self.tax_id)
            .field("linkedin_url", &redacted(&self.linkedin_url))
            .field("postal_code", &redacted(&self.postal_code))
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
pub(crate) fn valid_full_name(value: &str) -> Result<String, FieldIssue> {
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

/// What validation needs besides the draft: the unit's country (the last place a national phone
/// number or a tax ID is read in), and the keys that make the tax ID's digest.
#[derive(Debug, Clone, Copy)]
pub struct ValidationContext<'a> {
    pub organization: OrganizationId,
    pub unit_country: CountryCode,
    pub keys: &'a identity::DigestKeys,
}

/// The stored form of a candidate's postal code in `country`'s pack.
pub fn normalize_postal_code(country: CountryCode, input: &str) -> Result<String, FieldIssue> {
    CountryPackRegistry::normalize_postal_code(country, input).ok_or(FieldIssue {
        pointer: "/postal_code",
        code: "postal_code.invalid",
        message: "Enter a postal code of the candidate's country.",
    })
}

fn tax_id_issue(code: &'static str) -> FieldIssue {
    FieldIssue {
        pointer: "/tax_id",
        code,
        message: match code {
            "tax_id.unsupported_kind" => "This kind of tax ID is not used for people here.",
            "tax_id.invalid_checksum" => "The tax ID check digits do not match.",
            "tax_id.invalid_value" => "The tax ID is not a value that is assigned.",
            _ => "Enter the tax ID in the format of its kind.",
        },
    }
}

/// Validates every field and reports every invalid one. Issues never carry a submitted value.
/// A candidate with no identity key is `candidate.identity_required`.
pub fn validate(
    draft: CandidateDraft,
    context: &ValidationContext<'_>,
) -> Result<ValidCandidate, Vec<FieldIssue>> {
    let mut issues = Vec::new();
    let full_name = valid_full_name(&draft.full_name).map_err(|issue| issues.push(issue));
    let email = draft.email.as_deref().map(|email| {
        identity::normalize_email(email).or_else(|| {
            issues.push(FieldIssue {
                pointer: "/email",
                code: "email.invalid",
                message: "Enter a valid email address.",
            });
            None
        })
    });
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
    let phone_country = match draft.phone_country_code.as_deref() {
        None => Ok(None),
        Some(code) => CountryCode::parse(code).map(Some).ok_or(()),
    };
    if phone_country.is_err() {
        issues.push(FieldIssue {
            pointer: "/phone_country_code",
            code: "phone_country_code.unknown",
            message: "Choose an officially assigned ISO 3166-1 alpha-2 country code.",
        });
    }
    let residence = country.ok().flatten();
    let phone_default = phone_country
        .ok()
        .flatten()
        .or(residence)
        .unwrap_or(context.unit_country);
    let phone = draft.phone.as_deref().map(|phone| {
        identity::normalize_phone(phone, Some(phone_default))
            .map_err(|err| {
                issues.push(match err {
                    identity::PhoneError::Invalid => FieldIssue {
                        pointer: "/phone",
                        code: "phone.invalid_format",
                        message: "Enter a phone number, such as +14155550123.",
                    },
                    identity::PhoneError::CountryRequired => FieldIssue {
                        pointer: "/phone",
                        code: "phone.country_required",
                        message: "Enter the number with its country code, such as +14155550123, or choose its country.",
                    },
                });
            })
            .ok()
    });
    let linkedin_url = draft.linkedin_url.as_deref().map(|url| {
        identity::normalize_linkedin_url(url)
            .map_err(|_| {
                issues.push(FieldIssue {
                    pointer: "/linkedin_url",
                    code: "linkedin_url.invalid",
                    message: "Enter a LinkedIn profile URL, such as https://www.linkedin.com/in/name.",
                });
            })
            .ok()
    });
    let postal_code = draft.postal_code.as_deref().map(|code| {
        normalize_postal_code(residence.unwrap_or(context.unit_country), code)
            .map_err(|issue| issues.push(issue))
            .ok()
    });
    let tax_id = draft.tax_id.map(|input| match input {
        TaxIdInput::Stored(stored) => Some(stored),
        TaxIdInput::Value { kind, value } => {
            let country = residence.unwrap_or(context.unit_country);
            identity::normalize_person_tax_id(country, &kind, &value)
                .map(|valid| StoredTaxId {
                    digest: context.keys.tax_id_digest(
                        context.organization,
                        valid.kind().as_str(),
                        valid.normalized(),
                    ),
                    kind: valid.kind().as_str().to_owned(),
                })
                .map_err(|err| issues.push(tax_id_issue(err.code())))
                .ok()
        }
    });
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
    let candidate = match (full_name, country, locale) {
        (Ok(full_name), Ok(country), Some(locale)) if issues.is_empty() => Some(ValidCandidate {
            full_name,
            email: email.flatten(),
            phone: phone.flatten(),
            tax_id: tax_id.flatten(),
            linkedin_url: linkedin_url.flatten(),
            postal_code: postal_code.flatten(),
            country,
            locale,
        }),
        _ => None,
    };
    match candidate {
        Some(candidate) if candidate.has_key() => Ok(candidate),
        Some(_) => Err(vec![FieldIssue {
            pointer: "",
            code: "candidate.identity_required",
            message: "Give at least one of email, phone, tax ID, or LinkedIn profile URL.",
        }]),
        None => Err(issues),
    }
}

/// The privacy profile that governs a candidate of a unit in `unit_country` who lives in
/// `candidate_country` (spec §6.3): the unit's profile, combined with the profile of the
/// candidate's country when that country belongs to a different pack.
pub fn effective_profile(
    unit_country: CountryCode,
    candidate_country: Option<CountryCode>,
) -> PrivacyProfile {
    effective_profile_with(
        unit_country,
        candidate_country,
        CountryPackRegistry::privacy_profile,
    )
}

pub(crate) fn effective_profile_with(
    unit_country: CountryCode,
    candidate_country: Option<CountryCode>,
    profile: fn(CountryCode) -> PrivacyProfile,
) -> PrivacyProfile {
    let unit = profile(unit_country);
    match candidate_country.map(profile) {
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
