//! Business units (spec §5.2, §7.6): list, create, read, update, archive, and unarchive, with
//! the defaults and tax ID validation of the country's pack.
//!
//! A unit addressed by its ID is first looked up in the caller's organization (`404` when it is
//! not there), then the permission is checked (`403`), so a unit of another organization is
//! indistinguishable from one that does not exist (spec §4, ADR 0003 §1).

use crate::error::Query;
use ats_core::auth::permissions::{ApiKeyGrant, BusinessUnitRole, OrgPermission};
use ats_core::business_units::{self, BrandingConfig, BusinessUnitDraft, IndustryVertical};
use ats_core::candidates;
use ats_core::country_packs::DistanceUnit;
use ats_core::extensions::pii::PiiField;
use ats_core::ids::BusinessUnitId;
use ats_core::jobs::indexing::IndexingAction;
use ats_core::privacy::audit::{AuditEvent, NewAuditEntry, Subject, TraceId};
use ats_core::repo;
use ats_core::repo::business_units::{BusinessUnit, WriteError};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::{AuthContext, BusinessUnitScope, Principal};
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use crate::request_id::RequestId;
use crate::routes::auth::{DistanceUnitName, trace_id};
use crate::routes::masking::PersonMasker;
use crate::routes::patch::present;

const NAME_TAKEN: &str = "Another active business unit of this organization has this name.";
const LAST_ACTIVE_UNIT: &str =
    "This is the organization's last active business unit; an organization keeps at least one.";
const HAS_CLIENT_REVIEWERS: &str = "The business unit has client reviewers; remove their memberships before it stops being an external client.";

/// A business unit's branding. Every member is optional; unknown members are rejected.
#[derive(Debug, Clone, Default, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct BrandingConfigBody {
    /// 1 to 120 characters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub display_name: Option<String>,
    /// A color as `#RRGGBB`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub accent_color: Option<String>,
}

impl From<BrandingConfigBody> for BrandingConfig {
    fn from(body: BrandingConfigBody) -> Self {
        Self {
            display_name: body.display_name,
            accent_color: body.accent_color,
        }
    }
}

impl From<BrandingConfig> for BrandingConfigBody {
    fn from(config: BrandingConfig) -> Self {
        Self {
            display_name: config.display_name,
            accent_color: config.accent_color,
        }
    }
}

/// A business unit.
#[derive(Debug, Serialize, ToSchema)]
pub struct BusinessUnitBody {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub name: String,
    /// ISO 3166-1 alpha-2. Selects the Country Pack.
    pub country_code: String,
    /// The organization tax ID for the country (EIN, VAT number, CNPJ, …), normalized, or
    /// `null`.
    pub tax_id: Option<String>,
    /// ISO 4217.
    pub currency_code: String,
    pub distance_unit: DistanceUnitName,
    /// `true` when the unit is an RPO agency's external client.
    pub is_external_client: bool,
    pub branding_config: BrandingConfigBody,
    /// The address notices show as the controller's privacy contact, or `null`: notices then
    /// point to the privacy portal's review request.
    pub privacy_contact_email: Option<String>,
    /// The unit's retention after a candidate's last activity, in days, or `null` for the
    /// Country Pack default. Each candidate's effective bounds and legal hold still apply.
    pub retention_days: Option<u32>,
    pub industry_vertical: Option<IndustryVertical>,
    /// What the company does, in its own words, or `null`.
    pub company_summary: Option<String>,
    /// The company's website, an `https://` address, or `null`.
    pub website_url: Option<String>,
    pub archived: bool,
    #[schema(format = "date-time")]
    pub archived_at: Option<String>,
    #[schema(format = "date-time")]
    pub created_at: String,
}

/// Business units the caller can read.
#[derive(Debug, Serialize, ToSchema)]
pub struct BusinessUnitList {
    /// By name.
    pub business_units: Vec<BusinessUnitBody>,
}

