//! The embedding configuration digest (ADR 0012 section 2; ADR 0016 A4): one definition for every
//! stored vector, so two vectors are compared only when one configuration produced both.

use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::ai::{ProviderConfig, ProviderKind};
use crate::privacy::ai_audit::canonical_inputs;

/// The non-secret parts of an organization's embedding configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmbeddingConfiguration {
    pub provider: ProviderKind,
    /// The configured model label.
    pub model: String,
    /// The configured base URL; `None` for the provider's default.
    pub endpoint: Option<String>,
    /// See [`ProviderConfig::account_generation`].
    pub account_generation: Option<Uuid>,
}

impl EmbeddingConfiguration {
    /// The embedding side of `config`; `None` when it names no embedding model.
    pub fn of(config: &ProviderConfig) -> Option<Self> {
        Some(Self {
            provider: config.provider,
            model: config.embedding_model.clone()?,
            endpoint: config.base_url.clone(),
            account_generation: config.account_generation,
        })
    }

    /// The digest of vectors of `dimensions` values under this configuration.
    pub fn digest(&self, dimensions: usize) -> String {
        embedding_config_digest(
            self.provider,
            &self.model,
            dimensions,
            self.endpoint.as_deref(),
            self.account_generation,
        )
    }
}

/// SHA-256, in hex, over a versioned, length-prefixed encoding of the provider, the model, the
/// dimensions, the endpoint, and the account generation.
pub fn embedding_config_digest(
    provider: ProviderKind,
    model: &str,
    dimensions: usize,
    endpoint: Option<&str>,
    account_generation: Option<Uuid>,
) -> String {
    let dimensions = dimensions.to_string();
    let generation = account_generation.map_or_else(String::new, |id| id.to_string());
    let encoded = canonical_inputs([
        ("version", "veytor.embedding-config.v3"),
        ("provider", provider.as_str()),
        ("model", model),
        ("dimensions", dimensions.as_str()),
        ("endpoint", endpoint.unwrap_or_default()),
        ("account_generation", generation.as_str()),
    ]);
    Sha256::digest(encoded)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    /// Stored next to every vector, so the encoding and its tag (ADR 0012 section 2) are fixed.
    /// The expected value was computed outside this function.
    #[test]
    fn the_digest_has_the_recorded_encoding() {
        let digest = embedding_config_digest(
            ProviderKind::OpenAiCompatible,
            "model-a",
            768,
            Some("https://llm.test/v1"),
            Some(Uuid::from_u128(1)),
        );
        assert_eq!(
            digest,
            "224f685b492bb2c2f608465a2bb408b04183a3330e13eece6bf7ca03182cb4f0"
        );
    }

    fn configuration() -> impl Strategy<Value = (EmbeddingConfiguration, usize)> {
        (
            prop::sample::select(ProviderKind::ALL.to_vec()),
            "[a-z0-9-]{1,8}",
            prop::option::of("https://[a-z]{1,8}\\.test(/[a-z]{1,4})?"),
            prop::option::of(any::<u128>().prop_map(Uuid::from_u128)),
            1_usize..4096,
        )
            .prop_map(
                |(provider, model, endpoint, account_generation, dimensions)| {
                    (
                        EmbeddingConfiguration {
                            provider,
                            model,
                            endpoint,
                            account_generation,
                        },
                        dimensions,
                    )
                },
            )
    }

    proptest! {
        #[test]
        fn the_digest_is_equal_exactly_when_every_part_is(
            a in configuration(),
            b in configuration(),
        ) {
            prop_assert_eq!(a.0.digest(a.1), a.0.clone().digest(a.1));
            prop_assert_eq!(a.0.digest(a.1) == b.0.digest(b.1), a == b);
        }

        #[test]
        fn each_part_alone_changes_the_digest((base, dimensions) in configuration()) {
            let digest = base.digest(dimensions);
            prop_assert_ne!(&digest, &base.digest(dimensions + 1));
            let mut other = base.clone();
            other.model.push('x');
            prop_assert_ne!(&digest, &other.digest(dimensions));
            let mut other = base.clone();
            other.endpoint = Some(format!("{}/x", other.endpoint.unwrap_or_default()));
            prop_assert_ne!(&digest, &other.digest(dimensions));
            let mut other = base;
            other.account_generation = Some(Uuid::from_u128(
                other.account_generation.map_or(0, |id| id.as_u128().wrapping_add(1)),
            ));
            prop_assert_ne!(&digest, &other.digest(dimensions));
        }
    }
}
