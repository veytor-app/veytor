//! Storage configuration, parsed once at startup through the typed-config path.
//!
//! | Variable | Meaning |
//! | :--- | :--- |
//! | `STORAGE_BACKEND` | `s3` or `local`. Unset: storage is not configured. |
//! | `STORAGE_MAX_OBJECT_BYTES` | The largest object, default 25 MiB. |
//! | `STORAGE_LOCAL_ROOT` | Required for `local`: an absolute directory. |
//! | `STORAGE_SIGNING_KEY` | Required for `local`: at least 32 bytes; signs download tokens. |
//! | `S3_ENDPOINT` | Required for `s3`: an `http` or `https` base URL. |
//! | `S3_REGION` | Required for `s3`. |
//! | `S3_BUCKET` | Required for `s3`: a valid bucket name. |
//! | `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY` | Required for `s3`. |
//! | `S3_FORCE_PATH_STYLE` | `true` (default) or `false`. |
//!
//! Errors name the variable, never its value.

use std::path::PathBuf;
use std::sync::Arc;

use super::{
    ConfiguredStore, DEFAULT_MAX_OBJECT_BYTES, LocalFsObjectStore, S3ObjectStore, S3Settings,
    StorageError, local::MIN_SIGNING_KEY_BYTES,
};
use crate::ai::Clock;
use crate::config::{ConfigError, env_lookup, lookup_var, parse_base_url, parse_var, require_var};
use crate::secret::Secret;

/// The configured backend and the object size limit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageSettings {
    pub backend: StorageBackend,
    /// `STORAGE_MAX_OBJECT_BYTES`.
    pub max_object_bytes: u64,
}

/// `STORAGE_BACKEND` and its variables.
#[derive(Clone, PartialEq, Eq)]
pub enum StorageBackend {
    S3(S3Settings),
    Local {
        /// `STORAGE_LOCAL_ROOT`.
        root: PathBuf,
        /// `STORAGE_SIGNING_KEY`.
        signing_key: Secret<Vec<u8>>,
    },
}

impl std::fmt::Debug for StorageBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::S3(settings) => f.debug_tuple("S3").field(settings).finish(),
            Self::Local { signing_key, .. } => f
                .debug_struct("Local")
                .field("root", &"[path]")
                .field("signing_key", signing_key)
                .finish(),
        }
    }
}

impl StorageSettings {
    pub fn from_env() -> Result<Option<Self>, ConfigError> {
        Self::from_lookup(env_lookup)
    }

