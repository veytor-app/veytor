//! The license gate seam (ADR 0003 §5, amendment A3; `docs/specs/enterprise-license.md`).
//!
//! The Community Edition defines the types and the [`LicenseGate`] trait; its own gate,
//! [`CommunityLicenseGate`], answers `community_build` and allows nothing. The Enterprise gate
//! lives in the commercial crate.

use std::fmt;
use std::sync::Arc;

use jiff::{SignedDuration, Timestamp};
use uuid::Uuid;

use super::Edition;
use crate::ids::OrganizationId;

/// How close to `expires_at` a valid license reports that it expires soon (spec §6.4).
const EXPIRES_SOON: SignedDuration = SignedDuration::from_hours(30 * 24);

/// An Enterprise module a license can enable, in the order of spec §6.5.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EnterpriseModule {
    SsoSaml,
    WhiteLabelRpo,
    OutcomeLedger,
    EnterpriseCountryPacks,
    AdvancedComplianceExports,
}

impl EnterpriseModule {
    pub const ALL: [Self; 5] = [
        Self::SsoSaml,
        Self::WhiteLabelRpo,
        Self::OutcomeLedger,
        Self::EnterpriseCountryPacks,
        Self::AdvancedComplianceExports,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::SsoSaml => "sso_saml",
            Self::WhiteLabelRpo => "white_label_rpo",
            Self::OutcomeLedger => "outcome_ledger",
            Self::EnterpriseCountryPacks => "enterprise_country_packs",
            Self::AdvancedComplianceExports => "advanced_compliance_exports",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|module| module.as_str() == value)
    }
}

/// What an Enterprise feature needs: one module, or the base (only a valid license).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EnterpriseFeature {
    Base,
    Module(EnterpriseModule),
}

/// An organization's license state at one instant (spec §6.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LicenseState {
    CommunityBuild,
    Absent,
    Valid,
    Expired,
}

/// The verified fields of the license that applies to an organization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LicenseDetails {
    pub license_id: Uuid,
    pub licensee: String,
    pub tier: String,
    pub max_seats: u32,
    pub issued_at: Timestamp,
    pub expires_at: Timestamp,
    /// The known modules, in the order of [`EnterpriseModule::ALL`].
    pub enabled_modules: Vec<EnterpriseModule>,
    /// Module names this version does not know, sorted.
    pub unsupported_modules: Vec<String>,
    /// Whether a test key signed the license.
    pub test_license: bool,
}

/// Why a configured key was rejected (spec §6.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RejectReason {
    Malformed,
    BadSignature,
    InvalidPayload,
}

impl RejectReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Malformed => "malformed",
            Self::BadSignature => "bad_signature",
            Self::InvalidPayload => "invalid_payload",
        }
    }
}

/// A rejected key: its 1-based position in the configured list and the reason. Install-wide.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RejectedKey {
    pub position: usize,
    pub reason: RejectReason,
}

/// What the gate says of one organization at one instant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LicenseStatus {
    pub state: LicenseState,
    /// `None` for `community_build` and `absent`.
    pub license: Option<Arc<LicenseDetails>>,
    pub rejected_keys: Arc<[RejectedKey]>,
    at: Timestamp,
}

impl LicenseStatus {
    /// The status of a Community build.
    pub fn community_build(at: Timestamp) -> Self {
        Self {
            state: LicenseState::CommunityBuild,
            license: None,
            rejected_keys: Arc::from([]),
            at,
        }
    }

    /// The status of an Enterprise build at `at`: `license` is the one that applies to the
    /// organization, if any. It is `expired` from `expires_at` on.
    pub fn enterprise(
        license: Option<Arc<LicenseDetails>>,
        rejected_keys: Arc<[RejectedKey]>,
        at: Timestamp,
    ) -> Self {
        let state = match &license {
            None => LicenseState::Absent,
            Some(license) if at < license.expires_at => LicenseState::Valid,
            Some(_) => LicenseState::Expired,
        };
        Self {
            state,
            license,
            rejected_keys,
            at,
        }
    }

    /// The instant the status was read at.
    pub fn at(&self) -> Timestamp {
        self.at
    }

    /// `enterprise` only while the license is valid (spec §6.4).
    pub fn effective_edition(&self) -> Edition {
        match self.state {
            LicenseState::Valid => Edition::Enterprise,
            _ => Edition::Community,
        }
    }

    /// The modules allowed at this instant.
    pub fn active_modules(&self) -> &[EnterpriseModule] {
        match (&self.license, self.state) {
            (Some(license), LicenseState::Valid) => &license.enabled_modules,
            _ => &[],
        }
    }

