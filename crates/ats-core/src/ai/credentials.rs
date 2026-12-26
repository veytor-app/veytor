//! Bring-your-own-key credentials (Board decision D5). Keys are never stored by this epic and
//! Veytor never falls back to a key of its own.

use std::collections::HashMap;
use std::sync::Arc;

use uuid::Uuid;

use crate::ai::adapters::{ProviderHttp, adapter_for};
use crate::ai::provider::{LlmProvider, ProviderKind};
use crate::ai::{BoxFuture, LlmError};
use crate::config::{ConfigError, env_lookup, lookup_var, parse_base_url, require_var};
use crate::secret::Secret;
use crate::talent::EmbeddingConfiguration;
use crate::tenancy::TenantTx;

/// Where a provider configuration's `base_url` came from. The egress policy
/// (`LLM_PRIVATE_ENDPOINTS`) is decided by this source, never by comparing URLs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndpointSource {
    /// The operator's own setting (`LLM_BASE_URL`), or a configuration built in code.
    Operator,
    /// Stored by an organization through the API.
    Stored,
}

/// The provider an organization uses, and how to reach it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderConfig {
    pub provider: ProviderKind,
    pub base_url: Option<String>,
    /// The source of `base_url`. A provider default (no `base_url`) is always exempt.
    pub endpoint_source: EndpointSource,
    pub model: String,
    /// Redacted in `Debug` and `Display`. Empty for providers that need no key.
    pub api_key: Secret<String>,
    /// The model for embeddings; `None` when the organization has none.
    pub embedding_model: Option<String>,
    /// Changes whenever the stored account binding (key or endpoint) changes, so embeddings of
    /// one account are never compared with another's. No secret and no account identifier.
    /// `None` for a configuration the environment provides.
    pub account_generation: Option<uuid::Uuid>,
}

impl ProviderConfig {
    /// Whether the egress policy applies: an organization stored the `base_url`.
    pub(crate) fn has_stored_endpoint(&self) -> bool {
        self.base_url.is_some() && self.endpoint_source == EndpointSource::Stored
    }
}

/// Finds the provider configuration for an organization.
pub trait CredentialResolver: Send + Sync {
    /// `Ok(None)` when nothing is configured for the organization: the call then fails with
    /// [`LlmError::NotConfigured`].
    fn resolve(
        &self,
        organization_id: Uuid,
    ) -> BoxFuture<'_, Result<Option<ProviderConfig>, LlmError>>;

    /// Whether the organization of `tx` can embed now, and under which configuration. With
    /// `lock`, no change of a stored configuration commits before `tx` ends (ADR 0012
    /// section 1).
    fn embedding_support<'a>(
        &'a self,
        tx: &'a mut TenantTx,
        lock: bool,
    ) -> BoxFuture<'a, Result<EmbeddingSupport, LlmError>> {
        let _ = lock;
        Box::pin(async move {
            Ok(match self.resolve(tx.organization_id().as_uuid()).await? {
                None => EmbeddingSupport::NotConfigured,
                Some(config) => EmbeddingConfiguration::of(&config)
                    .map_or(EmbeddingSupport::Unsupported, EmbeddingSupport::Configured),
            })
        })
    }
}

/// What [`CredentialResolver::embedding_support`] answers.
#[derive(Debug, Clone)]
pub enum EmbeddingSupport {
    Configured(EmbeddingConfiguration),
    /// The stored configuration, whose key cannot be used: what was scored under it stays
    /// current and is still re-scored from its stored vectors, and the provider is asked for
    /// nothing.
    Unusable(EmbeddingConfiguration),
    /// A provider is configured, with no embedding model.
    Unsupported,
    NotConfigured,
}

/// One configuration for every organization, read once from the environment:
/// `LLM_PROVIDER`, `LLM_BASE_URL`, `LLM_MODEL`, `LLM_API_KEY`, `LLM_EMBEDDING_MODEL`.
///
/// When `LLM_PROVIDER` is unset, nothing resolves. When it is set, it also selects the adapter
/// ([`Self::adapter`]); there is no fallback provider.
#[derive(Debug, Clone)]
pub struct EnvCredentialResolver {
    config: Option<ProviderConfig>,
}

impl EnvCredentialResolver {
    pub fn from_env() -> Result<Self, ConfigError> {
        Self::from_lookup(env_lookup)
    }

