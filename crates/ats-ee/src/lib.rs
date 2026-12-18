//! Veytor Enterprise Edition modules (Commercial License — see crates/ats-ee/LICENSE).
//!
//! The `veytor-ee` binary composes these modules with the Community crates. No Community crate
//! depends on this one (ADR 0003 §5).

pub mod compliance;
pub mod pii;

use std::sync::Arc;

use ats_core::extensions::{Edition, Extensions};

/// The Enterprise [`Extensions`]: the external-client PII masker (spec §9.1) and the compliance
/// export packs (spec §7.9). SSO joins it in its slice.
pub fn extensions() -> Extensions {
    Extensions {
        edition: Edition::Enterprise,
        pii_masker: Arc::new(pii::ExternalClientMasker),
        compliance_exporter: Arc::new(compliance::EnterpriseExporter::from_env()),
        code_channel: Arc::new(ats_core::identity::UnavailableCodeChannel),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_the_enterprise_edition() {
        let extensions = extensions();
        assert_eq!(extensions.edition, Edition::Enterprise);
        assert_eq!(
            extensions.edition.product_name(),
            "Veytor Enterprise Edition"
        );
        assert_eq!(
            format!("{:?}", extensions.pii_masker),
            "ExternalClientMasker"
        );
    }
}