    pub fn allows(&self, feature: EnterpriseFeature) -> bool {
        self.state == LicenseState::Valid
            && match feature {
                EnterpriseFeature::Base => true,
                EnterpriseFeature::Module(module) => self.active_modules().contains(&module),
            }
    }

    /// Whether a valid license expires within 30 days of this instant.
    pub fn expires_soon(&self) -> bool {
        self.state == LicenseState::Valid
            && self
                .license
                .as_ref()
                .is_some_and(|license| license.expires_at.duration_since(self.at) <= EXPIRES_SOON)
    }
}

/// Decides what an organization's license unlocks. `now` comes from the injectable clock.
pub trait LicenseGate: fmt::Debug + Send + Sync {
    fn status(&self, organization: OrganizationId, now: Timestamp) -> LicenseStatus;

    fn allows(
        &self,
        organization: OrganizationId,
        feature: EnterpriseFeature,
        now: Timestamp,
    ) -> bool {
        self.status(organization, now).allows(feature)
    }

    /// Whether any organization of the install has a valid license at `now`. It names none
    /// (spec §6.4, `GET /v1/edition`).
    fn any_valid(&self, now: Timestamp) -> bool;

    /// Logs what was read at startup (spec §6.6).
    fn log_startup_events(&self);
}

/// The Community gate: there is no license, and nothing is allowed.
#[derive(Debug, Clone, Copy, Default)]
pub struct CommunityLicenseGate;

impl LicenseGate for CommunityLicenseGate {
    fn any_valid(&self, _now: Timestamp) -> bool {
        false
    }

    fn status(&self, _: OrganizationId, now: Timestamp) -> LicenseStatus {
        LicenseStatus::community_build(now)
    }

    fn log_startup_events(&self) {
        // Only the presence of the variable is looked at; its value is never read.
        if std::env::var_os("VEYTOR_LICENSE_KEY").is_some() {
            tracing::info!(
                event = "license.ignored",
                "VEYTOR_LICENSE_KEY is set; license keys apply to the Enterprise build only"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(instant: &str) -> Timestamp {
        instant.parse().expect("a test instant")
    }

    fn license(expires_at: &str) -> Arc<LicenseDetails> {
        Arc::new(LicenseDetails {
            license_id: Uuid::nil(),
            licensee: "Acme".to_owned(),
            tier: "enterprise".to_owned(),
            max_seats: 10,
            issued_at: at("2026-01-01T00:00:00Z"),
            expires_at: at(expires_at),
            enabled_modules: vec![EnterpriseModule::WhiteLabelRpo],
            unsupported_modules: Vec::new(),
            test_license: false,
        })
    }

    #[test]
    fn the_community_gate_allows_nothing() {
        let now = at("2026-12-01T00:00:00Z");
        let organization = OrganizationId::new();
        let status = CommunityLicenseGate.status(organization, now);
        assert_eq!(status.state, LicenseState::CommunityBuild);
        assert_eq!(status.effective_edition(), Edition::Community);
        assert!(status.active_modules().is_empty());
        for feature in EnterpriseModule::ALL
            .into_iter()
            .map(EnterpriseFeature::Module)
            .chain([EnterpriseFeature::Base])
        {
            assert!(!CommunityLicenseGate.allows(organization, feature, now));
        }
    }

    #[test]
    fn a_license_is_valid_until_the_instant_it_expires() {
        let expires = "2027-01-01T00:00:00Z";
        let status =
            |now| LicenseStatus::enterprise(Some(license(expires)), Arc::from([]), at(now));
        let valid = status("2026-12-31T23:59:59Z");
        assert_eq!(valid.state, LicenseState::Valid);
        assert!(valid.allows(EnterpriseFeature::Base));
        assert!(valid.allows(EnterpriseFeature::Module(EnterpriseModule::WhiteLabelRpo)));
        assert!(!valid.allows(EnterpriseFeature::Module(EnterpriseModule::SsoSaml)));
        let expired = status(expires);
        assert_eq!(expired.state, LicenseState::Expired);
        assert_eq!(expired.effective_edition(), Edition::Community);
        assert!(expired.active_modules().is_empty());
        assert!(!expired.allows(EnterpriseFeature::Base));
    }

    #[test]
    fn expires_soon_covers_the_last_thirty_days() {
        let expires = "2027-01-31T00:00:00Z";
        let soon = |now| {
            LicenseStatus::enterprise(Some(license(expires)), Arc::from([]), at(now)).expires_soon()
        };
        assert!(!soon("2026-12-31T23:59:59Z"));
        assert!(soon("2027-01-01T00:00:00Z"));
        assert!(!soon(expires));
    }
}
