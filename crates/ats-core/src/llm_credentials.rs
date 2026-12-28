//! Per-organization LLM credentials (BYOK, spec §7.9): validation of a configuration, saving it
//! with its key encrypted (ADR 0003 §6), and [`DbCredentialResolver`], the
//! [`CredentialResolver`] that reads it for the LLM gateway.
//!
//! The key never leaves this module in clear except inside the [`ProviderConfig`] handed to the
//! gateway, where it is a [`Secret`]. No error or log line carries it.

use std::collections::BTreeSet;
use std::sync::Arc;

use jiff::Timestamp;
use sqlx::PgPool;

use crate::ai::EmbeddingSupport;
use crate::ai::{
    BoxFuture, CredentialResolver, EndpointSource, EnvCredentialResolver, LlmError, ProviderConfig,
    ProviderKind,
};
use crate::business_units::FieldIssue;
use crate::config::{ConfigError, env_lookup, lookup_var, parse_base_url};
use crate::config_version;
use crate::db::DbError;
use crate::ids::{OrganizationId, UserId};
use crate::repo;
use crate::repo::llm_credentials::{KeyChange, NewLlmCredentials, StoredLlmCredentials};
use crate::secret::Secret;
use crate::secrets::{self, EncryptError, SecretContext, SecretKeys};
use crate::talent::EmbeddingConfiguration;
use crate::tenancy::{SystemTx, TenantScope, TenantTx};

/// The table and column the key is stored in: part of its associated data.
pub const TABLE: &str = "llm_credentials";
pub const KEY_COLUMN: &str = "api_key_ciphertext";

/// The longest model name, in characters.
pub const MAX_MODEL_CHARS: usize = 200;
/// The longest base URL, in characters.
pub const MAX_BASE_URL_CHARS: usize = 2048;
/// The longest API key, in characters.
pub const MAX_API_KEY_CHARS: usize = 4096;

/// The providers an organization may choose: every real adapter, never the test fake.
pub const PROVIDERS: [ProviderKind; 4] = [
    ProviderKind::OpenAiCompatible,
    ProviderKind::Anthropic,
    ProviderKind::Gemini,
    ProviderKind::Ollama,
];

/// The associated data of an organization's stored key.
pub fn key_context(organization_id: OrganizationId) -> SecretContext {
    SecretContext {
        organization_id,
        table: TABLE,
        column: KEY_COLUMN,
        row_id: None,
    }
}

/// A configuration as a client submits it, before validation.
#[derive(Debug, Clone, Default)]
pub struct CredentialsInput {
    pub provider: String,
    pub base_url: Option<String>,
    pub model: String,
    pub embedding_model: Option<String>,
    /// `None` keeps the stored key.
    pub api_key: Option<Secret<String>>,
}

/// A validated configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidCredentials {
    pub provider: ProviderKind,
    pub base_url: Option<String>,
    pub model: String,
    pub embedding_model: Option<String>,
    pub api_key: Option<Secret<String>>,
}

fn issue(pointer: &'static str, code: &'static str, message: &'static str) -> FieldIssue {
    FieldIssue {
        pointer,
        code,
        message,
    }
}

fn model_name(value: &str, pointer: &'static str, issues: &mut Vec<FieldIssue>) -> Option<String> {
    let trimmed = value.trim();
    if (1..=MAX_MODEL_CHARS).contains(&trimmed.chars().count()) {
        Some(trimmed.to_owned())
    } else {
        issues.push(issue(
            pointer,
            "model.invalid_length",
            "Enter a model name of 1 to 200 characters.",
        ));
        None
    }
}

