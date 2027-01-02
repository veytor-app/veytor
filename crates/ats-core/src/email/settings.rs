//! Email configuration, parsed once at startup through the typed-config path.
//!
//! | Variable | Meaning |
//! | :--- | :--- |
//! | `EMAIL_BACKEND` | `smtp` or `resend`. Unset: email is not configured. |
//! | `EMAIL_FROM` | Required with a backend: `local@domain` or `Name <local@domain>`. |
//! | `SMTP_HOST` | Required for `smtp`. |
//! | `SMTP_TLS` | `none` (loopback hosts only), `starttls` (default), or `tls`. |
//! | `SMTP_PORT` | Default 25, 587, or 465 by `SMTP_TLS`. |
//! | `SMTP_USERNAME`, `SMTP_PASSWORD` | Optional, both or neither. |
//! | `SMTP_TIMEOUT_SECS` | Default 30. |
//! | `RESEND_API_KEY` | Required for `resend`. |
//! | `RESEND_BASE_URL` | Default `https://api.resend.com`. |
//! | `RESEND_TIMEOUT_SECS` | Default 30. |
//!
//! Errors name the variable, never its value.

use std::sync::Arc;
use std::time::Duration;

use crate::config::{ConfigError, env_lookup, lookup_var, parse_base_url, parse_var, require_var};
use crate::email::smtp::is_loopback_host;
use crate::email::{
    EmailError, EmailSender, Mailbox, ResendSender, ResendSettings, SmtpCredentials, SmtpSender,
    SmtpSettings, SmtpTls,
};
use crate::secret::Secret;

/// The configured sender address and backend.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmailSettings {
    /// `EMAIL_FROM`. Callers never choose the sender.
    pub from: Mailbox,
    pub backend: EmailBackend,
}

/// `EMAIL_BACKEND` and its variables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EmailBackend {
    Smtp(SmtpSettings),
    Resend(ResendSettings),
}

const DEFAULT_TIMEOUT_SECS: u64 = 30;

impl EmailSettings {
    pub fn from_env() -> Result<Option<Self>, ConfigError> {
        Self::from_lookup(env_lookup)
    }

    /// `Ok(None)` when `EMAIL_BACKEND` is unset. An unknown backend, a missing required
    /// variable, or an invalid value is an error that names the variable.
    pub fn from_lookup(
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<Option<Self>, ConfigError> {
        const BACKEND: &str = "EMAIL_BACKEND";
        const FROM: &str = "EMAIL_FROM";
        let Some(backend) = lookup_var(&lookup, BACKEND) else {
            return Ok(None);
        };
        let backend = match backend.trim() {
            "smtp" => EmailBackend::Smtp(smtp_settings(&lookup)?),
            "resend" => EmailBackend::Resend(resend_settings(&lookup)?),
            _ => return Err(ConfigError::Invalid { name: BACKEND }),
        };
        let from = Mailbox::parse_from(&require_var(&lookup, FROM)?)
            .map_err(|_| ConfigError::Invalid { name: FROM })?;
        Ok(Some(Self { from, backend }))
    }

    /// Builds the configured sender. Opens no connection.
    pub fn sender(&self) -> Result<Arc<dyn EmailSender>, EmailError> {
        Ok(match &self.backend {
            EmailBackend::Smtp(smtp) => Arc::new(SmtpSender::new(smtp, self.from.clone())?),
            EmailBackend::Resend(resend) => Arc::new(ResendSender::new(resend, self.from.clone())?),
        })
    }
}

fn timeout(
    lookup: &impl Fn(&str) -> Option<String>,
    name: &'static str,
) -> Result<Duration, ConfigError> {
    let secs = parse_var(lookup, name, DEFAULT_TIMEOUT_SECS)?;
    if secs == 0 {
        return Err(ConfigError::Invalid { name });
    }
    Ok(Duration::from_secs(secs))
}

fn smtp_settings(lookup: &impl Fn(&str) -> Option<String>) -> Result<SmtpSettings, ConfigError> {
    const HOST: &str = "SMTP_HOST";
    const TLS: &str = "SMTP_TLS";
    const PORT: &str = "SMTP_PORT";
    const USERNAME: &str = "SMTP_USERNAME";
    const PASSWORD: &str = "SMTP_PASSWORD";

    let host = require_var(lookup, HOST)?.trim().to_owned();
    let valid_host = host.len() <= 253
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']'));
    if !valid_host {
        return Err(ConfigError::Invalid { name: HOST });
    }
    let tls = match lookup_var(lookup, TLS).as_deref().map(str::trim) {
        None | Some("starttls") => SmtpTls::StartTls,
        Some("tls") => SmtpTls::Tls,
        Some("none") if is_loopback_host(&host) => SmtpTls::None,
        Some(_) => return Err(ConfigError::Invalid { name: TLS }),
    };
    let port = parse_var(lookup, PORT, tls.default_port())?;
    if port == 0 {
        return Err(ConfigError::Invalid { name: PORT });
    }
    let credentials = match (lookup_var(lookup, USERNAME), lookup_var(lookup, PASSWORD)) {
        (None, None) => None,
        (Some(_), None) => return Err(ConfigError::Missing { name: PASSWORD }),
        (None, Some(_)) => return Err(ConfigError::Missing { name: USERNAME }),
        (Some(username), Some(password)) => Some(SmtpCredentials {
            username: username.trim().to_owned(),
            password: Secret::new(password),
        }),
    };
    Ok(SmtpSettings {
        host,
        port,
        tls,
        credentials,
        timeout: timeout(lookup, "SMTP_TIMEOUT_SECS")?,
    })
}

