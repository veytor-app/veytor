//! The license status of the caller's organization (enterprise license spec §7.2). Both
//! editions serve it: the Community build answers `community_build`.

use ats_core::auth::permissions::OrgPermission;
use ats_core::extensions::license::{
    EnterpriseModule, LicenseState, RejectReason, RejectedKey,
};
use ats_core::repo;
use axum::Json;
use axum::extract::State;
use axum::http::HeaderValue;
use axum::http::header::CACHE_CONTROL;
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::AuthContext;
use crate::error::{ApiError, ProblemDetails};
use crate::routes::auth::EditionName;
use crate::routes::roles::edition_name;

/// An Enterprise module a license can enable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[schema(as = EnterpriseModule)]
#[serde(rename_all = "snake_case")]
pub enum ModuleName {
    SsoSaml,
    WhiteLabelRpo,
    OutcomeLedger,
    EnterpriseCountryPacks,
    AdvancedComplianceExports,
}

pub(crate) fn module_names(modules: &[EnterpriseModule]) -> Vec<ModuleName> {
    modules
        .iter()
        .map(|module| match module {
            EnterpriseModule::SsoSaml => ModuleName::SsoSaml,
            EnterpriseModule::WhiteLabelRpo => ModuleName::WhiteLabelRpo,
            EnterpriseModule::OutcomeLedger => ModuleName::OutcomeLedger,
            EnterpriseModule::EnterpriseCountryPacks => ModuleName::EnterpriseCountryPacks,
            EnterpriseModule::AdvancedComplianceExports => ModuleName::AdvancedComplianceExports,
        })
        .collect()
}

#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum LicenseStateName {
    CommunityBuild,
    Absent,
    Valid,
    Expired,
}

#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RejectReasonName {
    Malformed,
    BadSignature,
    InvalidPayload,
}

/// A configured key that was rejected. It names no organization.
#[derive(Debug, Serialize, ToSchema)]
pub struct RejectedLicenseKey {
    /// The 1-based place of the key in the configured list.
    #[schema(minimum = 1)]
    pub position: u64,
    pub reason: RejectReasonName,
}

impl From<&RejectedKey> for RejectedLicenseKey {
    fn from(key: &RejectedKey) -> Self {
        Self {
            position: key.position as u64,
            reason: match key.reason {
                RejectReason::Malformed => RejectReasonName::Malformed,
                RejectReason::BadSignature => RejectReasonName::BadSignature,
                RejectReason::InvalidPayload => RejectReasonName::InvalidPayload,
            },
        }
    }
}

/// The verified fields of the organization's license.
#[derive(Debug, Serialize, ToSchema)]
pub struct License {
    #[schema(value_type = String, format = "uuid")]
    pub license_id: Uuid,
    pub licensee: String,
    pub tier: String,
    pub max_seats: u64,
    #[schema(format = DateTime)]
    pub issued_at: String,
    #[schema(format = DateTime)]
    pub expires_at: String,
    /// The modules of the license that this version knows.
    pub enabled_modules: Vec<ModuleName>,
    /// The module names this version does not know, sorted.
    pub unsupported_modules: Vec<String>,
    /// The license is valid and expires within 30 days.
    pub expires_soon: bool,
    pub test_license: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct LicenseStatus {
    /// The edition of the server.
    pub build: EditionName,
    /// The effective edition of the caller's organization.
    pub edition: EditionName,
    pub state: LicenseStateName,
    pub license: Option<License>,
    /// The modules allowed now; empty unless `state` is `valid`.
    pub active_modules: Vec<ModuleName>,
    /// The organization's active users.
    pub seats_used: u64,
    pub over_seat_limit: bool,
    pub rejected_keys: Vec<RejectedLicenseKey>,
}

/// Read the license status.
///
/// The license of the caller's organization, the modules it allows now, and the seats used.
/// Needs `license.read`. No license key is ever returned.
#[utoipa::path(
    get,
    path = "/v1/license",
    tag = "license",
    operation_id = "getLicense",
    responses(
        (status = 200, description = "The license status.", body = LicenseStatus),
        (status = 401, description = "Unauthenticated: no session or API key, or it expired, ended, or was revoked.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the role lacks `license.read`.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_license(
    State(state): State<AppState>,
    ctx: AuthContext,
) -> Result<Response, ApiError> {
    ctx.require(OrgPermission::LicenseRead)?;
    let mut tx = ctx.tenant_tx().await?;
    let seats_used = repo::users::count_active(&mut tx).await?;
    tx.commit().await?;
    let seats_used = u64::try_from(seats_used).map_err(ApiError::internal)?;

    let status = ctx.license();
    let license = status.license.as_ref().map(|license| License {
        license_id: license.license_id,
        licensee: license.licensee.clone(),
        tier: license.tier.clone(),
        max_seats: u64::from(license.max_seats),
        issued_at: license.issued_at.to_string(),
        expires_at: license.expires_at.to_string(),
        enabled_modules: module_names(&license.enabled_modules),
        unsupported_modules: license.unsupported_modules.clone(),
        expires_soon: status.expires_soon(),
        test_license: license.test_license,
    });
    let body = LicenseStatus {
        build: edition_name(state.extensions.edition),
        edition: edition_name(status.effective_edition()),
        state: match status.state {
            LicenseState::CommunityBuild => LicenseStateName::CommunityBuild,
            LicenseState::Absent => LicenseStateName::Absent,
            LicenseState::Valid => LicenseStateName::Valid,
            LicenseState::Expired => LicenseStateName::Expired,
        },
        over_seat_limit: license
            .as_ref()
            .is_some_and(|license| seats_used > license.max_seats),
        license,
        active_modules: module_names(status.active_modules()),
        seats_used,
        rejected_keys: status.rejected_keys.iter().map(Into::into).collect(),
    };
    let mut response = Json(body).into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}
