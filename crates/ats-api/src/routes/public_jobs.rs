//! The public job pages (job requisitions spec §7.6; ADR 0005 §2): `GET
//! /v1/public/organizations/{organization_slug}/jobs` and `…/jobs/{job_id}`. No credential: the
//! routes are in the `AuthContext` allowlist, and a handler never holds a transaction. Each
//! calls one `ats-core` function, which reads only `open` jobs in a read-only transaction scoped
//! to the organization of the slug.
//!
//! Every way of finding nothing is one [`PublicNotFound`]: an unknown slug, another
//! organization's job, a job that is not `open`, an organization with no open job, and a job ID
//! that is not a UUID. Its body is the same for all of them, `instance` included, and it carries
//! `Cache-Control: no-store` like every answer of these routes, so an unpublished or closed job
//! disappears at once. No weights, knockout questions, scorecard, approvals, openings, or user
//! or API key IDs are ever in a response.

use ats_core::ids::JobId;
use ats_core::jobs::distribution;
use ats_core::jobs::drafts::{self, ListCursor};
use ats_core::jobs::feed;
use ats_core::jobs::public::{
    self, JobFilters, Page, PublicError, PublicJob, PublicJobList, PublicJobSummary,
};
use axum::Json;
use axum::extract::rejection::{PathRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use crate::app::AppState;
use crate::career_site_contract::{CareerSiteJobFacets, CareerSiteJobFilters};
use crate::error::{ApiError, FixedInstance, ProblemDetails};
use crate::routes::jobs::{
    DEFAULT_LIMIT, JobLanguageName, LocationBody, MAX_LIMIT, SalaryBody, WorkplaceTypeName,
};

/// The `instance` of the one public `404`: the same for every route and every cause.
pub const NOT_FOUND_INSTANCE: &str = "/v1/public/organizations";

/// The one answer of a public job route that finds nothing.
#[derive(Debug, Clone, Copy)]
pub struct PublicNotFound;

impl IntoResponse for PublicNotFound {
    fn into_response(self) -> Response {
        let mut response = ApiError::NotFound.into_response();
        response
            .extensions_mut()
            .insert(FixedInstance(NOT_FOUND_INSTANCE));
        response
            .headers_mut()
            .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
        response
    }
}

/// What a public job route answers with when it is not a `200`.
#[derive(Debug)]
pub enum PublicRouteError {
    NotFound,
    Other(ApiError),
}

impl IntoResponse for PublicRouteError {
    fn into_response(self) -> Response {
        match self {
            Self::NotFound => PublicNotFound.into_response(),
            Self::Other(err) => no_store(err),
        }
    }
}

impl From<PublicError> for PublicRouteError {
    fn from(err: PublicError) -> Self {
        match err {
            PublicError::NotFound => Self::NotFound,
            PublicError::Db(err) => Self::Other(err.into()),
        }
    }
}

/// The organization a public page belongs to.
#[derive(Debug, Serialize, ToSchema)]
pub struct PublicOrganizationBody {
    pub name: String,
}

/// The business unit that opens a job, by its public display name only.
#[derive(Debug, Serialize, ToSchema)]
pub struct PublicBusinessUnitBody {
    /// The unit's `branding_config.display_name`, else the organization's name.
    pub display_name: String,
}

/// A contract type of the job's pack.
#[derive(Debug, Serialize, ToSchema)]
pub struct PublicContractTypeBody {
    pub id: String,
    /// The `en-US` label.
    pub label: String,
}

/// A job in the public list.
#[derive(Debug, Serialize, ToSchema)]
pub struct PublicJobSummaryBody {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub title: String,
    pub language: JobLanguageName,
    pub business_unit: PublicBusinessUnitBody,
    pub location: LocationBody,
    pub workplace_type: WorkplaceTypeName,
    pub contract_type: Option<PublicContractTypeBody>,
    /// `null` when no salary is stated.
    pub salary: Option<SalaryBody>,
    pub department: Option<String>,
    /// The unit's slug when its career site is published.
    pub career_site_slug: Option<String>,
    /// When the job was approved.
    #[schema(format = "date-time")]
    pub opened_at: String,
}

/// A requirement of a job: no ID and no weight.
#[derive(Debug, Serialize, ToSchema)]
pub struct PublicRequirementBody {
    pub name: String,
    pub description: String,
    pub must_have: bool,
}

/// A job's public page.
#[derive(Debug, Serialize, ToSchema)]
pub struct PublicJobBody {
    #[serde(flatten)]
    pub summary: PublicJobSummaryBody,
    /// Plain text: blank lines separate paragraphs, and lines starting with `- ` are list items.
    /// Never HTML.
    pub description: String,
    /// The postal code of the job's location, or `null`.
    #[schema(required = true)]
    pub postal_code: Option<String>,
    /// Until when the posting is offered to search engines, or `null`.
    #[schema(required = true, format = "date-time")]
    pub valid_through: Option<String>,
    pub requirements: Vec<PublicRequirementBody>,
    /// The schema.org `JobPosting` of the job. Escape `<`, `>`, `&`, U+2028, and U+2029 as
    /// `\u` sequences before writing it into a `script` element. `null` once `valid_through` has
    /// passed, and when the server has no public origin configured.
    #[schema(required = true, value_type = Option<std::collections::BTreeMap<String, serde_json::Value>>)]
    pub posting_json_ld: Option<serde_json::Value>,
    /// The `form_revision` of the application form.
    #[schema(required = false)]
    pub form_revision: String,
}

/// A page of an organization's open jobs.
#[derive(Debug, Serialize, ToSchema)]
pub struct PublicJobListBody {
    pub organization: PublicOrganizationBody,
    /// Newest `opened_at` first.
    pub items: Vec<PublicJobSummaryBody>,
    /// Pass it as `cursor` for the next page; `null` on the last page.
    pub next_cursor: Option<String>,
    /// Present when `career_site` was given: what its open roles can be filtered by.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub facets: Option<CareerSiteJobFacets>,
}

/// Query parameters of the public list.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct PublicListQuery {
    /// The `next_cursor` of the previous page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// 1 to 100. Default 50.
    #[serde(default)]
    #[param(minimum = 1, maximum = 100)]
    pub limit: Option<u32>,
}

