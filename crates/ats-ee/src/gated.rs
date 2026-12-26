//! The license check in front of each Enterprise [`ats_core::extensions::Extensions`]
//! implementation (spec enterprise-license §6.5): without its module an implementation answers as
//! the Community one does.

use std::fmt;
use std::sync::Arc;

use ats_core::ai::BoxFuture;
use ats_core::extensions::compliance::{
    ComplianceError, ComplianceExportRequest, ComplianceExporter, PreparedComplianceExport,
};
use ats_core::extensions::license::{EnterpriseFeature, EnterpriseModule, LicenseGate};
use ats_core::extensions::sso::{
    AuthorizationEndpoint, CodeExchange, DiscoveryError, DiscoveryMode, ExchangeError, SsoProvider,
    VerifiedIdentity,
};
use ats_core::ids::OrganizationId;
use jiff::Timestamp;

/// Every Enterprise implementation in `Extensions`, by field name, with what a license must allow
/// for it to act. The PII masker stays composed whatever the license says (spec §6.4): without
/// `white_label_rpo` there is no `client_reviewer` for it to mask. This build composes no
/// scheduled Enterprise job.
pub const REGISTRY: [(&str, EnterpriseFeature); 3] = [
    (
        "pii_masker",
        EnterpriseFeature::Module(EnterpriseModule::WhiteLabelRpo),
    ),
    (
        "compliance_exporter",
        EnterpriseFeature::Module(EnterpriseModule::AdvancedComplianceExports),
    ),
    (
        "sso_provider",
        EnterpriseFeature::Module(EnterpriseModule::SsoSaml),
    ),
];

/// An implementation that acts only while the license allows its module.
pub struct Licensed<T> {
    inner: T,
    gate: Arc<dyn LicenseGate>,
}

impl<T> Licensed<T> {
    pub fn new(inner: T, gate: Arc<dyn LicenseGate>) -> Self {
        Self { inner, gate }
    }

    fn allows(
        &self,
        module: EnterpriseModule,
        organization: OrganizationId,
        at: Timestamp,
    ) -> bool {
        self.gate
            .allows(organization, EnterpriseFeature::Module(module), at)
    }
}

impl<T: fmt::Debug> fmt::Debug for Licensed<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Licensed").field(&self.inner).finish()
    }
}

impl<T: ComplianceExporter> ComplianceExporter for Licensed<T> {
    fn log_startup_warnings(&self) {
        self.inner.log_startup_warnings();
    }

    fn available(&self, organization: OrganizationId, now: Timestamp) -> bool {
        self.allows(
            EnterpriseModule::AdvancedComplianceExports,
            organization,
            now,
        ) && self.inner.available(organization, now)
    }

    fn prepare(
        &self,
        request: ComplianceExportRequest,
    ) -> BoxFuture<'_, Result<Box<dyn PreparedComplianceExport + '_>, ComplianceError>> {
        self.inner.prepare(request)
    }
}

impl<T: SsoProvider> SsoProvider for Licensed<T> {
    fn allows_private_issuers(&self) -> bool {
        self.inner.allows_private_issuers()
    }

    fn log_startup_warnings(&self) {
        self.inner.log_startup_warnings();
    }

    fn available(&self, organization: OrganizationId, now: Timestamp) -> bool {
        self.allows(EnterpriseModule::SsoSaml, organization, now)
            && self.inner.available(organization, now)
    }

    fn discover<'a>(
        &'a self,
        issuer: &'a str,
        mode: DiscoveryMode,
        now: Timestamp,
    ) -> BoxFuture<'a, Result<AuthorizationEndpoint, DiscoveryError>> {
        self.inner.discover(issuer, mode, now)
    }

    fn exchange<'a>(
        &'a self,
        request: CodeExchange<'a>,
    ) -> BoxFuture<'a, Result<VerifiedIdentity, ExchangeError>> {
        self.inner.exchange(request)
    }
}