    /// Parses the variables from any source. An unknown provider, a missing model, a missing
    /// key for a provider that needs one, or a base URL that is not an `http` or `https` URL is
    /// an error; the message never contains a value.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        const PROVIDER: &str = "LLM_PROVIDER";
        let Some(provider) = lookup_var(&lookup, PROVIDER) else {
            return Ok(Self { config: None });
        };
        let provider: ProviderKind = provider
            .trim()
            .parse()
            .map_err(|_| ConfigError::Invalid { name: PROVIDER })?;
        let model = require_var(&lookup, "LLM_MODEL")?.trim().to_owned();
        let api_key = if provider.requires_api_key() {
            require_var(&lookup, "LLM_API_KEY")?
        } else {
            lookup_var(&lookup, "LLM_API_KEY").unwrap_or_default()
        };
        let base_url = lookup_var(&lookup, "LLM_BASE_URL")
            .map(|v| parse_base_url(v.trim(), "LLM_BASE_URL"))
            .transpose()?;
        let embedding_model =
            lookup_var(&lookup, "LLM_EMBEDDING_MODEL").map(|v| v.trim().to_owned());
        Ok(Self {
            config: Some(ProviderConfig {
                provider,
                base_url,
                endpoint_source: EndpointSource::Operator,
                model,
                api_key: Secret::new(api_key.trim().to_owned()),
                embedding_model,
                account_generation: None,
            }),
        })
    }
}

impl EnvCredentialResolver {
    /// The configured provider, if any.
    pub fn provider(&self) -> Option<ProviderKind> {
        self.config.as_ref().map(|config| config.provider)
    }

    /// The operator's `LLM_BASE_URL`, if set.
    pub fn base_url(&self) -> Option<&str> {
        self.config.as_ref()?.base_url.as_deref()
    }

    /// The adapter for `LLM_PROVIDER`, to install in the gateway. `None` when it is unset.
    pub fn adapter(&self, http: &ProviderHttp) -> Option<Arc<dyn LlmProvider>> {
        self.provider().map(|kind| adapter_for(kind, http))
    }
}

impl CredentialResolver for EnvCredentialResolver {
    fn resolve(
        &self,
        _organization_id: Uuid,
    ) -> BoxFuture<'_, Result<Option<ProviderConfig>, LlmError>> {
        let config = self.config.clone();
        Box::pin(async move { Ok(config) })
    }
}

/// Fixed configurations for tests: one default and optional per-organization entries.
#[derive(Debug, Clone, Default)]
pub struct StaticCredentialResolver {
    default: Option<ProviderConfig>,
    organizations: HashMap<Uuid, ProviderConfig>,
}

impl StaticCredentialResolver {
    /// Resolves nothing for any organization.
    pub fn none() -> Self {
        Self::default()
    }

    /// Resolves `config` for every organization.
    pub fn new(config: ProviderConfig) -> Self {
        Self {
            default: Some(config),
            organizations: HashMap::new(),
        }
    }

    /// Resolves `config` for `organization_id`, overriding the default.
    pub fn with_organization(mut self, organization_id: Uuid, config: ProviderConfig) -> Self {
        self.organizations.insert(organization_id, config);
        self
    }
}

impl CredentialResolver for StaticCredentialResolver {
    fn resolve(
        &self,
        organization_id: Uuid,
    ) -> BoxFuture<'_, Result<Option<ProviderConfig>, LlmError>> {
        let config = self
            .organizations
            .get(&organization_id)
            .or(self.default.as_ref())
            .cloned();
        Box::pin(async move { Ok(config) })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn lookup(vars: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let vars: HashMap<String, String> = vars
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |name| vars.get(name).cloned()
    }

    #[tokio::test]
    async fn env_resolver_reads_one_configuration_for_every_organization() {
        let resolver = EnvCredentialResolver::from_lookup(lookup(&[
            ("LLM_PROVIDER", "openai-compatible"),
            ("LLM_BASE_URL", "http://127.0.0.1:9/v1"),
            ("LLM_MODEL", "m-1"),
            ("LLM_API_KEY", "sk-planted-key"),
            ("LLM_EMBEDDING_MODEL", "e-1"),
        ]))
        .unwrap();
        let config = resolver.resolve(Uuid::new_v4()).await.unwrap().unwrap();
        assert_eq!(config.provider, ProviderKind::OpenAiCompatible);
        assert_eq!(config.model, "m-1");
        assert_eq!(config.embedding_model.as_deref(), Some("e-1"));
        assert_eq!(config.api_key.expose(), "sk-planted-key");
        assert!(!format!("{resolver:?} {config:?}").contains("sk-planted-key"));
        assert_eq!(
            resolver.resolve(Uuid::new_v4()).await.unwrap(),
            Some(config)
        );
    }

