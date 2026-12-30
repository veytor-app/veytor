//! Input rules shared by the bootstrap command and, later, the API (spec §5, §7.3).
//!
//! Each function returns the normalized value or an [`Invalid`] reason. A reason is fixed
//! `en-US` text that never contains the submitted value.

use crate::email::Mailbox;

/// Why a value was rejected. Never contains the value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct Invalid(pub &'static str);

impl Invalid {
    /// The stable part of a `validation-failed` code after the field name (spec §4), such as
    /// `too_short` in `password.too_short`, so the frontend can show a translated message.
    pub fn code(self) -> &'static str {
        match self.0 {
            TOO_SHORT => "too_short",
            TOO_LONG => "too_long",
            EQUALS_EMAIL => "equals_email",
            NAME_LENGTH | SLUG_LENGTH => "invalid_length",
            CONTROL_CHARACTERS => "control_characters",
            SLUG_CHARACTERS | SLUG_HYPHEN => "invalid_format",
            _ => "invalid",
        }
    }
}

const TOO_SHORT: &str = "must be at least 12 characters long";
const TOO_LONG: &str = "must be at most 128 characters long";
const EQUALS_EMAIL: &str = "must not be the email address";
const NAME_LENGTH: &str = "must be 1 to 120 characters long";
const CONTROL_CHARACTERS: &str = "must not contain control characters";
const SLUG_LENGTH: &str = "must be 3 to 63 characters long";
const SLUG_CHARACTERS: &str = "may contain only lowercase letters, digits, and hyphens";
const SLUG_HYPHEN: &str = "must not start or end with a hyphen";

pub const MIN_PASSWORD_CHARS: usize = 12;
pub const MAX_PASSWORD_CHARS: usize = 128;
pub const MAX_NAME_CHARS: usize = 120;
pub const MAX_SLUG_CHARS: usize = 63;

/// An organization slug: `[a-z0-9-]`, 3 to 63 characters, not starting or ending with `-`.
/// Never normalized: an uppercase slug is invalid, not lowercased.
pub fn slug(value: &str) -> Result<String, Invalid> {
    let valid_chars = value
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !(3..=MAX_SLUG_CHARS).contains(&value.len()) {
        return Err(Invalid(SLUG_LENGTH));
    }
    if !valid_chars {
        return Err(Invalid(SLUG_CHARACTERS));
    }
    if value.starts_with('-') || value.ends_with('-') {
        return Err(Invalid(SLUG_HYPHEN));
    }
    Ok(value.to_owned())
}

/// Normalizes a slug as typed at sign-in: trimmed and lowercased. Not validated: an invalid
/// slug simply matches no organization.
pub fn normalize_slug(value: &str) -> String {
    value.trim().to_lowercase()
}

/// An organization, business unit, or person name: 1 to 120 characters after trimming, no
/// control characters. Returns it trimmed.
pub fn name(value: &str) -> Result<String, Invalid> {
    let trimmed = value.trim();
    let chars = trimmed.chars().count();
    if chars == 0 || chars > MAX_NAME_CHARS {
        return Err(Invalid(NAME_LENGTH));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(Invalid(CONTROL_CHARACTERS));
    }
    Ok(trimmed.to_owned())
}

/// Trims and lowercases an email address, the form it is stored and compared in.
pub fn normalize_email(value: &str) -> String {
    value.trim().to_lowercase()
}

/// A valid email address. Returns it normalized ([`normalize_email`]).
pub fn email(value: &str) -> Result<String, Invalid> {
    let normalized = normalize_email(value);
    Mailbox::new(&normalized).map_err(|_| Invalid("must be a valid email address"))?;
    Ok(normalized)
}

/// A new password: 12 to 128 Unicode characters, not trimmed, no composition rules, and not
/// equal to the user's (normalized) email.
pub fn new_password(password: &str, normalized_email: &str) -> Result<(), Invalid> {
    let chars = password.chars().count();
    if chars < MIN_PASSWORD_CHARS {
        return Err(Invalid(TOO_SHORT));
    }
    if chars > MAX_PASSWORD_CHARS {
        return Err(Invalid(TOO_LONG));
    }
    if normalize_email(password) == normalized_email {
        return Err(Invalid(EQUALS_EMAIL));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs() {
        for ok in ["acme", "a-b", "x9z", &"a".repeat(63)] {
            assert_eq!(slug(ok).as_deref(), Ok(ok), "{ok}");
        }
        for bad in [
            "ab",
            "-ab",
            "ab-",
            "Acme",
            "ac me",
            "acmé",
            "a_b",
            &"a".repeat(64),
            "",
        ] {
            assert!(slug(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn names_are_trimmed_and_bounded() {
        assert_eq!(name("  Acme Inc. ").as_deref(), Ok("Acme Inc."));
        assert!(name("   ").is_err());
        assert!(name(&"x".repeat(121)).is_err());
        assert!(name(&"é".repeat(120)).is_ok());
        assert!(name("a\nb").is_err());
    }

    #[test]
    fn emails_are_normalized_and_validated() {
        assert_eq!(
            email("  Ana@Example.COM ").as_deref(),
            Ok("ana@example.com")
        );
        for bad in ["", "ana", "@example.com", "ana@", "a na@example.com"] {
            assert!(email(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn passwords_count_unicode_characters_and_are_not_trimmed() {
        assert!(new_password("elevenchars", "a@b.co").is_err());
        assert!(new_password("twelve chars", "a@b.co").is_ok());
        assert!(new_password(&"é".repeat(12), "a@b.co").is_ok());
        assert!(new_password(&"x".repeat(129), "a@b.co").is_err());
        assert!(new_password("  ana@example.com", "ana@example.com").is_err());
        assert!(new_password("Ana@Example.com", "ana@example.com").is_err());
        // Not trimmed: twelve characters including the spaces.
        assert!(new_password("  ten chars ", "a@b.co").is_ok());
    }

    #[test]
    fn every_reason_has_a_stable_code() {
        assert_eq!(
            new_password("short", "a@b.co").unwrap_err().code(),
            "too_short"
        );
        assert_eq!(
            new_password(&"x".repeat(129), "a@b.co").unwrap_err().code(),
            "too_long"
        );
        assert_eq!(
            new_password("ana@example.com", "ana@example.com")
                .unwrap_err()
                .code(),
            "equals_email"
        );
        assert_eq!(name("").unwrap_err().code(), "invalid_length");
        assert_eq!(name("a\nb").unwrap_err().code(), "control_characters");
        assert_eq!(email("nope").unwrap_err().code(), "invalid");
        assert_eq!(slug("ab").unwrap_err().code(), "invalid_length");
        assert_eq!(slug("Acme").unwrap_err().code(), "invalid_format");
        assert_eq!(slug("-acme").unwrap_err().code(), "invalid_format");
    }

    #[test]
    fn reasons_never_echo_the_value() {
        for err in [
            slug("SECRET-VALUE").unwrap_err(),
            name("").unwrap_err(),
            email("SECRET-VALUE").unwrap_err(),
            new_password("SECRET", "a@b.co").unwrap_err(),
        ] {
            assert!(!err.to_string().contains("SECRET"));
        }
    }
}