/// Trims and checks every field. An empty optional field counts as absent. No issue echoes a
/// value.
pub fn validate(input: CredentialsInput) -> Result<ValidCredentials, Vec<FieldIssue>> {
    let mut issues = Vec::new();
    let provider = match input.provider.trim().parse::<ProviderKind>() {
        Ok(kind) if PROVIDERS.contains(&kind) => Some(kind),
        _ => {
            issues.push(issue(
                "/provider",
                "provider.unknown",
                "Choose one of the supported providers.",
            ));
            None
        }
    };
    let base_url = input
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .and_then(|url| {
            let parsed = (url.chars().count() <= MAX_BASE_URL_CHARS)
                .then(|| parse_base_url(url, "base_url").ok())
                .flatten();
            if parsed.is_none() {
                issues.push(issue(
                    "/base_url",
                    "base_url.invalid",
                    "Enter an http or https URL without credentials, a query, or a fragment.",
                ));
            }
            parsed
        });
    let model = model_name(&input.model, "/model", &mut issues);
    let embedding_model = input
        .embedding_model
        .as_deref()
        .filter(|name| !name.trim().is_empty())
        .and_then(|name| model_name(name, "/embedding_model", &mut issues));
    let api_key = match input.api_key {
        None => None,
        Some(key) => {
            let trimmed = key.expose().trim();
            if (1..=MAX_API_KEY_CHARS).contains(&trimmed.chars().count()) {
                Some(Secret::new(trimmed.to_owned()))
            } else {
                issues.push(issue(
                    "/api_key",
                    "api_key.invalid_length",
                    "Enter a key of 1 to 4096 characters, or leave the field out to keep the stored key.",
                ));
                None
            }
        }
    };
    match (provider, model) {
        (Some(provider), Some(model)) if issues.is_empty() => Ok(ValidCredentials {
            provider,
            base_url,
            model,
            embedding_model,
            api_key,
        }),
        _ => Err(issues),
    }
}

/// Why a configuration was not saved. Nothing was written.
#[derive(Debug, thiserror::Error)]
pub enum SaveError {
    /// A key must be stored and `SECRETS_ENCRYPTION_KEYS` is not set.
    #[error("secret encryption is not configured")]
    EncryptionNotConfigured,
    /// The provider needs a key, and none is submitted or stored.
    #[error("the configuration is invalid")]
    Invalid(Vec<FieldIssue>),
    /// The stored configuration is not the one the caller expected.
    #[error("the configuration changed since the caller read it")]
    Changed,
    #[error(transparent)]
    Encrypt(#[from] EncryptError),
    #[error(transparent)]
    Db(#[from] DbError),
}

/// The issue for a provider that needs a key when none is submitted or stored.
pub fn key_required_issue() -> FieldIssue {
    issue(
        "/api_key",
        "api_key.required",
        "This provider needs an API key.",
    )
}

/// What a save without a submitted key does with the stored key (spec §7.9, "Changing the
/// endpoint").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OmittedKey {
    /// Keep the stored key (or none).
    Keep,
    /// Remove the stored key: the endpoint changed and the new provider needs none.
    Remove,
    /// Refuse the save with [`key_required_issue`].
    Required,
}

/// Whether `new` names another endpoint than `stored`: another provider, or another `base_url`
/// (added, removed, or changed). Both sides are already normalized by [`validate`], so spaces
/// and a trailing slash never count.
pub fn endpoint_changes(stored: &StoredLlmCredentials, new: &ValidCredentials) -> bool {
    stored.provider != new.provider || stored.base_url != new.base_url
}

/// The rule for a save that omits the key. A stored key is only ever sent to the endpoint it was
/// saved for: when the endpoint changes, a provider that needs a key needs it again, and a
/// provider that needs none drops the stored one. Otherwise the stored key is kept, and a
/// provider that needs a key fails without one stored.
pub fn omitted_key(stored: Option<&StoredLlmCredentials>, new: &ValidCredentials) -> OmittedKey {
    let changed = stored.is_some_and(|stored| endpoint_changes(stored, new));
    let usable_key = !changed && stored.is_some_and(|stored| stored.api_key_ciphertext.is_some());
    if new.provider.requires_api_key() && !usable_key {
        OmittedKey::Required
    } else if changed {
        OmittedKey::Remove
    } else {
        OmittedKey::Keep
    }
}

/// A save that committed nothing or something.
#[derive(Debug)]
pub enum Saved {
    Written(StoredLlmCredentials),
    /// A resend of what is already stored, with an outdated expected version: nothing written.
    Unchanged(StoredLlmCredentials),
}

/// Whether saving `new` would change nothing: no key is submitted and every member equals the
/// stored one.
fn leaves_unchanged(stored: &StoredLlmCredentials, new: &ValidCredentials) -> bool {
    new.api_key.is_none()
        && !endpoint_changes(stored, new)
        && stored.model == new.model
        && stored.embedding_model == new.embedding_model
}

/// [`save_expecting`] over whatever is stored.
pub async fn save(
    tx: &mut TenantTx,
    keys: Option<&SecretKeys>,
    credentials: ValidCredentials,
    updated_by: UserId,
    now: Timestamp,
) -> Result<StoredLlmCredentials, SaveError> {
    match save_expecting(tx, keys, credentials, updated_by, now, None).await? {
        Saved::Written(stored) | Saved::Unchanged(stored) => Ok(stored),
    }
}

/// Saves the transaction's organization's configuration. `expected` names the version the
/// caller saw (`Some(None)`: no configuration); another stored state is
/// [`SaveError::Changed`], unless the save would change nothing. A submitted key is encrypted for this
/// organization first; without `keys` that fails with [`SaveError::EncryptionNotConfigured`]
/// before anything is written. Without a submitted key, [`omitted_key`] decides: the stored key
/// is kept only while the endpoint stays the same.
pub async fn save_expecting(
    tx: &mut TenantTx,
    keys: Option<&SecretKeys>,
    credentials: ValidCredentials,
    updated_by: UserId,
    now: Timestamp,
    expected: Option<Option<&str>>,
) -> Result<Saved, SaveError> {
    let api_key = match &credentials.api_key {
        Some(key) => {
            let keys = keys.ok_or(SaveError::EncryptionNotConfigured)?;
            KeyChange::Replace(
                keys.encrypt(key.expose().as_bytes(), &key_context(tx.organization_id()))?,
            )
        }
        None => KeyChange::Keep,
    };
    // Serializes saves of one organization, so the stored row read below cannot change before
    // the write.
    repo::organizations::lock(tx).await?;
    let stored = repo::llm_credentials::get(tx).await?;
    let current = stored.as_ref().map(StoredLlmCredentials::version);
    if config_version::is_stale(expected, current.as_deref()) {
        return match stored {
            Some(stored) if leaves_unchanged(&stored, &credentials) => Ok(Saved::Unchanged(stored)),
            _ => Err(SaveError::Changed),
        };
    }
    let api_key = match api_key {
        KeyChange::Keep => match omitted_key(stored.as_ref(), &credentials) {
            OmittedKey::Keep => KeyChange::Keep,
            OmittedKey::Remove => KeyChange::Remove,
            OmittedKey::Required => {
                return Err(SaveError::Invalid(vec![key_required_issue()]));
            }
        },
        change => change,
    };
    let new = NewLlmCredentials {
        provider: credentials.provider,
        base_url: credentials.base_url,
        model: credentials.model,
        embedding_model: credentials.embedding_model,
        api_key,
    };
    let saved = repo::llm_credentials::save(tx, &new, updated_by, now).await?;
    Ok(Saved::Written(saved))
}

/// `LLM_CREDENTIALS_FALLBACK`: what an organization without stored credentials uses.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CredentialsFallback {
    /// Nothing: its gateway calls fail `NotConfigured`. The default.
    #[default]
    None,
    /// The environment configuration (`LLM_PROVIDER`, …), for single-company self-hosting.
    Env,
}