/// A new business unit.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateBusinessUnit {
    /// 1 to 120 characters after trimming; unique per organization, case-insensitively, among
    /// active units.
    pub name: String,
    /// ISO 3166-1 alpha-2, uppercase.
    pub country_code: String,
    /// The organization tax ID of the country, validated by its Country Pack.
    #[serde(default)]
    pub tax_id: Option<String>,
    /// ISO 4217. Defaults to the country's currency.
    #[serde(default)]
    pub currency_code: Option<String>,
    /// Defaults to the country's distance unit.
    #[serde(default)]
    pub distance_unit: Option<DistanceUnitName>,
    /// Default `false`.
    #[serde(default)]
    pub is_external_client: Option<bool>,
    /// Default `{}`.
    #[serde(default)]
    pub branding_config: Option<BrandingConfigBody>,
    #[serde(default)]
    pub industry_vertical: Option<IndustryVertical>,
    /// 1 to 1,000 characters after trimming.
    #[serde(default)]
    #[schema(min_length = 1, max_length = 1000)]
    pub company_summary: Option<String>,
    /// An `https://` address without a user name.
    #[serde(default)]
    #[schema(max_length = 512, format = "uri", pattern = "^https://")]
    pub website_url: Option<String>,
}

/// Changes to a business unit. Every member is optional; a missing member keeps its value.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateBusinessUnit {
    #[serde(default)]
    #[schema(nullable = false)]
    pub name: Option<String>,
    /// Changing the country re-validates the tax ID under the new country; it does not change
    /// the currency or the distance unit.
    #[serde(default)]
    #[schema(nullable = false)]
    pub country_code: Option<String>,
    /// `null` removes the tax ID.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<String>)]
    pub tax_id: Option<Option<String>>,
    #[serde(default)]
    #[schema(nullable = false)]
    pub currency_code: Option<String>,
    #[serde(default)]
    #[schema(nullable = false)]
    pub distance_unit: Option<DistanceUnitName>,
    /// Setting `false` while the unit has `client_reviewer` members is `409 conflict`.
    #[serde(default)]
    #[schema(nullable = false)]
    pub is_external_client: Option<bool>,
    /// Replaces the whole branding object.
    #[serde(default)]
    #[schema(nullable = false)]
    pub branding_config: Option<BrandingConfigBody>,
    /// The controller's privacy contact shown in notices; stored lowercased. `null` removes it.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<String>)]
    pub privacy_contact_email: Option<Option<String>>,
    /// The unit's retention after a candidate's last activity, in days, inside the retention
    /// bounds of the unit's Country Pack (`422 retention_days.out_of_range` outside them).
    /// `null` returns to the pack default. A change recomputes the retention date of the unit's
    /// candidates and is recorded as `business_unit.retention_changed`.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<u32>, minimum = 1)]
    pub retention_days: Option<Option<u32>>,
    /// `null` removes the vertical.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<IndustryVertical>)]
    pub industry_vertical: Option<Option<IndustryVertical>>,
    /// 1 to 1,000 characters after trimming; `null` removes it.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<String>, min_length = 1, max_length = 1000)]
    pub company_summary: Option<Option<String>>,
    /// An `https://` address without a user name; `null` removes it.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = Option<String>, max_length = 512, format = "uri", pattern = "^https://")]
    pub website_url: Option<Option<String>>,
}

/// Query parameters of the list.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListBusinessUnitsQuery {
    /// Include archived units. Needs `business_units.manage`.
    #[serde(default)]
    pub include_archived: Option<bool>,
}

fn distance(unit: DistanceUnitName) -> DistanceUnit {
    match unit {
        DistanceUnitName::Km => DistanceUnit::Km,
        DistanceUnitName::Mi => DistanceUnit::Mi,
    }
}

pub(crate) fn distance_name(unit: DistanceUnit) -> DistanceUnitName {
    match unit {
        DistanceUnit::Km => DistanceUnitName::Km,
        DistanceUnit::Mi => DistanceUnitName::Mi,
    }
}