    /// `Ok(None)` when `STORAGE_BACKEND` is unset. An unknown backend, a missing required
    /// variable, or an invalid value is an error that names the variable.
    pub fn from_lookup(
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<Option<Self>, ConfigError> {
        const BACKEND: &str = "STORAGE_BACKEND";
        const MAX: &str = "STORAGE_MAX_OBJECT_BYTES";
        let Some(backend) = lookup_var(&lookup, BACKEND) else {
            return Ok(None);
        };
        let backend = match backend.trim() {
            "s3" => StorageBackend::S3(s3_settings(&lookup)?),
            "local" => local_settings(&lookup)?,
            _ => return Err(ConfigError::Invalid { name: BACKEND }),
        };
        let max_object_bytes = parse_var(&lookup, MAX, DEFAULT_MAX_OBJECT_BYTES)?;
        if max_object_bytes == 0 {
            return Err(ConfigError::Invalid { name: MAX });
        }
        Ok(Some(Self {
            backend,
            max_object_bytes,
        }))
    }

    /// Builds the configured store. Opens no connection and touches no file.
    pub fn build(&self, clock: Arc<dyn Clock>) -> Result<ConfiguredStore, StorageError> {
        Ok(match &self.backend {
            StorageBackend::S3(settings) => ConfiguredStore::S3(Arc::new(S3ObjectStore::new(
                settings.clone(),
                self.max_object_bytes,
                clock,
            )?)),
            StorageBackend::Local { root, signing_key } => {
                ConfiguredStore::Local(Arc::new(LocalFsObjectStore::new(
                    root.clone(),
                    signing_key.clone(),
                    self.max_object_bytes,
                    clock,
                )))
            }
        })
    }
}

fn local_settings(lookup: &impl Fn(&str) -> Option<String>) -> Result<StorageBackend, ConfigError> {
    const ROOT: &str = "STORAGE_LOCAL_ROOT";
    const KEY: &str = "STORAGE_SIGNING_KEY";
    let root = PathBuf::from(require_var(lookup, ROOT)?.trim());
    if !root.is_absolute() {
        return Err(ConfigError::Invalid { name: ROOT });
    }
    let signing_key = require_var(lookup, KEY)?.into_bytes();
    if signing_key.len() < MIN_SIGNING_KEY_BYTES {
        return Err(ConfigError::Invalid { name: KEY });
    }
    Ok(StorageBackend::Local {
        root,
        signing_key: Secret::new(signing_key),
    })
}

fn s3_settings(lookup: &impl Fn(&str) -> Option<String>) -> Result<S3Settings, ConfigError> {
    const ENDPOINT: &str = "S3_ENDPOINT";
    const REGION: &str = "S3_REGION";
    const BUCKET: &str = "S3_BUCKET";
    const ACCESS_KEY: &str = "AWS_ACCESS_KEY_ID";
    const SECRET_KEY: &str = "AWS_SECRET_ACCESS_KEY";
    const PATH_STYLE: &str = "S3_FORCE_PATH_STYLE";

    let endpoint = parse_base_url(require_var(lookup, ENDPOINT)?.trim(), ENDPOINT)?;
    let region = require_var(lookup, REGION)?.trim().to_owned();
    if !region
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err(ConfigError::Invalid { name: REGION });
    }
    let bucket = require_var(lookup, BUCKET)?.trim().to_owned();
    if !is_bucket_name(&bucket) {
        return Err(ConfigError::Invalid { name: BUCKET });
    }
    let access_key_id = require_var(lookup, ACCESS_KEY)?.trim().to_owned();
    let secret_access_key = require_var(lookup, SECRET_KEY)?.trim().to_owned();
    let force_path_style = match lookup_var(lookup, PATH_STYLE).as_deref().map(str::trim) {
        None | Some("true") => true,
        Some("false") => false,
        Some(_) => return Err(ConfigError::Invalid { name: PATH_STYLE }),
    };
    Ok(S3Settings {
        endpoint,
        region,
        bucket,
        access_key_id: Secret::new(access_key_id),
        secret_access_key: Secret::new(secret_access_key),
        force_path_style,
    })
}