impl CredentialsFallback {
    pub const VARIABLE: &str = "LLM_CREDENTIALS_FALLBACK";

    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(env_lookup)
    }

    /// Unset, empty, or `none`: [`Self::None`]; `env`: [`Self::Env`]; anything else is invalid.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        match lookup_var(&lookup, Self::VARIABLE)
            .as_deref()
            .map(str::trim)
        {
            None | Some("none") => Ok(Self::None),
            Some("env") => Ok(Self::Env),
            Some(_) => Err(ConfigError::Invalid {
                name: Self::VARIABLE,
            }),
        }
    }
}

/// `LLM_PRIVATE_ENDPOINTS`: whether an endpoint an organization stored may name a loopback,
/// private, link-local, or otherwise non-public address (ADR 0005 §5). It never applies to the
/// operator's `LLM_BASE_URL` or the providers' default endpoints.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum PrivateEndpoints {
    /// Refused: the call fails as an upstream failure. The default.
    #[default]
    Deny,
    /// Allowed, for installations whose provider runs on a private network.
    Allow,
}

impl PrivateEndpoints {
    pub const VARIABLE: &str = "LLM_PRIVATE_ENDPOINTS";

    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(env_lookup)
    }

    /// Unset, empty, or `deny`: [`Self::Deny`]; `allow`: [`Self::Allow`]; anything else is
    /// invalid.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        match lookup_var(&lookup, Self::VARIABLE)
            .as_deref()
            .map(str::trim)
        {
            None | Some("deny") => Ok(Self::Deny),
            Some("allow") => Ok(Self::Allow),
            Some(_) => Err(ConfigError::Invalid {
                name: Self::VARIABLE,
            }),
        }
    }
}

