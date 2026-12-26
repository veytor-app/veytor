//! The compliance export seam (consent and privacy spec §7.9; ADR 0004 §8).
//!
//! `POST /v1/compliance-exports` is one route in both builds. It checks the permission and
//! prepares the export before counting an `eu_ai_act` run toward the verification limit. It then
//! opens the [`TenantTx`] to assemble the pack. [`CommunityExporter`] refuses
//! with [`ComplianceError::EnterpriseFeature`]. The Enterprise implementation only assembles a
//! [`ComplianceDocument`] from the data of [`crate::privacy::reports`] and runs no SQL of its own.

use std::fmt;
use std::fs::File;
use std::time::Duration;

use crate::ai::BoxFuture;
use crate::db::DbError;
use crate::ids::OrganizationId;
use crate::privacy::reports::{Verification, Window};
use crate::tenancy::TenantTx;

/// The packs a build can export. `fcra` moves to the background check epic (decision Q2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pack {
    /// The data protection officer's pack.
    Dpo,
    /// The EU AI Act pack.
    EuAiAct,
}

impl Pack {
    /// Every pack, in a fixed order.
    pub const ALL: [Self; 2] = [Self::Dpo, Self::EuAiAct];

    /// The value of `pack` in a request: `dpo` or `eu_ai_act`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dpo => "dpo",
            Self::EuAiAct => "eu_ai_act",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|pack| pack.as_str() == value)
    }
}

/// What to export.
#[derive(Debug, Clone)]
pub struct ComplianceExportRequest {
    pub pack: Pack,
    /// The period and, optionally, the one business unit it covers.
    pub window: Window,
    /// The time of the export, from the injectable clock.
    pub now: jiff::Timestamp,
    /// Who runs the chain verification of an `eu_ai_act` pack.
    pub verification: Verification,
}

/// A complete JSON pack in a private anonymous spool, rewound for reading.
#[derive(Debug)]
pub struct ComplianceDocument {
    // Close the file before the reservation releases its bytes.
    pub file: File,
    pub byte_len: u64,
    pub download_timeout: Duration,
    _reservation: Box<dyn Send + fmt::Debug>,
}

impl ComplianceDocument {
    pub fn new(
        file: File,
        byte_len: u64,
        download_timeout: Duration,
        reservation: impl Send + fmt::Debug + 'static,
    ) -> Self {
        Self {
            file,
            byte_len,
            download_timeout,
            _reservation: Box::new(reservation),
        }
    }
}

/// Why a pack was not exported.
#[derive(Debug, thiserror::Error)]
pub enum ComplianceError {
    /// This build does not export packs (`403 enterprise-feature`).
    #[error("compliance export packs are an Enterprise feature")]
    EnterpriseFeature,
    /// The server has no export volume: a setting of it is missing or invalid.
    #[error("compliance export storage is not configured")]
    NotConfigured,
    /// The configured spool volume cannot accommodate this export.
    #[error("compliance export storage capacity is unavailable")]
    Capacity,
    #[error(transparent)]
    Database(#[from] DbError),
    #[error(transparent)]
    Serialization(#[from] serde_json::Error),
    #[error(transparent)]
    Write(#[from] std::io::Error),
}

/// Exports a compliance pack from the data the transaction's organization holds.
pub trait ComplianceExporter: Send + Sync + fmt::Debug {
    /// Logs the warnings this exporter wants at API start, such as a missing setting.
    fn log_startup_warnings(&self) {}

    /// Whether this build exports packs for `organization` at `now`. The route checks it before
    /// it counts a run toward the verification limit.
    fn available(&self, organization: OrganizationId, now: jiff::Timestamp) -> bool;

    /// Prepare the output before the caller charges quota or opens the report transaction.
    fn prepare(
        &self,
        request: ComplianceExportRequest,
    ) -> BoxFuture<'_, Result<Box<dyn PreparedComplianceExport + '_>, ComplianceError>>;
}

/// An export with its output ready for report assembly.
pub trait PreparedComplianceExport: Send {
    /// Assemble the pack through the caller's repeatable-read transaction.
    fn export<'a>(
        self: Box<Self>,
        tx: &'a mut TenantTx,
    ) -> BoxFuture<'a, Result<ComplianceDocument, ComplianceError>>
    where
        Self: 'a;
}

/// The Community exporter: no pack.
#[derive(Debug, Clone, Copy, Default)]
pub struct CommunityExporter;

impl ComplianceExporter for CommunityExporter {
    fn available(&self, _organization: OrganizationId, _now: jiff::Timestamp) -> bool {
        false
    }

    fn prepare(
        &self,
        _request: ComplianceExportRequest,
    ) -> BoxFuture<'_, Result<Box<dyn PreparedComplianceExport + '_>, ComplianceError>> {
        Box::pin(async { Err(ComplianceError::EnterpriseFeature) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packs_round_trip_and_fcra_is_not_one() {
        for pack in Pack::ALL {
            assert_eq!(Pack::parse(pack.as_str()), Some(pack));
        }
        assert_eq!(Pack::parse("fcra"), None);
        assert_eq!(Pack::parse("DPO"), None);
        assert_eq!(Pack::parse(""), None);
    }

    #[test]
    fn the_community_exporter_is_not_available() {
        assert!(!CommunityExporter.available(OrganizationId::new(), jiff::Timestamp::UNIX_EPOCH));
    }
}