fn resend_settings(
    lookup: &impl Fn(&str) -> Option<String>,
) -> Result<ResendSettings, ConfigError> {
    const BASE_URL: &str = "RESEND_BASE_URL";
    let api_key = require_var(lookup, "RESEND_API_KEY")?.trim().to_owned();
    let base_url = match lookup_var(lookup, BASE_URL) {
        Some(raw) => parse_base_url(raw.trim(), BASE_URL)?,
        None => ResendSettings::DEFAULT_BASE_URL.to_owned(),
    };
    Ok(ResendSettings {
        api_key: Secret::new(api_key),
        base_url,
        timeout: timeout(lookup, "RESEND_TIMEOUT_SECS")?,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    const PLANTED: &str = "PLANTED-VALUE-6d1e";

    fn parse(vars: &[(&str, &str)]) -> Result<Option<EmailSettings>, ConfigError> {
        let vars: HashMap<String, String> = vars
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        EmailSettings::from_lookup(|name| vars.get(name).cloned())
    }

    fn smtp_vars(extra: &[(&'static str, &'static str)]) -> Vec<(&'static str, &'static str)> {
        let mut vars = vec![
            ("EMAIL_BACKEND", "smtp"),
            ("EMAIL_FROM", "Veytor <no-reply@veytor.test>"),
            ("SMTP_HOST", "smtp.example.com"),
        ];
        vars.extend_from_slice(extra);
        vars
    }

    #[test]
    fn no_backend_means_email_is_not_configured() {
        assert_eq!(parse(&[]).unwrap(), None);
        assert_eq!(parse(&[("EMAIL_FROM", "a@veytor.test")]).unwrap(), None);
    }

    #[test]
    fn smtp_defaults_to_required_starttls_on_587() {
        let settings = parse(&smtp_vars(&[])).unwrap().unwrap();
        assert_eq!(settings.from.address(), "no-reply@veytor.test");
        assert_eq!(settings.from.display_name(), Some("Veytor"));
        let EmailBackend::Smtp(smtp) = settings.backend else {
            panic!("smtp");
        };
        assert_eq!(smtp.host, "smtp.example.com");
        assert_eq!(smtp.tls, SmtpTls::StartTls);
        assert_eq!(smtp.port, 587);
        assert_eq!(smtp.credentials, None);
        assert_eq!(smtp.timeout, Duration::from_secs(30));

        let settings = parse(&smtp_vars(&[
            ("SMTP_TLS", "tls"),
            ("SMTP_USERNAME", "apikey"),
            ("SMTP_PASSWORD", PLANTED),
            ("SMTP_TIMEOUT_SECS", "9"),
        ]))
        .unwrap()
        .unwrap();
        let EmailBackend::Smtp(smtp) = settings.backend.clone() else {
            panic!("smtp");
        };
        assert_eq!(smtp.tls, SmtpTls::Tls);
        assert_eq!(smtp.port, 465);
        assert_eq!(smtp.timeout, Duration::from_secs(9));
        assert_eq!(smtp.credentials.unwrap().password.expose(), PLANTED);
        assert!(!format!("{settings:?}").contains(PLANTED));
        assert!(settings.sender().is_ok());
    }

    #[test]
    fn plain_text_smtp_needs_a_loopback_host() {
        let settings = parse(&[
            ("EMAIL_BACKEND", "smtp"),
            ("EMAIL_FROM", "no-reply@veytor.test"),
            ("SMTP_HOST", "127.0.0.1"),
            ("SMTP_TLS", "none"),
            ("SMTP_PORT", "1025"),
        ])
        .unwrap()
        .unwrap();
        let EmailBackend::Smtp(smtp) = &settings.backend else {
            panic!("smtp");
        };
        assert_eq!((smtp.tls, smtp.port), (SmtpTls::None, 1025));
        assert!(settings.sender().is_ok());
        assert_eq!(
            parse(&smtp_with_host_none("mail.example.com")).unwrap_err(),
            ConfigError::Invalid { name: "SMTP_TLS" }
        );
        assert_eq!(
            parse(&smtp_with_host_none("10.1.2.3")).unwrap_err(),
            ConfigError::Invalid { name: "SMTP_TLS" }
        );
    }

    fn smtp_with_host_none(host: &'static str) -> Vec<(&'static str, &'static str)> {
        vec![
            ("EMAIL_BACKEND", "smtp"),
            ("EMAIL_FROM", "no-reply@veytor.test"),
            ("SMTP_HOST", host),
            ("SMTP_TLS", "none"),
        ]
    }

    #[test]
    fn resend_needs_a_key_and_takes_an_optional_base_url() {
        let settings = parse(&[
            ("EMAIL_BACKEND", "resend"),
            ("EMAIL_FROM", "no-reply@veytor.test"),
            ("RESEND_API_KEY", PLANTED),
        ])
        .unwrap()
        .unwrap();
        let EmailBackend::Resend(resend) = &settings.backend else {
            panic!("resend");
        };
        assert_eq!(resend.base_url, "https://api.resend.com");
        assert_eq!(resend.api_key.expose(), PLANTED);
        assert!(!format!("{settings:?}").contains(PLANTED));
        assert!(settings.sender().is_ok());

        let settings = parse(&[
            ("EMAIL_BACKEND", "resend"),
            ("EMAIL_FROM", "no-reply@veytor.test"),
            ("RESEND_API_KEY", PLANTED),
            ("RESEND_BASE_URL", "http://127.0.0.1:9/"),
        ])
        .unwrap()
        .unwrap();
        let EmailBackend::Resend(resend) = settings.backend else {
            panic!("resend");
        };
        assert_eq!(resend.base_url, "http://127.0.0.1:9");
    }

    /// Every error names the variable and never contains the value.
    #[test]
    fn invalid_or_missing_values_name_the_variable_only() {
        let cases: Vec<(Vec<(&str, &str)>, ConfigError)> = vec![
            (
                vec![("EMAIL_BACKEND", PLANTED)],
                ConfigError::Invalid {
                    name: "EMAIL_BACKEND",
                },
            ),
            (
                vec![("EMAIL_BACKEND", "smtp"), ("SMTP_HOST", "smtp.example.com")],
                ConfigError::Missing { name: "EMAIL_FROM" },
            ),
            (
                vec![
                    ("EMAIL_BACKEND", "smtp"),
                    ("SMTP_HOST", "smtp.example.com"),
                    ("EMAIL_FROM", PLANTED),
                ],
                ConfigError::Invalid { name: "EMAIL_FROM" },
            ),
            (
                vec![("EMAIL_BACKEND", "smtp"), ("EMAIL_FROM", "a@veytor.test")],
                ConfigError::Missing { name: "SMTP_HOST" },
            ),
            (
                // A later entry replaces the default host.
                smtp_vars(&[("SMTP_HOST", "smtp.example.com/x")]),
                ConfigError::Invalid { name: "SMTP_HOST" },
            ),
            (
                smtp_vars(&[("SMTP_TLS", PLANTED)]),
                ConfigError::Invalid { name: "SMTP_TLS" },
            ),
            (
                smtp_vars(&[("SMTP_PORT", PLANTED)]),
                ConfigError::Invalid { name: "SMTP_PORT" },
            ),
            (
                smtp_vars(&[("SMTP_PORT", "0")]),
                ConfigError::Invalid { name: "SMTP_PORT" },
            ),
            (
                smtp_vars(&[("SMTP_USERNAME", PLANTED)]),
                ConfigError::Missing {
                    name: "SMTP_PASSWORD",
                },
            ),
            (
                smtp_vars(&[("SMTP_PASSWORD", PLANTED)]),
                ConfigError::Missing {
                    name: "SMTP_USERNAME",
                },
            ),
            (
                smtp_vars(&[("SMTP_TIMEOUT_SECS", "0")]),
                ConfigError::Invalid {
                    name: "SMTP_TIMEOUT_SECS",
                },
            ),
            (
                vec![("EMAIL_BACKEND", "resend"), ("EMAIL_FROM", "a@veytor.test")],
                ConfigError::Missing {
                    name: "RESEND_API_KEY",
                },
            ),
            (
                vec![
                    ("EMAIL_BACKEND", "resend"),
                    ("EMAIL_FROM", "a@veytor.test"),
                    ("RESEND_API_KEY", "k"),
                    ("RESEND_BASE_URL", PLANTED),
                ],
                ConfigError::Invalid {
                    name: "RESEND_BASE_URL",
                },
            ),
        ];
        for (vars, expected) in cases {
            let err = parse(&vars).unwrap_err();
            assert_eq!(err, expected, "{vars:?}");
            assert!(!err.to_string().contains(PLANTED), "{err}");
            assert!(err.to_string().contains(expected_name(&expected)), "{err}");
        }
    }

    fn expected_name(err: &ConfigError) -> &'static str {
        match err {
            ConfigError::Missing { name }
            | ConfigError::Invalid { name }
            | ConfigError::ProtectedLayoutSetting { name } => name,
            ConfigError::ProtectedLayoutDatabase => "queue_runtime",
        }
    }
}