/// Resolves each organization's stored configuration (spec §7.9). With none stored it falls
/// back to the environment configuration only when constructed with one
/// (`LLM_CREDENTIALS_FALLBACK=env`). A stored key that does not decrypt (another
/// organization's ciphertext, a removed key, changed bytes) resolves nothing and logs an event
/// with the organization ID, never the value.
#[derive(Clone)]
pub struct DbCredentialResolver {
    pool: PgPool,
    keys: Option<Arc<SecretKeys>>,
    fallback: Option<EnvCredentialResolver>,
}

impl std::fmt::Debug for DbCredentialResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DbCredentialResolver")
            .field("keys", &self.keys)
            .field("fallback", &self.fallback.is_some())
            .finish_non_exhaustive()
    }
}

impl DbCredentialResolver {
    /// A resolver without fallback.
    pub fn new(pool: PgPool, keys: Option<Arc<SecretKeys>>) -> Self {
        Self {
            pool,
            keys,
            fallback: None,
        }
    }

    /// Uses `env` for organizations without stored credentials when `fallback` is
    /// [`CredentialsFallback::Env`].
    pub fn with_fallback(
        mut self,
        fallback: CredentialsFallback,
        env: EnvCredentialResolver,
    ) -> Self {
        self.fallback = (fallback == CredentialsFallback::Env).then_some(env);
        self
    }

    async fn resolve_stored(
        &self,
        organization_id: OrganizationId,
    ) -> Result<Option<ProviderConfig>, LlmError> {
        let mut tx = TenantTx::begin(&self.pool, &TenantScope::new(organization_id)).await?;
        let stored = repo::llm_credentials::get(&mut tx).await?;
        tx.commit().await?;
        let Some(stored) = stored else {
            return match &self.fallback {
                Some(env) => env.resolve(organization_id.as_uuid()).await,
                None => Ok(None),
            };
        };
        let api_key = match &stored.api_key_ciphertext {
            None => Secret::default(),
            Some(ciphertext) => match self.decrypt(organization_id, ciphertext) {
                Some(key) => key,
                None => return Ok(None),
            },
        };
        Ok(Some(ProviderConfig {
            provider: stored.provider,
            base_url: stored.base_url,
            endpoint_source: EndpointSource::Stored,
            model: stored.model,
            api_key,
            embedding_model: stored.embedding_model,
            account_generation: Some(stored.account_generation),
        }))
    }

    /// The embedding configuration the organization of `tx` uses now, for a read that compares
    /// stored vectors with it. `None` when it has none.
    pub async fn embedding_configuration(
        &self,
        tx: &mut TenantTx,
    ) -> Result<Option<EmbeddingConfiguration>, LlmError> {
        let stored = repo::llm_credentials::get(tx).await?;
        self.effective_embedding(tx.organization_id(), stored).await
    }

    /// The configuration fence (ADR 0012 section 1): [`Self::embedding_configuration`], and no
    /// change of it commits before `tx` ends. A transaction that stores vectors, or a result
    /// computed from them, takes it and discards what another configuration produced.
    pub async fn lock_embedding_configuration(
        &self,
        tx: &mut TenantTx,
    ) -> Result<Option<EmbeddingConfiguration>, LlmError> {
        let stored = repo::llm_credentials::get_for_share(tx).await?;
        self.effective_embedding(tx.organization_id(), stored).await
    }

    async fn effective_embedding(
        &self,
        organization_id: OrganizationId,
        stored: Option<StoredLlmCredentials>,
    ) -> Result<Option<EmbeddingConfiguration>, LlmError> {
        if let Some(stored) = stored {
            return Ok(stored.embedding_model.map(|model| EmbeddingConfiguration {
                provider: stored.provider,
                model,
                endpoint: stored.base_url,
                account_generation: Some(stored.account_generation),
            }));
        }
        let Some(env) = &self.fallback else {
            return Ok(None);
        };
        let config = env.resolve(organization_id.as_uuid()).await?;
        Ok(config.as_ref().and_then(EmbeddingConfiguration::of))
    }

