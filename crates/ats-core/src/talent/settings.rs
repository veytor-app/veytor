//! The settings of the talent search (ADR 0012 section 10), read once at startup.

use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::rand::{SecureRandom as _, SystemRandom};

use super::audit_budget::DEFAULT_ENTRIES_PER_MINUTE;
use crate::config::{ConfigError, lookup_var, parse_var};
use crate::cursor::{KEY_BYTES, Sealer};

pub const CURSOR_KEY_VARIABLE: &str = "TALENT_SEARCH_CURSOR_KEY";
pub const PREVIOUS_CURSOR_KEY_VARIABLE: &str = "TALENT_SEARCH_CURSOR_KEY_PREVIOUS";
pub const STATEMENT_TIMEOUT_VARIABLE: &str = "TALENT_SEARCH_STATEMENT_TIMEOUT_MS";
pub const AUDIT_ENTRIES_VARIABLE: &str = "TALENT_AI_AUDIT_ENTRIES_PER_MINUTE_PER_ORG";

const DEFAULT_STATEMENT_TIMEOUT_MS: u64 = 5_000;
pub const DEFAULT_STATEMENT_TIMEOUT: Duration = Duration::from_millis(DEFAULT_STATEMENT_TIMEOUT_MS);
/// A quarter of the quota is the 10-second window, which must hold the largest page (50).
const MIN_AUDIT_ENTRIES: u32 = 200;
/// Far under `i32::MAX`, because the counter adds in `int4`.
const MAX_AUDIT_ENTRIES: u32 = 1_000_000;

#[derive(Debug, Clone)]
pub struct SearchSettings {
    /// Seals the page cursors.
    pub sealer: Sealer,
    pub statement_timeout: Duration,
    /// `TALENT_AI_AUDIT_ENTRIES_PER_MINUTE_PER_ORG`.
    pub audit_entries_per_minute: u32,
}

impl SearchSettings {
    /// The defaults with a key of this process alone: no other instance opens its cursors.
    /// For a state that serves no configuration, as in tests.
    pub fn ephemeral() -> Self {
        let mut key = [0; KEY_BYTES];
        SystemRandom::new()
            .fill(&mut key)
            .expect("the system's random source");
        Self {
            sealer: Sealer::new(&key, None),
            statement_timeout: Duration::from_millis(DEFAULT_STATEMENT_TIMEOUT_MS),
            audit_entries_per_minute: DEFAULT_ENTRIES_PER_MINUTE,
        }
    }

    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let current = lookup_var(&lookup, CURSOR_KEY_VARIABLE).ok_or(ConfigError::Missing {
            name: CURSOR_KEY_VARIABLE,
        })?;
        let current = cursor_key(&current, CURSOR_KEY_VARIABLE)?;
        let previous = lookup_var(&lookup, PREVIOUS_CURSOR_KEY_VARIABLE)
            .map(|raw| cursor_key(&raw, PREVIOUS_CURSOR_KEY_VARIABLE))
            .transpose()?;
        let timeout: u64 = parse_var(
            &lookup,
            STATEMENT_TIMEOUT_VARIABLE,
            DEFAULT_STATEMENT_TIMEOUT_MS,
        )?;
        // PostgreSQL reads 0 as no timeout, and takes no more than `int4` milliseconds.
        if timeout == 0 || i32::try_from(timeout).is_err() {
            return Err(ConfigError::Invalid {
                name: STATEMENT_TIMEOUT_VARIABLE,
            });
        }
        let entries = parse_var(&lookup, AUDIT_ENTRIES_VARIABLE, DEFAULT_ENTRIES_PER_MINUTE)?;
        if !(MIN_AUDIT_ENTRIES..=MAX_AUDIT_ENTRIES).contains(&entries) {
            return Err(ConfigError::Invalid {
                name: AUDIT_ENTRIES_VARIABLE,
            });
        }
        Ok(Self {
            sealer: Sealer::new(&current, previous.as_ref()),
            statement_timeout: Duration::from_millis(timeout),
            audit_entries_per_minute: entries,
        })
    }
}

fn cursor_key(raw: &str, name: &'static str) -> Result<[u8; KEY_BYTES], ConfigError> {
    URL_SAFE_NO_PAD
        .decode(raw.trim())
        .ok()
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or(ConfigError::Invalid { name })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(vars: &[(&str, &str)]) -> Result<SearchSettings, ConfigError> {
        SearchSettings::from_lookup(|name| {
            vars.iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned())
        })
    }

    fn key(byte: u8) -> String {
        URL_SAFE_NO_PAD.encode([byte; KEY_BYTES])
    }

    #[test]
    fn the_cursor_key_is_required_and_the_previous_one_only_opens() {
        let (old, new) = (key(1), key(2));
        assert!(matches!(
            read(&[]),
            Err(ConfigError::Missing { name }) if name == CURSOR_KEY_VARIABLE
        ));
        for bad in ["short", "!!"] {
            assert!(read(&[(CURSOR_KEY_VARIABLE, bad)]).is_err());
            assert!(
                read(&[
                    (CURSOR_KEY_VARIABLE, &new),
                    (PREVIOUS_CURSOR_KEY_VARIABLE, bad)
                ])
                .is_err()
            );
        }
        let before = read(&[(CURSOR_KEY_VARIABLE, &old)]).expect("settings");
        let after = read(&[
            (CURSOR_KEY_VARIABLE, &new),
            (PREVIOUS_CURSOR_KEY_VARIABLE, &old),
        ])
        .expect("settings");
        let sealed = before.sealer.seal(b"key", b"search").expect("sealed");
        assert_eq!(after.sealer.open(&sealed, b"search"), Some(b"key".to_vec()));
        let sealed = after.sealer.seal(b"key", b"search").expect("sealed");
        assert_eq!(before.sealer.open(&sealed, b"search"), None);
    }

    #[test]
    fn the_limits_have_defaults_and_bounds() {
        let key = key(1);
        let with = |name: &str, value: &str| read(&[(CURSOR_KEY_VARIABLE, &key), (name, value)]);

        let settings = read(&[(CURSOR_KEY_VARIABLE, &key)]).expect("settings");
        assert_eq!(settings.statement_timeout, Duration::from_secs(5));
        assert_eq!(settings.audit_entries_per_minute, 6_000);

        for (value, accepted) in [
            ("199", false),
            ("200", true),
            ("1000000", true),
            ("1000001", false),
        ] {
            assert_eq!(
                with(AUDIT_ENTRIES_VARIABLE, value).is_ok(),
                accepted,
                "{value}"
            );
        }
        for (value, accepted) in [("0", false), ("1", true), ("2147483648", false)] {
            assert_eq!(
                with(STATEMENT_TIMEOUT_VARIABLE, value).is_ok(),
                accepted,
                "{value}"
            );
        }
    }
}
