//! The Enterprise [`LicenseGate`]: the keys read once at startup (spec §6.3 and §6.6).

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use ats_core::extensions::license::{LicenseGate, LicenseState, LicenseStatus, RejectedKey};
use ats_core::ids::OrganizationId;
use jiff::Timestamp;

use super::{License, PublicKey, verify};

/// Entries beyond this many are logged and ignored (spec §5.1).
const MAX_KEYS: usize = 64;

/// The license that applies to one organization.
#[derive(Debug)]
struct Applying {
    license: License,
    expiry_logged: AtomicBool,
}

/// What the configured keys unlock. It holds verified payloads and rejection codes, never a
/// key's text.
#[derive(Debug)]
pub struct EnterpriseLicenseGate {
    applying: HashMap<OrganizationId, Applying>,
    verified: Vec<License>,
    rejected: Arc<[RejectedKey]>,
    ignored: usize,
    trusts_test_key: bool,
}

impl EnterpriseLicenseGate {
    /// Reads `keys`, the comma-separated value of the license variable. A position is the
    /// 1-based place of the entry between the commas.
    pub fn new(keys: &str, trusted: &[PublicKey]) -> Self {
        let mut verified = Vec::new();
        let mut rejected = Vec::new();
        let mut entries = keys
            .split(',')
            .map(str::trim)
            .enumerate()
            .filter(|(_, entry)| !entry.is_empty());
        for (index, entry) in entries.by_ref().take(MAX_KEYS) {
            match verify(entry, trusted) {
                Ok(license) => verified.push(license),
                Err(error) => rejected.push(RejectedKey {
                    position: index + 1,
                    reason: error.0,
                }),
            }
        }
        let ignored = entries.count();
        let mut selected: HashMap<OrganizationId, &License> = HashMap::new();
        for license in &verified {
            let order = |license: &License| {
                let details = &license.details;
                (details.expires_at, details.issued_at, details.license_id)
            };
            let current = selected.entry(license.organization_id).or_insert(license);
            if order(license) > order(current) {
                *current = license;
            }
        }
        let applying = selected
            .into_iter()
            .map(|(organization, license)| {
                let applying = Applying {
                    license: license.clone(),
                    expiry_logged: AtomicBool::new(false),
                };
                (organization, applying)
            })
            .collect();
        Self {
            applying,
            verified,
            rejected: rejected.into(),
            ignored,
            trusts_test_key: trusted.iter().any(PublicKey::is_test),
        }
    }
}

impl LicenseGate for EnterpriseLicenseGate {
    fn any_valid(&self, now: Timestamp) -> bool {
        self.applying
            .values()
            .any(|applying| now < applying.license.details.expires_at)
    }

    fn status(&self, organization: OrganizationId, now: Timestamp) -> LicenseStatus {
        let applying = self.applying.get(&organization);
        let status = LicenseStatus::enterprise(
            applying.map(|applying| applying.license.details.clone()),
            self.rejected.clone(),
            now,
        );
        if let Some(applying) = applying
            && status.state == LicenseState::Expired
            && !applying.expiry_logged.swap(true, Ordering::Relaxed)
        {
            tracing::warn!(
                event = "license.expired",
                license_id = %applying.license.details.license_id,
                organization_id = %organization,
                "a license expired"
            );
        }
        status
    }

    fn log_startup_events(&self) {
        if self.trusts_test_key {
            tracing::warn!(
                event = "license.test_keys_trusted",
                "this server trusts the test license key and is not for production"
            );
        }
        for license in &self.verified {
            let details = &license.details;
            let modules: Vec<&str> = details
                .enabled_modules
                .iter()
                .map(|module| module.as_str())
                .chain(details.unsupported_modules.iter().map(String::as_str))
                .collect();
            tracing::info!(
                event = "license.loaded",
                license_id = %details.license_id,
                org_id = %license.organization_id,
                tier = %details.tier,
                expires_at = %details.expires_at,
                modules = ?modules,
                "license loaded"
            );
        }
        for key in self.rejected.iter() {
            tracing::warn!(
                event = "license.rejected",
                position = key.position,
                reason = key.reason.as_str(),
                "license key rejected"
            );
        }
        if self.ignored > 0 {
            tracing::warn!(
                event = "license.ignored",
                ignored = self.ignored,
                "license keys beyond the 64th are ignored"
            );
        }
    }
}
