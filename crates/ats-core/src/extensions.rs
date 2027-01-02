//! The edition-specific parts of a build (ADR 0003 §5).
//!
//! A binary passes one [`Extensions`] value to the shared command-line entry of `ats-api`: the
//! Community binary passes [`Extensions::community`], and the Enterprise binary builds its own
//! value. Every route is defined once and behaves according to this value, so both builds serve
//! one API contract. The extension traits join this value in their slices: PII masking
//! ([`pii::PiiMasker`]), compliance export packs ([`compliance::ComplianceExporter`]), and OIDC
//! sign-in ([`sso::SsoProvider`]).

pub mod compliance;
pub mod interviewer;
pub mod license;
pub mod onboarding;
pub mod pii;
pub mod sso;

use std::fmt;
use std::sync::Arc;

use crate::identity::{CodeChannel, UnavailableCodeChannel};
use compliance::{CommunityExporter, ComplianceExporter};
use license::{CommunityLicenseGate, LicenseGate};
use onboarding::{CommunityOnboarding, Onboarding};
use pii::{CommunityMasker, PiiMasker};

/// The build's edition, reported as `edition` in `Me`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Edition {
    Community,
    Enterprise,
}

impl Edition {
    /// `community` or `enterprise`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Community => "community",
            Self::Enterprise => "enterprise",
        }
    }

    /// The product name, for the startup log.
    pub fn product_name(self) -> &'static str {
        match self {
            Self::Community => "Veytor Community Edition",
            Self::Enterprise => "Veytor Enterprise Edition",
        }
    }
}

/// The implementations a binary composes.
#[derive(Clone)]
pub struct Extensions {
    pub edition: Edition,
    /// Masks the PII of people shown in a business unit (spec §9.1).
    pub pii_masker: Arc<dyn PiiMasker>,
    /// Exports the compliance packs (spec §7.9).
    pub compliance_exporter: Arc<dyn ComplianceExporter>,
    /// Absent in the Community edition.
    pub sso_provider: Option<Arc<dyn sso::SsoProvider>>,
    /// Sends one-time codes and phone notices (ADR 0010 section 5).
    pub code_channel: Arc<dyn CodeChannel>,
    /// What each organization's license unlocks (spec enterprise-license §6).
    pub license: Arc<dyn LicenseGate>,
    /// Starts onboarding for an accepted offer (offers spec §7.9).
    pub onboarding: Arc<dyn Onboarding>,
    pub interviewer: Arc<dyn interviewer::AiInterviewer>,
}

impl Extensions {
    /// Logs the startup warnings of the composed edition extensions.
    pub fn log_startup_warnings(&self) {
        self.compliance_exporter.log_startup_warnings();
        if let Some(provider) = &self.sso_provider {
            provider.log_startup_warnings();
        }
        self.license.log_startup_events();
    }

    /// The Community Edition: no PII is masked, as no role that triggers masking can be granted.
    pub fn community() -> Self {
        Self {
            edition: Edition::Community,
            pii_masker: Arc::new(CommunityMasker),
            compliance_exporter: Arc::new(CommunityExporter),
            sso_provider: None,
            code_channel: Arc::new(UnavailableCodeChannel),
            license: Arc::new(CommunityLicenseGate),
            onboarding: Arc::new(CommunityOnboarding),
            interviewer: Arc::new(interviewer::CommunityInterviewer),
        }
    }
}

impl fmt::Debug for Extensions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Extensions")
            .field("edition", &self.edition)
            .field("pii_masker", &self.pii_masker)
            .field("compliance_exporter", &self.compliance_exporter)
            .field("code_channel", &self.code_channel)
            .field("license", &self.license)
            .field("onboarding", &self.onboarding)
            .field("interviewer", &self.interviewer)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_community_value_reports_the_community_edition() {
        let extensions = Extensions::community();
        assert_eq!(extensions.edition.as_str(), "community");
        assert_eq!(extensions.edition.product_name(), crate::edition_name());
        assert_eq!(
            format!("{extensions:?}"),
            "Extensions { edition: Community, pii_masker: CommunityMasker, \
             compliance_exporter: CommunityExporter, \
             code_channel: UnavailableCodeChannel, license: CommunityLicenseGate, \
             onboarding: CommunityOnboarding, interviewer: CommunityInterviewer }"
        );
    }
}
