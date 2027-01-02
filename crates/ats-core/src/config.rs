//! Typed settings parsed once at startup from environment variables.
//!
//! Errors name the variable but never print its value, so a misconfigured secret cannot leak
//! into a log or a terminal.

use std::str::FromStr;
use std::time::Duration;

use sqlx::postgres::PgConnectOptions;

use crate::secret::Secret;

/// A missing or invalid configuration variable.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConfigError {
    #[error("{name} is not set")]
    Missing { name: &'static str },
    #[error("{name} has an invalid value")]
    Invalid { name: &'static str },
    #[error(
        "{name} is set, and this version does not support serving the protected queue layout: \
         remove VEYTOR_QUEUE_INSTALLATION_ID, VEYTOR_QUEUE_PRODUCER_GENERATION and \
         VEYTOR_QUEUE_PRODUCER_KEY"
    )]
    ProtectedLayoutSetting { name: &'static str },
    #[error(
        "the database has the queue_runtime schema, and this version does not support serving \
         the protected queue layout: use one or two database roles"
    )]
    ProtectedLayoutDatabase,
}

/// Reads a variable from the process environment.
pub fn env_lookup(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// The product's own variables carry this prefix.
const VARIABLE_PREFIX: &str = "VEYTOR_";

/// The prefix the product's variables had before the rename to Veytor (ADR 0019). A deployment
/// that still sets only the old name keeps working until every setter has moved to `VEYTOR_*`.
const LEGACY_VARIABLE_PREFIX: &str = "TALVORO_";

/// Returns the variable's value, treating an empty value as unset. For a `VEYTOR_*` variable that
/// is unset, the same variable under the legacy `TALVORO_*` name is read instead; errors still
/// name the `VEYTOR_*` variable.
pub fn lookup_var(lookup: &impl Fn(&str) -> Option<String>, name: &'static str) -> Option<String> {
    let read = |name: &str| lookup(name).filter(|value| !value.trim().is_empty());
    read(name).or_else(|| {
        name.strip_prefix(VARIABLE_PREFIX)
            .and_then(|rest| read(&format!("{LEGACY_VARIABLE_PREFIX}{rest}")))
    })
}

/// Returns the variable's value or [`ConfigError::Missing`].
pub fn require_var(
    lookup: &impl Fn(&str) -> Option<String>,
    name: &'static str,
) -> Result<String, ConfigError> {
    lookup_var(lookup, name).ok_or(ConfigError::Missing { name })
}

/// Parses an optional variable, falling back to `default` when it is unset.
pub fn parse_var<T: FromStr>(
    lookup: &impl Fn(&str) -> Option<String>,
    name: &'static str,
    default: T,
) -> Result<T, ConfigError> {
    match lookup_var(lookup, name) {
        None => Ok(default),
        Some(raw) => raw
            .trim()
            .parse()
            .map_err(|_| ConfigError::Invalid { name }),
    }
}

/// Parses a service base URL (`LLM_BASE_URL`, `RESEND_BASE_URL`, …): an absolute `http` or
/// `https` URL without credentials, a query, or a fragment, because callers append their paths
/// to it. Returns it without a trailing slash.
pub fn parse_base_url(raw: &str, name: &'static str) -> Result<String, ConfigError> {
    let url = reqwest::Url::parse(raw).map_err(|_| ConfigError::Invalid { name })?;
    let valid = matches!(url.scheme(), "http" | "https")
        && url.has_host()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none();
    if valid {
        Ok(raw.trim_end_matches('/').to_owned())
    } else {
        Err(ConfigError::Invalid { name })
    }
}

/// Parses a web origin such as `PUBLIC_ORIGIN`: an `http` or `https` URL with a host, an
/// optional port, and nothing else (no credentials, path, query, or fragment). Returns its
/// serialized form (`https://ats.example.com`, `http://127.0.0.1:3101`), the form browsers send in
/// the `Origin` header.
pub fn parse_origin(raw: &str, name: &'static str) -> Result<String, ConfigError> {
    let url = reqwest::Url::parse(raw.trim()).map_err(|_| ConfigError::Invalid { name })?;
    let valid = matches!(url.scheme(), "http" | "https")
        && url.has_host()
        && url.username().is_empty()
        && url.password().is_none()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none();
    if valid {
        Ok(url.origin().ascii_serialization())
    } else {
        Err(ConfigError::Invalid { name })
    }
}

/// Settings for the PostgreSQL connection pool.
#[derive(Debug, Clone)]
pub struct DatabaseSettings {
    /// Parsed from `DATABASE_URL`. Redacted because it holds the password.
    pub connect_options: Secret<PgConnectOptions>,
    /// `VEYTOR_DB_MAX_CONNECTIONS`, default 10.
    pub max_connections: u32,
    /// `VEYTOR_DB_ACQUIRE_TIMEOUT_SECS`, default 5 s.
    pub acquire_timeout: Duration,
    /// `VEYTOR_DB_LOCK_TIMEOUT_MS`, default 2 s: how long a guarded write (an API key's
    /// creation or revocation) waits for each lock before it rolls back and answers a retryable
    /// `503` (ADR 0007 §1).
    pub lock_timeout: Duration,
    /// `ANALYTICS_STATEMENT_TIMEOUT_MS`, default 5 s, accepted 1 to 30 s: the ceiling on each
    /// statement of an analytics request (ADR 0021 A1).
    pub analytics_statement_timeout: Duration,
}

impl DatabaseSettings {
    pub const DEFAULT_MAX_CONNECTIONS: u32 = 10;
    pub const DEFAULT_ACQUIRE_TIMEOUT: Duration = Duration::from_secs(5);
    pub const DEFAULT_LOCK_TIMEOUT: Duration = Duration::from_secs(2);
    pub const DEFAULT_ANALYTICS_STATEMENT_TIMEOUT: Duration = Duration::from_secs(5);

    /// Settings with the default pool size and acquire timeout.
    pub fn new(connect_options: PgConnectOptions) -> Self {
        Self {
            connect_options: Secret::new(connect_options),
            max_connections: Self::DEFAULT_MAX_CONNECTIONS,
            acquire_timeout: Self::DEFAULT_ACQUIRE_TIMEOUT,
            lock_timeout: Self::DEFAULT_LOCK_TIMEOUT,
            analytics_statement_timeout: Self::DEFAULT_ANALYTICS_STATEMENT_TIMEOUT,
        }
    }

    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(env_lookup)
    }

    /// Parses the settings from any variable source (the environment, or a map in tests).
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        const URL: &str = "DATABASE_URL";
        let url = require_var(&lookup, URL)?;
        let url = url.trim();
        if !(url.starts_with("postgres://") || url.starts_with("postgresql://")) {
            return Err(ConfigError::Invalid { name: URL });
        }
        let connect_options =
            PgConnectOptions::from_str(url).map_err(|_| ConfigError::Invalid { name: URL })?;

        let max_connections = parse_var(
            &lookup,
            "VEYTOR_DB_MAX_CONNECTIONS",
            Self::DEFAULT_MAX_CONNECTIONS,
        )?;
        if max_connections == 0 {
            return Err(ConfigError::Invalid {
                name: "VEYTOR_DB_MAX_CONNECTIONS",
            });
        }
        let acquire_secs = parse_var(
            &lookup,
            "VEYTOR_DB_ACQUIRE_TIMEOUT_SECS",
            Self::DEFAULT_ACQUIRE_TIMEOUT.as_secs(),
        )?;
        if acquire_secs == 0 {
            return Err(ConfigError::Invalid {
                name: "VEYTOR_DB_ACQUIRE_TIMEOUT_SECS",
            });
        }

        let lock_timeout_ms = parse_var(
            &lookup,
            "VEYTOR_DB_LOCK_TIMEOUT_MS",
            Self::DEFAULT_LOCK_TIMEOUT.as_millis() as u64,
        )?;
        if !(1..=i32::MAX as u64).contains(&lock_timeout_ms) {
            return Err(ConfigError::Invalid {
                name: "VEYTOR_DB_LOCK_TIMEOUT_MS",
            });
        }

        let analytics_ms = parse_var(
            &lookup,
            "ANALYTICS_STATEMENT_TIMEOUT_MS",
            Self::DEFAULT_ANALYTICS_STATEMENT_TIMEOUT.as_millis() as u64,
        )?;
        if !(1_000..=30_000).contains(&analytics_ms) {
            return Err(ConfigError::Invalid {
                name: "ANALYTICS_STATEMENT_TIMEOUT_MS",
            });
        }

        Ok(Self {
            connect_options: Secret::new(connect_options),
            max_connections,
            acquire_timeout: Duration::from_secs(acquire_secs),
            lock_timeout: Duration::from_millis(lock_timeout_ms),
            analytics_statement_timeout: Duration::from_millis(analytics_ms),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_analytics_statement_timeout_is_one_to_thirty_seconds() {
        let parse = |value: &'static str| {
            DatabaseSettings::from_lookup(move |name| match name {
                "DATABASE_URL" => Some("postgres://localhost/ats".to_owned()),
                "ANALYTICS_STATEMENT_TIMEOUT_MS" => Some(value.to_owned()),
                _ => None,
            })
            .map(|settings| settings.analytics_statement_timeout.as_millis())
        };
        assert_eq!(parse("1000").unwrap(), 1_000);
        assert_eq!(parse("30000").unwrap(), 30_000);
        assert!(parse("999").is_err());
        assert!(parse("30001").is_err());
    }

    #[test]
    fn a_legacy_talvoro_variable_is_read_when_the_veytor_one_is_unset() {
        let settings = |vars: &'static [(&'static str, &'static str)]| {
            DatabaseSettings::from_lookup(move |name| {
                if name == "DATABASE_URL" {
                    return Some("postgres://localhost/test".to_owned());
                }
                vars.iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| (*value).to_owned())
            })
            .unwrap()
        };
        assert_eq!(
            settings(&[("TALVORO_DB_MAX_CONNECTIONS", "7")]).max_connections,
            7
        );
        assert_eq!(
            settings(&[
                ("VEYTOR_DB_MAX_CONNECTIONS", "3"),
                ("TALVORO_DB_MAX_CONNECTIONS", "7"),
            ])
            .max_connections,
            3
        );
        assert_eq!(
            settings(&[
                ("VEYTOR_DB_MAX_CONNECTIONS", " "),
                ("TALVORO_DB_MAX_CONNECTIONS", "7"),
            ])
            .max_connections,
            7
        );
    }

    #[test]
    fn an_invalid_legacy_value_is_reported_under_the_veytor_name() {
        let result = DatabaseSettings::from_lookup(|name| match name {
            "DATABASE_URL" => Some("postgres://localhost/test".to_owned()),
            "TALVORO_DB_MAX_CONNECTIONS" => Some("many".to_owned()),
            _ => None,
        });
        assert!(matches!(
            result,
            Err(ConfigError::Invalid {
                name: "VEYTOR_DB_MAX_CONNECTIONS"
            })
        ));
    }

    #[test]
    fn lock_timeout_fits_the_postgres_millisecond_setting() {
        let settings = |value: &str| {
            DatabaseSettings::from_lookup(|name| match name {
                "DATABASE_URL" => Some("postgres://localhost/test".to_owned()),
                "VEYTOR_DB_LOCK_TIMEOUT_MS" => Some(value.to_owned()),
                _ => None,
            })
        };
        assert_eq!(
            settings("2147483647").unwrap().lock_timeout.as_millis(),
            2147483647
        );
        for invalid in ["0", "-1", "2147483648"] {
            assert!(matches!(
                settings(invalid),
                Err(ConfigError::Invalid {
                    name: "VEYTOR_DB_LOCK_TIMEOUT_MS"
                })
            ));
        }
    }

    #[test]
    fn origins_are_serialized_like_browsers_send_them() {
        for (raw, origin) in [
            ("https://ats.example.com", "https://ats.example.com"),
            ("https://ATS.example.com/", "https://ats.example.com"),
            ("https://ats.example.com:443", "https://ats.example.com"),
            ("http://127.0.0.1:3101", "http://127.0.0.1:3101"),
        ] {
            assert_eq!(
                parse_origin(raw, "PUBLIC_ORIGIN").as_deref(),
                Ok(origin),
                "{raw}"
            );
        }
        for raw in [
            "ats.example.com",
            "ftp://ats.example.com",
            "https://ats.example.com/app",
            "https://user:pw@ats.example.com",
            "https://ats.example.com/?a=1",
            "https://ats.example.com/#x",
        ] {
            assert!(parse_origin(raw, "PUBLIC_ORIGIN").is_err(), "{raw}");
        }
    }
}