    #[tokio::test]
    async fn env_resolver_without_a_provider_resolves_nothing() {
        let resolver = EnvCredentialResolver::from_lookup(lookup(&[])).unwrap();
        assert_eq!(resolver.resolve(Uuid::new_v4()).await.unwrap(), None);
    }

    #[test]
    fn env_resolver_rejects_bad_configuration_without_printing_values() {
        let err = EnvCredentialResolver::from_lookup(lookup(&[("LLM_PROVIDER", "secret-ish")]))
            .unwrap_err();
        assert_eq!(
            err,
            ConfigError::Invalid {
                name: "LLM_PROVIDER"
            }
        );
        assert!(!err.to_string().contains("secret-ish"));
        let err = EnvCredentialResolver::from_lookup(lookup(&[
            ("LLM_PROVIDER", "anthropic"),
            ("LLM_MODEL", "m"),
        ]))
        .unwrap_err();
        assert_eq!(
            err,
            ConfigError::Missing {
                name: "LLM_API_KEY"
            }
        );
        assert!(
            EnvCredentialResolver::from_lookup(lookup(&[
                ("LLM_PROVIDER", "ollama"),
                ("LLM_MODEL", "m"),
            ]))
            .is_ok(),
            "Ollama needs no key"
        );
    }

    #[test]
    fn env_resolver_selects_the_adapter_from_the_provider() {
        let http = ProviderHttp::direct(Arc::new(crate::ai::SystemClock)).unwrap();
        for kind in ProviderKind::ALL {
            let resolver = EnvCredentialResolver::from_lookup(lookup(&[
                ("LLM_PROVIDER", kind.as_str()),
                ("LLM_MODEL", "m"),
                ("LLM_API_KEY", "k"),
            ]))
            .unwrap();
            assert_eq!(resolver.provider(), Some(kind));
            assert_eq!(resolver.adapter(&http).map(|a| a.kind()), Some(kind));
        }
        let unset = EnvCredentialResolver::from_lookup(lookup(&[])).unwrap();
        assert!(unset.adapter(&http).is_none(), "no fallback provider");
    }

    #[test]
    fn env_resolver_rejects_a_base_url_that_is_not_plain_http() {
        let with = |url: &'static str| {
            EnvCredentialResolver::from_lookup(lookup(&[
                ("LLM_PROVIDER", "ollama"),
                ("LLM_MODEL", "m"),
                ("LLM_BASE_URL", url),
            ]))
        };
        for bad in [
            "not a url",
            "ftp://host/v1",
            "https://user:pw@host/v1",
            "https://host/v1?key=planted",
            "https://host/v1#f",
            "file:///etc/passwd",
        ] {
            let err = with(bad).unwrap_err();
            assert_eq!(
                err,
                ConfigError::Invalid {
                    name: "LLM_BASE_URL"
                },
                "{bad}"
            );
            assert!(!err.to_string().contains("planted"));
        }
        let ok = with("http://127.0.0.1:11434/").unwrap();
        assert_eq!(
            ok.config.unwrap().base_url.as_deref(),
            Some("http://127.0.0.1:11434")
        );
    }

    #[tokio::test]
    async fn static_resolver_prefers_the_organization_entry() {
        let config = |model: &str| ProviderConfig {
            endpoint_source: crate::ai::EndpointSource::Operator,
            provider: ProviderKind::Fake,
            base_url: None,
            model: model.to_owned(),
            api_key: Secret::default(),
            embedding_model: None,
            account_generation: None,
        };
        let org = Uuid::new_v4();
        let resolver = StaticCredentialResolver::new(config("default"))
            .with_organization(org, config("special"));
        assert_eq!(
            resolver.resolve(org).await.unwrap().unwrap().model,
            "special"
        );
        assert_eq!(
            resolver
                .resolve(Uuid::new_v4())
                .await
                .unwrap()
                .unwrap()
                .model,
            "default"
        );
        assert_eq!(
            StaticCredentialResolver::none().resolve(org).await.unwrap(),
            None
        );
    }
}
