//! The caller's organization (spec §7.6).

use std::fmt;

use ats_core::auth::permissions::OrgPermission;
use ats_core::business_units::{name_issue, valid_name};
use ats_core::{outreach, repo};
use axum::Json;
use axum::extract::State;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::AuthContext;
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use crate::routes::patch::non_null;

/// The caller's organization.
#[derive(Debug, Serialize, ToSchema)]
pub struct Organization {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    /// Fixed at creation.
    pub slug: String,
    pub name: String,
    /// First claims per sender in a rolling 24-hour window. Only visible with `organization.manage`.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false, minimum = 1, maximum = 200)]
    pub outreach_daily_cap: Option<i16>,
    #[schema(format = "date-time")]
    pub created_at: String,
}

/// Supply one or both settings. Omitted fields keep their current values. The slug never changes.
#[derive(Debug, Deserialize, ToSchema)]
#[serde(remote = "Self", deny_unknown_fields)]
pub struct UpdateOrganization {
    /// 1 to 120 characters after trimming, without a null character.
    #[serde(default, deserialize_with = "non_null")]
    #[schema(nullable = false)]
    pub name: Option<String>,
    /// First claims per sender in a rolling 24-hour window. Defaults to 40 for new organizations.
    #[serde(default, deserialize_with = "non_null")]
    #[schema(nullable = false, minimum = 1, maximum = 200)]
    pub outreach_daily_cap: Option<i16>,
}

// Serde's derived struct visitor also accepts positional arrays. Require an object
// and let the derived map visitor reject duplicate, unknown and null fields.
impl<'de> Deserialize<'de> for UpdateOrganization {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Object;

        impl<'de> serde::de::Visitor<'de> for Object {
            type Value = UpdateOrganization;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an object with organization settings")
            }

            fn visit_map<M: serde::de::MapAccess<'de>>(
                self,
                map: M,
            ) -> Result<Self::Value, M::Error> {
                UpdateOrganization::deserialize(serde::de::value::MapAccessDeserializer::new(map))
            }
        }

        deserializer.deserialize_map(Object)
    }
}

fn body(organization: repo::organizations::Organization, can_manage: bool) -> Organization {
    Organization {
        id: organization.id.as_uuid(),
        slug: organization.slug,
        name: organization.name,
        outreach_daily_cap: can_manage.then_some(organization.outreach_daily_cap),
        created_at: organization.created_at.to_string(),
    }
}

/// The organization.
///
/// The caller's organization. The caller needs `organization.read`. Only callers with `organization.manage` see the sender cap.
#[utoipa::path(
    get,
    path = "/v1/organization",
    tag = "organization",
    operation_id = "getOrganization",
    responses(
        (status = 200, description = "The caller's organization.", body = Organization),
        (status = 401, description = "Unauthenticated: no session, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the role lacks `organization.read`.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_organization(ctx: AuthContext) -> Result<Json<Organization>, ApiError> {
    ctx.require(OrgPermission::OrganizationRead)?;
    let mut tx = ctx.tenant_tx().await?;
    let organization = repo::organizations::current(&mut tx)
        .await?
        .ok_or(ApiError::NotFound)?;
    tx.commit().await?;
    Ok(Json(body(
        organization,
        ctx.permissions().has(OrgPermission::OrganizationManage),
    )))
}

/// Update the organization settings.
///
/// Needs `organization.manage`. Send the name, the sender cap or both. The slug cannot change.
#[utoipa::path(
    patch,
    path = "/v1/organization",
    tag = "organization",
    operation_id = "updateOrganization",
    request_body = UpdateOrganization,
    responses(
        (status = 200, description = "The organization after the change, including the sender cap.", body = Organization),
        (status = 401, description = "Unauthenticated: no session, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the role lacks `organization.manage`; or CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed: empty patch, null, duplicate or unknown field, wrong type, invalid name (`name.invalid_length`, `name.control_characters`) or cap outside 1 to 200 (`outreach_daily_cap.out_of_range`).", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable: a lock timeout rolled back the write. Outcome Unknown: check the settings before retrying.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn update_organization(
    State(state): State<AppState>,
    ctx: AuthContext,
    ApiJson(request): ApiJson<UpdateOrganization>,
) -> Result<Json<Organization>, ApiError> {
    ctx.require(OrgPermission::OrganizationManage)?;
    if request.name.is_none() && request.outreach_daily_cap.is_none() {
        return Err(ApiError::Validation(vec![FieldError::new(
            "",
            "Supply at least one organization setting.",
        )]));
    }
    let name = request
        .name
        .as_deref()
        .map(|value| {
            if value.contains('\0') {
                return Err(ApiError::Validation(vec![FieldError::with_code(
                    "/name",
                    "name.control_characters",
                    "Remove the null character from the organization name.",
                )]));
            }
            valid_name(value)
                .ok_or_else(|| ApiError::Validation(vec![FieldError::from(name_issue("/name"))]))
        })
        .transpose()?;
    if request
        .outreach_daily_cap
        .is_some_and(|cap| !outreach::valid_daily_cap(cap))
    {
        return Err(ApiError::Validation(vec![FieldError::with_code(
            "/outreach_daily_cap",
            "outreach_daily_cap.out_of_range",
            "Use a daily cap from 1 to 200.",
        )]));
    }
    let mut tx = ctx.guarded_tx(state.lock_timeout).await?;
    if !repo::organizations::update_settings(&mut tx, name.as_deref(), request.outreach_daily_cap)
        .await?
    {
        return Err(ApiError::NotFound);
    }
    let organization = repo::organizations::current(&mut tx)
        .await?
        .ok_or(ApiError::NotFound)?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    Ok(Json(body(organization, true)))
}