fn body(unit: BusinessUnit) -> BusinessUnitBody {
    BusinessUnitBody {
        id: unit.id.as_uuid(),
        archived: unit.is_archived(),
        name: unit.name,
        country_code: unit.country_code,
        tax_id: unit.tax_id,
        currency_code: unit.currency_code,
        distance_unit: distance_name(unit.distance_unit),
        is_external_client: unit.is_external_client,
        branding_config: unit.branding_config.into(),
        privacy_contact_email: unit.privacy_contact_email,
        retention_days: unit.retention_days,
        industry_vertical: unit.industry_vertical,
        company_summary: unit.company_summary,
        website_url: unit.website_url,
        archived_at: unit.archived_at.map(|at| at.to_string()),
        created_at: unit.created_at.to_string(),
    }
}

fn validate(draft: BusinessUnitDraft) -> Result<business_units::ValidBusinessUnit, ApiError> {
    business_units::validate(draft)
        .map_err(|issues| ApiError::Validation(issues.into_iter().map(FieldError::from).collect()))
}

fn write_error(err: WriteError) -> ApiError {
    match err {
        WriteError::NameTaken => ApiError::Conflict { detail: NAME_TAKEN },
        WriteError::SlugTaken => ApiError::Conflict {
            detail: "Another business unit has this career site slug.",
        },
        WriteError::Database(err) => err.into(),
    }
}

/// A path ID that is not a UUID names no unit: `404`, like a unit of another organization.
fn unit_id(raw: &str) -> Result<BusinessUnitId, ApiError> {
    Uuid::parse_str(raw)
        .map(BusinessUnitId::from_uuid)
        .map_err(|_| ApiError::NotFound)
}

/// Loads a unit of the caller's organization (`404` otherwise), then checks
/// `business_units.manage` (`403`).
async fn managed_unit(
    ctx: &AuthContext,
    tx: &mut ats_core::tenancy::TenantTx,
    raw_id: &str,
) -> Result<BusinessUnit, ApiError> {
    let id = unit_id(raw_id)?;
    let unit = repo::business_units::get(tx, id)
        .await?
        .ok_or(ApiError::NotFound)?;
    // A business unit key naming another unit of its organization gets `404` before
    // `business_units.manage` is checked (§7.2, item 15); on its own unit the
    // permission check below answers `403` and changes nothing.
    if let Principal::ApiKey {
        grant: ApiKeyGrant::BusinessUnit {
            business_unit_id, ..
        },
        ..
    } = ctx.principal
        && business_unit_id != unit.id
    {
        return Err(ApiError::NotFound);
    }
    ctx.require(OrgPermission::BusinessUnitsManage)?;
    Ok(unit)
}