    fn decrypt(
        &self,
        organization_id: OrganizationId,
        ciphertext: &[u8],
    ) -> Option<Secret<String>> {
        let reason = match &self.keys {
            None => "encryption_not_configured",
            Some(keys) => match keys.decrypt(ciphertext, &key_context(organization_id)) {
                Ok(plaintext) => match std::str::from_utf8(plaintext.expose()) {
                    Ok(key) => return Some(Secret::new(key.to_owned())),
                    Err(_) => "not_utf8",
                },
                Err(secrets::DecryptError::Malformed) => "malformed",
                Err(secrets::DecryptError::UnknownKey(_)) => "unknown_key_version",
                Err(secrets::DecryptError::Rejected) => "rejected",
            },
        };
        tracing::warn!(
            event = "llm_credentials.decrypt_failed",
            outcome = "failure",
            organization_id = %organization_id,
            reason,
            "the stored LLM provider key does not decrypt; the organization's LLM calls fail as not configured"
        );
        None
    }
}

impl CredentialResolver for DbCredentialResolver {
    fn resolve(
        &self,
        organization_id: uuid::Uuid,
    ) -> BoxFuture<'_, Result<Option<ProviderConfig>, LlmError>> {
        Box::pin(self.resolve_stored(OrganizationId::from_uuid(organization_id)))
    }

    fn embedding_support<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        lock: bool,
    ) -> BoxFuture<'a, Result<EmbeddingSupport, LlmError>> {
        Box::pin(async move {
            let stored = if lock {
                repo::llm_credentials::get_for_share(tx).await?
            } else {
                repo::llm_credentials::get(tx).await?
            };
            let configured = stored.is_some()
                || match &self.fallback {
                    Some(env) => env.resolve(tx.organization_id().as_uuid()).await?.is_some(),
                    None => false,
                };
            let unusable = stored.as_ref().is_some_and(|stored| {
                stored
                    .api_key_ciphertext
                    .as_ref()
                    .is_some_and(|ciphertext| {
                        self.decrypt(tx.organization_id(), ciphertext).is_none()
                    })
            });
            let effective = self
                .effective_embedding(tx.organization_id(), stored)
                .await?;
            Ok(match effective {
                Some(configuration) if unusable => EmbeddingSupport::Unusable(configuration),
                Some(configuration) => EmbeddingSupport::Configured(configuration),
                None if configured => EmbeddingSupport::Unsupported,
                None => EmbeddingSupport::NotConfigured,
            })
        })
    }
}

/// A stored key names a key version that `SECRETS_ENCRYPTION_KEYS` does not configure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error(
    "a stored secret needs key version {version}, which SECRETS_ENCRYPTION_KEYS does not configure"
)]
pub struct MissingKeyVersion {
    pub version: u32,
}

