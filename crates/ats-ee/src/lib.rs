//! Veytor Enterprise Edition modules (Commercial License — see crates/ats-ee/LICENSE).
//!
//! The `veytor-ee` binary composes these modules with the Community crates. No Community crate
//! depends on this one (ADR 0003 §5).

pub mod compliance;
pub mod pii;
pub mod sso;

use std::sync::Arc;

use ats_core::extensions::{Edition, Extensions};

/// The Enterprise [`Extensions`]: the external-client PII masker (spec §9.1), the compliance
/// export packs (spec §7.9), and the OIDC sign-in provider (spec §9.2).
pub fn extensions() -> Result<Extensions, sso::SsoSetupError> {
    Ok(Extensions {
        edition: Edition::Enterprise,
        pii_masker: Arc::new(pii::ExternalClientMasker),
        compliance_exporter: Arc::new(compliance::EnterpriseExporter::from_env()),
        code_channel: Arc::new(ats_core::identity::UnavailableCodeChannel),
        sso_provider: Some(Arc::new(sso::OidcProvider::from_env()?)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_the_enterprise_edition() {
        let extensions = extensions().expect("the Enterprise extensions are configured");
        assert_eq!(extensions.edition, Edition::Enterprise);
        assert_eq!(
            extensions.edition.product_name(),
            "Veytor Enterprise Edition"
        );
        assert_eq!(
            format!("{:?}", extensions.pii_masker),
            "ExternalClientMasker"
        );
        assert!(extensions.sso_provider.is_some());
    }
}