fn summary_body(job: PublicJobSummary) -> PublicJobSummaryBody {
    PublicJobSummaryBody {
        id: job.id.as_uuid(),
        title: job.title,
        language: job.language.into(),
        business_unit: PublicBusinessUnitBody {
            display_name: job.business_unit_display_name,
        },
        location: LocationBody {
            country_code: job.location.country_code,
            subdivision_code: job.location.subdivision_code,
            city: job.location.city,
        },
        workplace_type: job.workplace_type.into(),
        contract_type: job.contract_type.map(|kind| PublicContractTypeBody {
            id: kind.id,
            label: kind.label,
        }),
        salary: job.salary.map(|salary| SalaryBody {
            min_cents: salary.min_minor_units,
            max_cents: salary.max_minor_units,
            currency: salary.currency,
            period: salary.period.into(),
        }),
        department: job.department,
        career_site_slug: job.career_site_slug,
        opened_at: job.opened_at.to_string(),
    }
}

fn list_body(list: PublicJobList) -> PublicJobListBody {
    PublicJobListBody {
        organization: PublicOrganizationBody {
            name: list.organization_name,
        },
        items: list.items.into_iter().map(summary_body).collect(),
        next_cursor: list.next_cursor.map(ListCursor::encode),
        facets: list.facets.map(|facets| CareerSiteJobFacets {
            countries: facets.countries,
            departments: facets.departments,
        }),
    }
}

fn job_body(job: PublicJob, public_origin: Option<&str>, now: jiff::Timestamp) -> PublicJobBody {
    let posting_json_ld =
        public_origin.and_then(|origin| distribution::job_posting(&job, origin, now));
    PublicJobBody {
        posting_json_ld,
        summary: summary_body(job.summary),
        description: job.description,
        postal_code: job.postal_code,
        valid_through: job.valid_through.map(|at| at.to_string()),
        form_revision: job.form_revision,
        requirements: job
            .requirements
            .into_iter()
            .map(|r| PublicRequirementBody {
                name: r.name,
                description: r.description,
                must_have: r.must_have,
            })
            .collect(),
    }
}