/// Why [`check_stored_key_versions`] failed.
#[derive(Debug, thiserror::Error)]
pub enum StoredKeyCheckError {
    #[error(transparent)]
    Missing(#[from] MissingKeyVersion),
    #[error(transparent)]
    Db(#[from] DbError),
}

/// The tables that hold ciphertext of `SECRETS_ENCRYPTION_KEYS`, and their columns.
const SECRET_COLUMNS: [(&str, &str); 8] = [
    ("llm_credentials", "api_key_ciphertext"),
    ("sso_oidc_configurations", "client_secret_ciphertext"),
    ("messaging_channel_accounts", "access_secret"),
    ("messaging_channel_accounts", "webhook_secret"),
    ("messaging_channel_accounts", "verify_token"),
    ("webhook_endpoints", "secret_ciphertext"),
    ("calendar_connections", "refresh_token"),
    ("calendar_oauth_requests", "code_verifier"),
];

/// System scope (ADR 0003 §1): the key versions every stored secret names, across organizations
/// and tables. Empty before a table exists. A value with an unknown layout is skipped here; it
/// fails to decrypt when it is read.
pub async fn stored_key_versions(pool: &PgPool) -> Result<BTreeSet<u32>, DbError> {
    let mut tx = SystemTx::begin(pool).await?;
    let mut headers: Vec<Vec<u8>> = Vec::new();
    for (table, column) in SECRET_COLUMNS {
        let exists: bool = sqlx::query_scalar("SELECT to_regclass($1) IS NOT NULL")
            .bind(table)
            .fetch_one(tx.conn())
            .await?;
        if exists {
            // `table` and `column` are the constants above, never input.
            let query = format!(
                "SELECT DISTINCT substring({column} FROM 1 FOR 5) FROM {table} \
                 WHERE {column} IS NOT NULL"
            );
            headers.extend(
                sqlx::query_scalar::<_, Vec<u8>>(&query)
                    .fetch_all(tx.conn())
                    .await?,
            );
        }
    }
    tx.commit().await?;
    Ok(headers
        .iter()
        .filter_map(|header| {
            let version: [u8; 4] = header.get(1..5)?.try_into().ok()?;
            (header.first() == Some(&1)).then(|| u32::from_be_bytes(version))
        })
        .collect())
}

/// The startup check of ADR 0003 §6: every key version a stored secret names is configured.
pub async fn check_stored_key_versions(
    pool: &PgPool,
    keys: Option<&SecretKeys>,
) -> Result<(), StoredKeyCheckError> {
    let configured = keys.map(SecretKeys::versions).unwrap_or_default();
    match stored_key_versions(pool)
        .await?
        .into_iter()
        .find(|version| !configured.contains(version))
    {
        Some(version) => Err(MissingKeyVersion { version }.into()),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn input(provider: &str, model: &str) -> CredentialsInput {
        CredentialsInput {
            provider: provider.to_owned(),
            model: model.to_owned(),
            ..CredentialsInput::default()
        }
    }

    #[test]
    fn a_complete_configuration_is_trimmed() {
        let valid = validate(CredentialsInput {
            provider: " anthropic ".to_owned(),
            base_url: Some(" https://llm.example.com/v1/ ".to_owned()),
            model: "  claude-x ".to_owned(),
            embedding_model: Some("   ".to_owned()),
            api_key: Some(Secret::new(" sk-planted ".to_owned())),
        })
        .unwrap();
        assert_eq!(valid.provider, ProviderKind::Anthropic);
        assert_eq!(
            valid.base_url.as_deref(),
            Some("https://llm.example.com/v1")
        );
        assert_eq!(valid.model, "claude-x");
        assert_eq!(valid.embedding_model, None);
        assert_eq!(valid.api_key.unwrap().expose(), "sk-planted");
    }

    #[test]
    fn every_invalid_field_is_reported_without_its_value() {
        let issues = validate(CredentialsInput {
            provider: "fake".to_owned(),
            base_url: Some("https://user:sk-planted@host/v1".to_owned()),
            model: String::new(),
            embedding_model: Some("e".repeat(MAX_MODEL_CHARS + 1)),
            api_key: Some(Secret::new("  ".to_owned())),
        })
        .unwrap_err();
        let codes: Vec<_> = issues.iter().map(|i| (i.pointer, i.code)).collect();
        assert_eq!(
            codes,
            [
                ("/provider", "provider.unknown"),
                ("/base_url", "base_url.invalid"),
                ("/model", "model.invalid_length"),
                ("/embedding_model", "model.invalid_length"),
                ("/api_key", "api_key.invalid_length"),
            ]
        );
        assert!(!format!("{issues:?}").contains("sk-planted"));
    }

    #[test]
    fn the_fallback_is_off_unless_set_to_env() {
        let with = |value: Option<&str>| {
            let value = value.map(str::to_owned);
            CredentialsFallback::from_lookup(move |_| value.clone())
        };
        assert_eq!(with(None), Ok(CredentialsFallback::None));
        assert_eq!(with(Some("none")), Ok(CredentialsFallback::None));
        assert_eq!(with(Some(" env ")), Ok(CredentialsFallback::Env));
        assert_eq!(
            with(Some("ENV")),
            Err(ConfigError::Invalid {
                name: "LLM_CREDENTIALS_FALLBACK"
            })
        );
    }

    fn stored(provider: ProviderKind, base_url: Option<&str>, key: bool) -> StoredLlmCredentials {
        StoredLlmCredentials {
            account_generation: uuid::Uuid::nil(),
            provider,
            base_url: base_url.map(str::to_owned),
            model: "m".to_owned(),
            embedding_model: None,
            api_key_ciphertext: key.then(|| vec![1, 2, 3]),
            updated_at: Timestamp::UNIX_EPOCH,
            updated_by: UserId::from_uuid(uuid::Uuid::nil()),
        }
    }

    fn valid(provider: &str, base_url: Option<&str>, model: &str) -> ValidCredentials {
        validate(CredentialsInput {
            provider: provider.to_owned(),
            base_url: base_url.map(str::to_owned),
            model: model.to_owned(),
            ..CredentialsInput::default()
        })
        .unwrap()
    }

    #[test]
    fn an_omitted_key_follows_the_endpoint() {
        use OmittedKey::{Keep, Remove, Required};
        let url = Some("https://a.example.com/v1");
        let openai = stored(ProviderKind::OpenAiCompatible, url, true);
        let cases = [
            // Nothing stored.
            (None, valid("anthropic", url, "m"), Required),
            (None, valid("ollama", url, "m"), Keep),
            // Same endpoint, after normalization; only the model changes.
            (Some(&openai), valid("openai-compatible", url, "m2"), Keep),
            (
                Some(&openai),
                valid(
                    "openai-compatible",
                    Some(" https://a.example.com/v1/ "),
                    "m",
                ),
                Keep,
            ),
            // A changed, removed, or added `base_url`, or another provider.
            (
                Some(&openai),
                valid("openai-compatible", Some("https://b.example.com/v1"), "m"),
                Required,
            ),
            (
                Some(&openai),
                valid("openai-compatible", None, "m"),
                Required,
            ),
            (Some(&openai), valid("gemini", url, "m"), Required),
            (Some(&openai), valid("ollama", url, "m"), Remove),
            (Some(&openai), valid("ollama", None, "m"), Remove),
        ];
        for (stored, new, expected) in cases {
            assert_eq!(omitted_key(stored, &new), expected, "{stored:?} -> {new:?}");
        }
        let unset = stored(ProviderKind::Anthropic, None, false);
        assert_eq!(
            omitted_key(Some(&unset), &valid("anthropic", Some("https://h"), "m")),
            Required
        );
        assert_eq!(
            omitted_key(Some(&unset), &valid("anthropic", None, "m")),
            Required
        );
        assert_eq!(
            omitted_key(Some(&unset), &valid("ollama", Some("http://h"), "m")),
            Remove
        );
    }

    proptest! {
        /// A stored key is kept only for the endpoint it was saved for, and an omitted key never
        /// leaves a key-requiring provider without one.
        #[test]
        fn an_omitted_key_is_kept_only_for_the_same_endpoint(
            stored_provider in prop::sample::select(PROVIDERS.to_vec()),
            stored_url in prop::option::of(prop::sample::select(vec!["https://a.example.com", "https://b.example.com/v1"])),
            key_set in any::<bool>(),
            new_provider in prop::sample::select(vec!["openai-compatible", "anthropic", "gemini", "ollama"]),
            new_url in prop::option::of(prop::sample::select(vec!["https://a.example.com", " https://a.example.com/ ", "https://b.example.com/v1/", "https://c.example.com", "  "])),
        ) {
            let old = stored(stored_provider, stored_url, key_set);
            let new = valid(new_provider, new_url, "m");
            let same = old.provider == new.provider && old.base_url == new.base_url;
            let decision = omitted_key(Some(&old), &new);
            if decision == OmittedKey::Keep && key_set {
                prop_assert!(same, "kept a key for another endpoint");
            }
            if new.provider.requires_api_key() {
                prop_assert_eq!(
                    decision == OmittedKey::Required,
                    !(same && key_set)
                );
            } else {
                prop_assert_eq!(decision, if same { OmittedKey::Keep } else { OmittedKey::Remove });
            }
        }
    }

    proptest! {
        /// Validation accepts exactly the four real providers and a model of 1 to 200
        /// characters after trimming.
        #[test]
        fn provider_and_model_rules(
            provider in prop::sample::select(vec!["openai-compatible", "anthropic", "gemini", "ollama", "fake", "openai", ""]),
            model in "[ a-z0-9.-]{0,210}",
        ) {
            let accepted = validate(input(provider, &model)).is_ok();
            let expected = !matches!(provider, "fake" | "openai" | "")
                && (1..=MAX_MODEL_CHARS).contains(&model.trim().chars().count());
            prop_assert_eq!(accepted, expected);
        }
    }
}