/// List business units.
///
/// The units the caller can read, by name. Owners and admins see every unit; members see the
/// units of their memberships. `include_archived=true` needs `business_units.manage`.
#[utoipa::path(
    get,
    path = "/v1/business-units",
    tag = "business-units",
    operation_id = "listBusinessUnits",
    params(ListBusinessUnitsQuery),
    responses(
        (status = 200, description = "The business units the caller can read.", body = BusinessUnitList),
        (status = 400, description = "Malformed Request: a query parameter has the wrong type.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated: no session, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: `include_archived=true` without `business_units.manage`.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn list_business_units(
    ctx: AuthContext,
    Query(query): Query<ListBusinessUnitsQuery>,
) -> Result<Json<BusinessUnitList>, ApiError> {
    let include_archived = query.include_archived.unwrap_or(false);
    if include_archived {
        ctx.require(OrgPermission::BusinessUnitsManage)?;
    }
    let filter = ctx.visible_business_units();
    let mut tx = ctx.tenant_tx().await?;
    let units = repo::business_units::list(&mut tx, &filter, include_archived).await?;
    tx.commit().await?;
    Ok(Json(BusinessUnitList {
        business_units: units.into_iter().map(body).collect(),
    }))
}

/// Create a business unit.
///
/// Needs `business_units.manage`. A missing `currency_code` or `distance_unit` takes the
/// default of the country's Country Pack; `tax_id` is validated and normalized by that pack.
#[utoipa::path(
    post,
    path = "/v1/business-units",
    tag = "business-units",
    operation_id = "createBusinessUnit",
    request_body = CreateBusinessUnit,
    responses(
        (status = 201, description = "The new business unit.", body = BusinessUnitBody),
        (status = 401, description = "Unauthenticated: no session, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the role lacks `business_units.manage`; or CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Conflict: another active business unit has this name.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed. Codes: `name.invalid_length`, `country_code.unknown`, `currency_code.unknown`, `tax_id.unsupported_kind`, `tax_id.invalid_format`, `tax_id.invalid_checksum`, `tax_id.invalid_value`, `branding_config.display_name.invalid_length`, `branding_config.accent_color.invalid_format`; or a field is missing, unknown, or of the wrong type.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn create_business_unit(
    State(state): State<AppState>,
    ctx: AuthContext,
    ApiJson(request): ApiJson<CreateBusinessUnit>,
) -> Result<(StatusCode, Json<BusinessUnitBody>), ApiError> {
    ctx.require(OrgPermission::BusinessUnitsManage)?;
    let valid = validate(BusinessUnitDraft {
        name: request.name,
        country_code: request.country_code,
        tax_id: request.tax_id,
        currency_code: request.currency_code,
        distance_unit: request.distance_unit.map(distance),
        is_external_client: request.is_external_client.unwrap_or(false),
        branding_config: request.branding_config.unwrap_or_default().into(),
        privacy_contact_email: None,
        retention_days: None,
        industry_vertical: request.industry_vertical,
        company_summary: request.company_summary,
        website_url: request.website_url,
    })?;
    let mut tx = ctx.tenant_tx().await?;
    let unit =
        repo::business_units::create(&mut tx, BusinessUnitId::new(), &valid, state.clock.now())
            .await
            .map_err(write_error)?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(body(unit))))
}