/// 3 to 63 characters of `a-z 0-9 . -`, starting and ending with a letter or digit.
fn is_bucket_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    (3..=63).contains(&bytes.len())
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-'))
        && bytes[0].is_ascii_alphanumeric()
        && bytes[bytes.len() - 1].is_ascii_alphanumeric()
        && !name.contains("..")
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    const SIGNING_KEY: &str = "planted-signing-key-0123456789abcdef";
    const SECRET_KEY: &str = "planted-secret-access-key";

    fn parse(vars: &[(&str, &str)]) -> Result<Option<StorageSettings>, ConfigError> {
        let map: HashMap<String, String> = vars
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        StorageSettings::from_lookup(move |name| map.get(name).cloned())
    }

    fn s3_vars() -> Vec<(&'static str, &'static str)> {
        vec![
            ("STORAGE_BACKEND", "s3"),
            ("S3_ENDPOINT", "http://127.0.0.1:8333/"),
            ("S3_REGION", "us-east-1"),
            ("S3_BUCKET", "veytor-files"),
            ("AWS_ACCESS_KEY_ID", "planted-access-key"),
            ("AWS_SECRET_ACCESS_KEY", SECRET_KEY),
        ]
    }

    fn with(
        mut vars: Vec<(&'static str, &'static str)>,
        extra: &[(&'static str, &'static str)],
    ) -> Vec<(&'static str, &'static str)> {
        for (name, value) in extra {
            vars.retain(|(n, _)| n != name);
            vars.push((name, value));
        }
        vars
    }

    #[test]
    fn unset_backend_means_not_configured() {
        assert_eq!(parse(&[]), Ok(None));
    }

    #[test]
    fn parses_s3_with_defaults() {
        let settings = parse(&s3_vars()).unwrap().unwrap();
        assert_eq!(settings.max_object_bytes, 25 * 1024 * 1024);
        let StorageBackend::S3(s3) = settings.backend else {
            panic!("s3");
        };
        assert_eq!(s3.endpoint, "http://127.0.0.1:8333");
        assert!(s3.force_path_style);
        assert_eq!(s3.secret_access_key.expose(), SECRET_KEY);
    }

    #[test]
    fn parses_local() {
        let settings = parse(&[
            ("STORAGE_BACKEND", "local"),
            ("STORAGE_LOCAL_ROOT", "/var/lib/veytor/files"),
            ("STORAGE_SIGNING_KEY", SIGNING_KEY),
            ("STORAGE_MAX_OBJECT_BYTES", "1024"),
        ])
        .unwrap()
        .unwrap();
        assert_eq!(settings.max_object_bytes, 1024);
        let debug = format!("{settings:?}");
        assert!(!debug.contains(SIGNING_KEY), "{debug}");
        assert!(!debug.contains("/var/lib"), "{debug}");
    }

    #[test]
    fn each_bad_or_missing_value_names_its_variable() {
        let local = |extra: &[(&'static str, &'static str)]| {
            with(
                vec![
                    ("STORAGE_BACKEND", "local"),
                    ("STORAGE_LOCAL_ROOT", "/srv/files"),
                    ("STORAGE_SIGNING_KEY", SIGNING_KEY),
                ],
                extra,
            )
        };
        let cases: Vec<(Vec<(&str, &str)>, ConfigError)> = vec![
            (
                vec![("STORAGE_BACKEND", "ftp")],
                ConfigError::Invalid {
                    name: "STORAGE_BACKEND",
                },
            ),
            (
                with(s3_vars(), &[("S3_ENDPOINT", "")]),
                ConfigError::Missing {
                    name: "S3_ENDPOINT",
                },
            ),
            (
                with(s3_vars(), &[("S3_ENDPOINT", "ftp://host")]),
                ConfigError::Invalid {
                    name: "S3_ENDPOINT",
                },
            ),
            (
                with(s3_vars(), &[("S3_REGION", "")]),
                ConfigError::Missing { name: "S3_REGION" },
            ),
            (
                with(s3_vars(), &[("S3_BUCKET", "Bad_Bucket")]),
                ConfigError::Invalid { name: "S3_BUCKET" },
            ),
            (
                with(s3_vars(), &[("AWS_ACCESS_KEY_ID", "")]),
                ConfigError::Missing {
                    name: "AWS_ACCESS_KEY_ID",
                },
            ),
            (
                with(s3_vars(), &[("AWS_SECRET_ACCESS_KEY", "")]),
                ConfigError::Missing {
                    name: "AWS_SECRET_ACCESS_KEY",
                },
            ),
            (
                with(s3_vars(), &[("S3_FORCE_PATH_STYLE", "yes")]),
                ConfigError::Invalid {
                    name: "S3_FORCE_PATH_STYLE",
                },
            ),
            (
                with(s3_vars(), &[("STORAGE_MAX_OBJECT_BYTES", "0")]),
                ConfigError::Invalid {
                    name: "STORAGE_MAX_OBJECT_BYTES",
                },
            ),
            (
                with(s3_vars(), &[("STORAGE_MAX_OBJECT_BYTES", "-1")]),
                ConfigError::Invalid {
                    name: "STORAGE_MAX_OBJECT_BYTES",
                },
            ),
            (
                local(&[("STORAGE_LOCAL_ROOT", "")]),
                ConfigError::Missing {
                    name: "STORAGE_LOCAL_ROOT",
                },
            ),
            (
                local(&[("STORAGE_LOCAL_ROOT", "relative/dir")]),
                ConfigError::Invalid {
                    name: "STORAGE_LOCAL_ROOT",
                },
            ),
            (
                local(&[("STORAGE_SIGNING_KEY", "")]),
                ConfigError::Missing {
                    name: "STORAGE_SIGNING_KEY",
                },
            ),
            (
                local(&[("STORAGE_SIGNING_KEY", "too-short")]),
                ConfigError::Invalid {
                    name: "STORAGE_SIGNING_KEY",
                },
            ),
        ];
        for (vars, expected) in cases {
            let err = parse(&vars).expect_err("invalid");
            assert_eq!(err, expected, "{vars:?}");
            let text = err.to_string();
            for (_, value) in &vars {
                if value.len() > 3 {
                    assert!(!text.contains(value), "{text} leaks {value}");
                }
            }
        }
    }

    #[test]
    fn bucket_names() {
        for good in ["abc", "veytor-test-ci-ce", "a.b-c", &"a".repeat(63)] {
            assert!(is_bucket_name(good), "{good}");
        }
        for bad in ["ab", "-abc", "abc-", "ABC", "a_b", "a..b", &"a".repeat(64)] {
            assert!(!is_bucket_name(bad), "{bad}");
        }
    }
}
