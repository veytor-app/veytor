//! Veytor Enterprise Edition modules (Commercial License — see crates/ats-ee/LICENSE).
//!
//! The `veytor-ee` binary composes these modules with the Community crates. No Community crate
//! depends on this one (ADR 0003 §5).

pub mod compliance;
pub mod license;
pub mod pii;
pub mod sso;

use std::sync::Arc;

use ats_core::extensions::{Edition, Extensions};
use ats_core::secret::Secret;

/// The Enterprise [`Extensions`]: the external-client PII masker (spec §9.1), the compliance
/// export packs (spec §7.9), the OIDC sign-in provider (spec §9.2), and the license gate over the
/// keys of `VEYTOR_LICENSE_KEY`, verified against `trusted`, which each binary's `main` chooses
/// (enterprise license spec §6.1).
pub fn extensions(trusted: &[license::PublicKey]) -> Result<Extensions, sso::SsoSetupError> {
    let keys = Secret::new(
        std::env::var_os("VEYTOR_LICENSE_KEY")
            .map(|value| value.to_string_lossy().into_owned())
            .unwrap_or_default(),
    );
    Ok(Extensions {
        edition: Edition::Enterprise,
        pii_masker: Arc::new(pii::ExternalClientMasker),
        compliance_exporter: Arc::new(compliance::EnterpriseExporter::from_env()),
        sso_provider: Some(Arc::new(sso::OidcProvider::from_env()?)),
        code_channel: Arc::new(ats_core::identity::UnavailableCodeChannel),
        license: Arc::new(license::gate::EnterpriseLicenseGate::new(
            keys.expose(),
            trusted,
        )),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_the_enterprise_edition() {
        let extensions = extensions(&license::keys::production())
            .expect("the Enterprise extensions are configured");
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