/// A business unit.
///
/// Needs `business_unit.read` in the unit. An archived unit is visible only with
/// `business_units.manage`.
#[utoipa::path(
    get,
    path = "/v1/business-units/{business_unit_id}",
    tag = "business-units",
    operation_id = "getBusinessUnit",
    params(("business_unit_id" = String, Path, format = "uuid", description = "The business unit's ID.")),
    responses(
        (status = 200, description = "The business unit.", body = BusinessUnitBody),
        (status = 401, description = "Unauthenticated: no session, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller may not read this unit.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: no such unit in the caller's organization, or it is archived and the caller lacks `business_units.manage`.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_business_unit(scope: BusinessUnitScope) -> Json<BusinessUnitBody> {
    Json(body(scope.business_unit))
}

/// Update a business unit.
///
/// Needs `business_units.manage`. Any field may change; missing fields keep their values. A
/// change of the country or of `retention_days` recomputes the retention date of the unit's
/// candidates; a change of `retention_days` writes `business_unit.retention_changed` to the
/// compliance audit trail.
#[utoipa::path(
    patch,
    path = "/v1/business-units/{business_unit_id}",
    tag = "business-units",
    operation_id = "updateBusinessUnit",
    params(("business_unit_id" = String, Path, format = "uuid", description = "The business unit's ID.")),
    request_body = UpdateBusinessUnit,
    responses(
        (status = 200, description = "The business unit after the change.", body = BusinessUnitBody),
        (status = 401, description = "Unauthenticated: no session, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the role lacks `business_units.manage`; or CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: no such unit in the caller's organization.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Conflict: another active business unit has this name, or `is_external_client` becomes `false` while the unit has `client_reviewer` members.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed, with the codes of `createBusinessUnit`, `privacy_contact_email.invalid`, and `retention_days.out_of_range` (outside the retention bounds of the unit's Country Pack). A country change re-validates the stored tax ID and the stored retention setting.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn update_business_unit(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    ctx: AuthContext,
    Path(raw_id): Path<String>,
    ApiJson(request): ApiJson<UpdateBusinessUnit>,
) -> Result<Json<BusinessUnitBody>, ApiError> {
    let mut tx = ctx.tenant_tx().await?;
    let id = managed_unit(&ctx, &mut tx, &raw_id).await?.id;
    // Every unit `PATCH` takes the organization lock first and reads the unit only after it, so
    // a concurrent `PATCH` has committed by then and this one starts from its result: a stale
    // read would write the old country back and skip the candidates' recompute. The unit row
    // lock comes after the organization lock and before the candidates', in that order only.
    repo::organizations::lock(&mut tx).await?;
    let current = repo::business_units::get_for_update(&mut tx, id)
        .await?
        .ok_or(ApiError::NotFound)?;
    let previous_country = current.country_code.clone();
    let previous_days = current.retention_days;
    let is_external_client = request
        .is_external_client
        .unwrap_or(current.is_external_client);
    let valid = validate(BusinessUnitDraft {
        name: request.name.unwrap_or(current.name),
        country_code: request.country_code.unwrap_or(current.country_code),
        tax_id: request.tax_id.unwrap_or(current.tax_id),
        currency_code: Some(request.currency_code.unwrap_or(current.currency_code)),
        distance_unit: Some(
            request
                .distance_unit
                .map(distance)
                .unwrap_or(current.distance_unit),
        ),
        is_external_client,
        branding_config: request
            .branding_config
            .map(Into::into)
            .unwrap_or(current.branding_config),
        privacy_contact_email: request
            .privacy_contact_email
            .unwrap_or(current.privacy_contact_email),
        retention_days: request.retention_days.unwrap_or(current.retention_days),
        industry_vertical: request
            .industry_vertical
            .unwrap_or(current.industry_vertical),
        company_summary: request.company_summary.unwrap_or(current.company_summary),
        website_url: request.website_url.unwrap_or(current.website_url),
    })?;
    if current.is_external_client
        && !is_external_client
        && repo::memberships::count_role_in_unit(
            &mut tx,
            current.id,
            BusinessUnitRole::ClientReviewer,
        )
        .await?
            > 0
    {
        return Err(ApiError::Conflict {
            detail: HAS_CLIENT_REVIEWERS,
        });
    }
    let unit = repo::business_units::update(&mut tx, current.id, &valid)
        .await
        .map_err(write_error)?
        .ok_or(ApiError::NotFound)?;
    if unit.country_code != previous_country || unit.retention_days != previous_days {
        // The unit's country selects its candidates' privacy profile and its retention setting
        // their retention (consent and privacy spec §6.3, §6.4): their retention dates follow.
        let recomputed = repo::candidates::recompute_retention(
            &mut tx,
            unit.id,
            candidates::retention_days_for(valid.country, valid.retention_days),
        )
        .await?;
        if unit.retention_days != previous_days {
            repo::audit_logs::append(
                &mut tx,
                &NewAuditEntry {
                    business_unit_id: Some(unit.id),
                    actor: ctx.actor(),
                    subject: Subject::BusinessUnit(unit.id),
                    event: AuditEvent::BusinessUnitRetentionChanged {
                        previous_days,
                        retention_days: unit.retention_days,
                        candidates: recomputed,
                    },
                    trace_id: TraceId::parse(trace_id(&request_id)),
                    occurred_at: state.clock.now(),
                },
            )
            .await?;
        }
    }
    tx.commit().await?;
    Ok(Json(body(unit)))
}

/// Archive a business unit.
///
/// Needs `business_units.manage`. Archived units are hidden from the switcher and refuse new
/// memberships; their data is kept. The unit's open jobs and career site go offline, no job's
/// status changes, and pending applications can no longer be confirmed while the unit is
/// archived. Archiving an archived unit changes nothing.
#[utoipa::path(
    post,
    path = "/v1/business-units/{business_unit_id}/archive",
    tag = "business-units",
    operation_id = "archiveBusinessUnit",
    params(("business_unit_id" = String, Path, format = "uuid", description = "The business unit's ID.")),
    responses(
        (status = 200, description = "The archived business unit.", body = BusinessUnitBody),
        (status = 401, description = "Unauthenticated: no session, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the role lacks `business_units.manage`; or CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: no such unit in the caller's organization.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Conflict: it is the organization's last active business unit.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn archive_business_unit(
    State(state): State<AppState>,
    ctx: AuthContext,
    Path(raw_id): Path<String>,
) -> Result<Json<BusinessUnitBody>, ApiError> {
    let indexing = state.indexing().await?;
    let mut tx = ctx.tenant_tx().await?;
    let unit = managed_unit(&ctx, &mut tx, &raw_id).await?;
    if !unit.is_archived() {
        repo::organizations::lock(&mut tx).await?;
        if repo::business_units::count_active(&mut tx).await? <= 1 {
            return Err(ApiError::Conflict {
                detail: LAST_ACTIVE_UNIT,
            });
        }
        if repo::business_units::archive(&mut tx, unit.id, state.clock.now()).await? {
            indexing
                .unit_jobs(&mut tx, unit.id, IndexingAction::Deleted)
                .await?;
        }
    }
    let unit = repo::business_units::get(&mut tx, unit.id)
        .await?
        .ok_or(ApiError::NotFound)?;
    tx.commit().await?;
    Ok(Json(body(unit)))
}

/// Unarchive a business unit.
///
/// Needs `business_units.manage`. The unit's open jobs and career site come back online, and no
/// job's status changes. Unarchiving an active unit changes nothing.
#[utoipa::path(
    post,
    path = "/v1/business-units/{business_unit_id}/unarchive",
    tag = "business-units",
    operation_id = "unarchiveBusinessUnit",
    params(("business_unit_id" = String, Path, format = "uuid", description = "The business unit's ID.")),
    responses(
        (status = 200, description = "The active business unit.", body = BusinessUnitBody),
        (status = 401, description = "Unauthenticated: no session, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the role lacks `business_units.manage`; or CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: no such unit in the caller's organization.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Conflict: another active business unit has its name.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn unarchive_business_unit(
    State(state): State<AppState>,
    ctx: AuthContext,
    Path(raw_id): Path<String>,
) -> Result<Json<BusinessUnitBody>, ApiError> {
    let indexing = state.indexing().await?;
    let mut tx = ctx.tenant_tx().await?;
    let unit = managed_unit(&ctx, &mut tx, &raw_id).await?;
    if unit.is_archived()
        && repo::business_units::unarchive(&mut tx, unit.id)
            .await
            .map_err(write_error)?
    {
        indexing
            .unit_jobs(&mut tx, unit.id, IndexingAction::Updated)
            .await?;
    }
    let unit = repo::business_units::get(&mut tx, unit.id)
        .await?
        .ok_or(ApiError::NotFound)?;
    tx.commit().await?;
    Ok(Json(body(unit)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tax_id_tells_a_missing_member_from_null() {
        let missing: UpdateBusinessUnit = serde_json::from_str("{}").unwrap();
        assert_eq!(missing.tax_id, None);
        let null: UpdateBusinessUnit = serde_json::from_str(r#"{"tax_id":null}"#).unwrap();
        assert_eq!(null.tax_id, Some(None));
        let value: UpdateBusinessUnit = serde_json::from_str(r#"{"tax_id":"1"}"#).unwrap();
        assert_eq!(value.tax_id, Some(Some("1".to_owned())));
        assert!(serde_json::from_str::<UpdateBusinessUnit>(r#"{"slug":"x"}"#).is_err());
    }
}

/// How a person can act in one business unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MemberAccess {
    /// An owner or admin: every permission in every unit of the organization.
    Organization,
    Recruiter,
    HiringManager,
    Interviewer,
    ClientReviewer,
}

/// A person who can act in the business unit.
#[derive(Serialize, ToSchema)]
pub struct MemberBody {
    #[schema(value_type = String, format = "uuid")]
    pub user_id: Uuid,
    /// `null` when masked for the caller (listed in `masked_fields`).
    pub display_name: Option<String>,
    // Personal data: never log it.
    /// `null` when masked for the caller (listed in `masked_fields`).
    pub email: Option<String>,
    pub access: MemberAccess,
    /// The fields masked for the caller, written as `null`. Always empty in the Community
    /// Edition; in the Enterprise Edition a `client_reviewer` of an external-client unit gets
    /// `email` here and a `display_name` shortened to the given name and the last name's
    /// initial.
    pub masked_fields: Vec<String>,
}

impl std::fmt::Debug for MemberBody {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemberBody")
            .field("user_id", &self.user_id)
            .field("email", &"[REDACTED]")
            .field("display_name", &"[REDACTED]")
            .field("access", &self.access)
            .field("masked_fields", &self.masked_fields)
            .finish()
    }
}

/// The member directory of one business unit.
#[derive(Debug, Serialize, ToSchema)]
pub struct MemberList {
    /// By name.
    pub members: Vec<MemberBody>,
}

fn access(access: repo::users::UnitAccess) -> MemberAccess {
    match access {
        repo::users::UnitAccess::Organization => MemberAccess::Organization,
        repo::users::UnitAccess::Membership(role) => match role {
            BusinessUnitRole::Recruiter => MemberAccess::Recruiter,
            BusinessUnitRole::HiringManager => MemberAccess::HiringManager,
            BusinessUnitRole::Interviewer => MemberAccess::Interviewer,
            BusinessUnitRole::ClientReviewer => MemberAccess::ClientReviewer,
        },
    }
}

/// List a business unit's members.
///
/// The active people who can act in the unit: owners and admins (`access: organization`) and
/// users with a membership there (`access` is their role), by name. Needs `business_unit.read`
/// in the unit. Every person field passes through the build's PII masker.
#[utoipa::path(
    get,
    path = "/v1/business-units/{business_unit_id}/members",
    tag = "business-units",
    operation_id = "listBusinessUnitMembers",
    params(("business_unit_id" = String, Path, format = "uuid", description = "The business unit's ID.")),
    responses(
        (status = 200, description = "The unit's members.", body = MemberList),
        (status = 401, description = "Unauthenticated: no session, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller may not read this unit.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: no such unit in the caller's organization, or it is archived and the caller lacks `business_units.manage`.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn list_business_unit_members(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
) -> Result<Json<MemberList>, ApiError> {
    let mut tx = scope.ctx.tenant_tx().await?;
    let members = repo::users::members_of_unit(&mut tx, scope.business_unit.id).await?;
    tx.commit().await?;
    let masker = PersonMasker {
        masker: state.extensions.pii_masker.as_ref(),
        viewer: scope.ctx.viewer(),
        business_unit: scope.business_unit.id,
    };
    Ok(Json(MemberList {
        members: members
            .into_iter()
            .map(|(user, unit_access)| {
                let mut masked_fields = Vec::new();
                let display_name = masker.field(
                    PiiField::FullName,
                    "display_name",
                    &user.display_name,
                    &mut masked_fields,
                );
                let email = masker.field(PiiField::Email, "email", &user.email, &mut masked_fields);
                MemberBody {
                    user_id: user.id.as_uuid(),
                    display_name,
                    email,
                    access: access(unit_access),
                    masked_fields,
                }
            })
            .collect(),
    }))
}
