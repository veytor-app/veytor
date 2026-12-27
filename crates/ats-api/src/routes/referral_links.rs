//! Referral links (career-site-and-fast-apply spec §7.10): a user's own links to open jobs.
//! `referrals.create` is a permission of users only, never of an API key. A response names no
//! candidate and no application.

use ats_core::auth::permissions::UnitPermission;
use ats_core::ids::{JobId, ReferralLinkId, UserId};
use ats_core::jobs::drafts::ListCursor;
use ats_core::referrals::{self, CreateError};
use axum::Json;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use serde::Deserialize;
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::BusinessUnitScope;
use crate::error::{ApiError, ProblemDetails};
use crate::referral_contract::{ReferralLink, ReferralLinkItem, ReferralLinkJob, ReferralLinkList};
use crate::routes::jobs::{DEFAULT_LIMIT, MAX_LIMIT};

/// The caller, who holds `referrals.create` in the unit.
fn referrer(scope: &BusinessUnitScope) -> Result<UserId, ApiError> {
    scope
        .ctx
        .require_in(scope.business_unit.id, UnitPermission::ReferralsCreate)?;
    scope
        .ctx
        .user_id()
        .ok_or_else(|| ApiError::internal("a referral permission without a user"))
}

fn link_url(state: &AppState, slug: &str, job: JobId, code: &str) -> Result<String, ApiError> {
    let origin = state
        .auth
        .public_origin
        .as_deref()
        .ok_or_else(|| ApiError::service_unavailable("no public origin is configured"))?;
    Ok(format!(
        "{origin}/careers/{slug}/jobs/{}?ref={code}",
        job.as_uuid()
    ))
}

fn link_id(id: ReferralLinkId) -> Uuid {
    id.as_uuid()
}

/// The caller's link to an open job: the one they have, or a new one.
///
/// Requires a user session with `referrals.create`.
#[utoipa::path(
    post, path = "/v1/business-units/{business_unit_id}/jobs/{job_id}/referral-links", tag = "referrals",
    operation_id = "createReferralLink",
    params(("business_unit_id" = String, Path, format = "uuid"), ("job_id" = String, Path, format = "uuid")),
    responses(
        (status = 200, description = "The caller already had a link to the job.", body = ReferralLink),
        (status = 201, description = "Created.", body = ReferralLink),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Job-state-conflict: the job is not open, or its business unit is archived.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn create_referral_link(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    Path((_, raw_job)): Path<(String, String)>,
) -> Result<(StatusCode, Json<ReferralLink>), ApiError> {
    let user = referrer(&scope)?;
    let job = Uuid::parse_str(&raw_job)
        .map(JobId::from_uuid)
        .map_err(|_| ApiError::NotFound)?;
    let unit = scope.business_unit.id;
    let now = state.clock.now();
    let mut tx = scope.ctx.guarded_tx(state.lock_timeout).await?;
    let link = referrals::create(&mut tx, unit, job, user, now)
        .await
        .map_err(|error| match error {
            CreateError::NotFound => ApiError::NotFound,
            CreateError::JobState(status) => ApiError::JobStateConflict { status },
            CreateError::UnitArchived => ApiError::JobNotAccepting,
            CreateError::Db(error) => error.into(),
        })?;
    let slug = referrals::organization_slug(&mut tx).await?;
    let url = link_url(&state, &slug, job, &link.code)?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    let status = if link.created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    let body = ReferralLink {
        id: link_id(link.id),
        job_id: job.as_uuid(),
        url,
        created_at: link.created_at.to_string(),
    };
    Ok((status, Json(body)))
}

#[derive(Debug, Deserialize)]
pub struct ReferralLinkQuery {
    cursor: Option<String>,
    limit: Option<u32>,
}

/// The caller's own links in the unit, newest first, with the applications each brought.
///
/// Requires a user session with `referrals.create`.
#[utoipa::path(
    get, path = "/v1/business-units/{business_unit_id}/referral-links", tag = "referrals",
    operation_id = "listReferralLinks",
    params(
        ("business_unit_id" = String, Path, format = "uuid"),
        ("cursor" = Option<String>, Query, description = "The `next_cursor` of the previous page."),
        ("limit" = Option<u32>, Query, minimum = 1, maximum = 100, description = "1 to 100. Default 50."),
    ),
    responses(
        (status = 200, description = "Success.", body = ReferralLinkList),
        (status = 400, description = "Malformed request.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not found.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn list_referral_links(
    State(state): State<AppState>,
    scope: BusinessUnitScope,
    query: Result<Query<ReferralLinkQuery>, QueryRejection>,
) -> Result<Json<ReferralLinkList>, ApiError> {
    let user = referrer(&scope)?;
    let Query(query) = query.map_err(|_| ApiError::MalformedRequest)?;
    let limit = query.limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(ApiError::MalformedRequest);
    }
    let after = query
        .cursor
        .as_deref()
        .map(|text| ListCursor::decode(text).ok_or(ApiError::MalformedRequest))
        .transpose()?;
    let mut tx = scope.ctx.tenant_read_snapshot().await?;
    let links = referrals::list(&mut tx, scope.business_unit.id, user, after, limit).await?;
    let slug = referrals::organization_slug(&mut tx).await?;
    tx.commit().await?;
    let items = links
        .items
        .into_iter()
        .map(|link| {
            Ok(ReferralLinkItem {
                id: link_id(link.id),
                url: link_url(&state, &slug, link.job_id, &link.code)?,
                job: ReferralLinkJob {
                    id: link.job_id.as_uuid(),
                    title: link.job_title,
                    status: link.job_status.into(),
                },
                applications: link.applications,
            })
        })
        .collect::<Result<_, ApiError>>()?;
    Ok(Json(ReferralLinkList {
        items,
        next_cursor: links.next_cursor.map(ListCursor::encode),
    }))
}