pub(crate) fn no_store<T: IntoResponse>(body: T) -> Response {
    let mut response = body.into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// An organization's open jobs.
///
/// Public: no credential. Only `open` jobs exist here. An unknown organization, an organization
/// with no open job, and anything else without a job to show all get the same `404`.
#[utoipa::path(
    get,
    path = "/v1/public/organizations/{organization_slug}/jobs",
    tag = "public-jobs",
    operation_id = "listPublicJobs",
    params(
        ("organization_slug" = String, Path, description = "The organization's slug."),
        PublicListQuery,
        CareerSiteJobFilters,
    ),
    responses(
        (status = 200, description = "A page of the organization's open jobs.", body = PublicJobListBody),
        (status = 400, description = "Malformed Request: `limit` is outside 1 to 100, `cursor` is not one this API returned, or a filter holds a control character.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: the same answer for an unknown organization and for an organization without an open job.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn list_public_jobs(
    State(state): State<AppState>,
    slug: Result<Path<String>, PathRejection>,
    query: Result<Query<PublicListQuery>, QueryRejection>,
    filters: Result<Query<CareerSiteJobFilters>, QueryRejection>,
) -> Result<Response, PublicRouteError> {
    let Path(slug) = slug.map_err(|_| PublicRouteError::NotFound)?;
    let Query(query) = query.map_err(|_| PublicRouteError::Other(ApiError::MalformedRequest))?;
    let Query(filters) =
        filters.map_err(|_| PublicRouteError::Other(ApiError::MalformedRequest))?;
    if [&filters.country_code, &filters.department]
        .into_iter()
        .flatten()
        .any(|value| drafts::has_control_characters(value, false))
    {
        return Err(PublicRouteError::Other(ApiError::MalformedRequest));
    }
    let filters = JobFilters {
        career_site: filters.career_site,
        country_code: filters.country_code,
        department: filters.department,
    };
    let limit = query.limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(PublicRouteError::Other(ApiError::MalformedRequest));
    }
    let after = query
        .cursor
        .as_deref()
        .map(|text| ListCursor::decode(text).ok_or(ApiError::MalformedRequest))
        .transpose()
        .map_err(PublicRouteError::Other)?;
    let list = public::list_open(&state.pool, &slug, Page { after, limit }, &filters).await?;
    Ok(no_store((StatusCode::OK, Json(list_body(list)))))
}

/// An open job.
///
/// Public: no credential. A job in any status but `open`, another organization's job, an unknown
/// job, and an unknown organization all get the same `404`.
#[utoipa::path(
    get,
    path = "/v1/public/organizations/{organization_slug}/jobs/{job_id}",
    tag = "public-jobs",
    operation_id = "getPublicJob",
    params(
        ("organization_slug" = String, Path, description = "The organization's slug."),
        ("job_id" = String, Path, format = "uuid", description = "The job's ID."),
    ),
    responses(
        (status = 200, description = "The open job.", body = PublicJobBody),
        (status = 404, description = "Not Found: the same answer whatever the cause.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_public_job(
    State(state): State<AppState>,
    path: Result<Path<(String, String)>, PathRejection>,
) -> Result<Response, PublicRouteError> {
    let Path((slug, raw_id)) = path.map_err(|_| PublicRouteError::NotFound)?;
    let id = Uuid::parse_str(&raw_id)
        .map(JobId::from_uuid)
        .map_err(|_| PublicRouteError::NotFound)?;
    let job = public::get_open(&state.pool, &state.digest_keys, &slug, id).await?;
    let body = job_body(job, state.auth.public_origin.as_deref(), state.clock.now());
    Ok(no_store((StatusCode::OK, Json(body))))
}

/// Query parameters of the feed.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct FeedQuery {
    /// Limit the feed to the unit with this published career site.
    #[serde(default)]
    pub career_site: Option<String>,
}

/// The XML feed of an organization's open jobs, for job boards.
///
/// Public: no credential. Newest first, at most 5,000 jobs. An unknown organization and an
/// organization with no open job get the same `404` as every public read. A job whose
/// `valid_through` has passed is not in the feed.
#[utoipa::path(
    get,
    path = "/v1/public/organizations/{organization_slug}/feeds/jobs.xml",
    tag = "public-jobs",
    operation_id = "getJobFeed",
    params(("organization_slug" = String, Path, description = "The organization's slug."), FeedQuery),
    responses(
        (status = 200, description = "The feed.", body = String, content_type = "application/xml"),
        (status = 400, description = "Malformed request.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: the same answer whatever the cause.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_job_feed(
    State(state): State<AppState>,
    slug: Result<Path<String>, PathRejection>,
    query: Result<Query<FeedQuery>, QueryRejection>,
) -> Result<Response, PublicRouteError> {
    let Path(slug) = slug.map_err(|_| PublicRouteError::NotFound)?;
    let Query(query) = query.map_err(|_| PublicRouteError::Other(ApiError::MalformedRequest))?;
    let found = public::feed(
        &state.pool,
        &slug,
        query.career_site.as_deref(),
        state.clock.now(),
    )
    .await?;
    let origin = state.auth.public_origin.as_deref().ok_or_else(|| {
        PublicRouteError::Other(ApiError::service_unavailable(
            "no public origin is configured",
        ))
    })?;
    let body = feed::job_feed(
        &found.organization_name,
        &found.organization_slug,
        origin,
        state.clock.now(),
        &found.jobs,
    );
    Ok((
        [
            (CONTENT_TYPE, "application/xml; charset=utf-8"),
            (CACHE_CONTROL, "public, max-age=300"),
        ],
        body,
    )
        .into_response())
}
