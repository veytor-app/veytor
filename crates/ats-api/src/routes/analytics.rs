//! The recruiting dashboards and their drill-down (analytics spec §7.2 and §7.9). Both are
//! organization-level reads of the business units the caller may see.

use std::time::Duration;

use ats_core::analytics::{
    self, AnalyticsError, AnalyticsSnapshot, DEFAULT_FEEDBACK_SLA_HOURS, Dashboard,
    DashboardRequest, DrilldownItem, DrilldownRequest, Measure, Period, Widget,
};
use ats_core::auth::permissions::{AuthError, OrgPermission, UnitPermission};
use ats_core::db::DbError;
use ats_core::extensions::pii::PiiField;
use ats_core::ids::{BusinessUnitId, JobId, OrganizationId};
use axum::extract::{Path, Query, State};
use axum::http::header;
use axum::{Json, response::IntoResponse};
use jiff::civil::Date;
use serde::Serialize;
use tokio::sync::OwnedSemaphorePermit;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::app::{ANALYTICS_WAIT, AppState};
use crate::auth::AuthContext;
use crate::error::{ApiError, FieldError, ProblemDetails};

/// How long a client waits after a statement passed the analytics ceiling, or after the
/// analytics gate refused it.
const RETRY_AFTER: Duration = Duration::from_secs(5);

#[derive(Debug, Serialize, ToSchema)]
pub struct AnalyticsPeriod {
    #[schema(format = "date")]
    pub from: String,
    #[schema(format = "date")]
    pub to: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct AnalyticsDashboard {
    pub dashboard: String,
    /// The database time of the snapshot every widget was read from.
    #[schema(format = "date-time")]
    pub as_of: String,
    pub period: AnalyticsPeriod,
    #[schema(value_type = Vec<String>)]
    pub business_unit_ids: Vec<Uuid>,
    pub widgets: Vec<Widget>,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct DrilldownJob {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub title: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct DrilldownCandidate {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    /// `null` for an anonymized candidate, or when the caller sees the name masked.
    pub display_name: Option<String>,
    pub anonymized: bool,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct DrilldownStage {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    pub name: Option<String>,
    pub default_key: Option<String>,
    pub category: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct DrilldownApplication {
    #[schema(value_type = String, format = "uuid")]
    pub application_id: Uuid,
    /// The offer the row counts, in the offer funnel only: an application can have more than one.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schema(value_type = Option<String>, format = "uuid")]
    pub offer_id: Option<Uuid>,
    #[schema(value_type = String, format = "uuid")]
    pub business_unit_id: Uuid,
    pub job: DrilldownJob,
    pub candidate: DrilldownCandidate,
    pub current_stage: DrilldownStage,
    pub source: String,
    #[schema(format = "date-time")]
    pub created_at: String,
    /// The time the bar counts: the hire for hires, the offer's step for the offer funnel,
    /// the creation otherwise.
    #[schema(format = "date-time")]
    pub event_at: String,
}

#[derive(Debug, Serialize, ToSchema)]
pub struct AnalyticsDrilldown {
    /// The number on the bar or cell for the same filters.
    pub total: i64,
    pub items: Vec<DrilldownApplication>,
    pub next_cursor: Option<String>,
}

/// The query of a request. `business_unit_id` repeats, so it is read as pairs.
struct Parameters(Vec<(String, String)>);

impl Parameters {
    /// A parameter given at most once.
    fn one(&self, name: &str) -> Result<Option<&str>, ApiError> {
        let mut values = self.0.iter().filter(|(key, _)| key == name);
        let value = values.next().map(|(_, value)| value.as_str());
        match values.next() {
            Some(_) => Err(ApiError::MalformedRequest),
            None => Ok(value),
        }
    }

    fn date(&self, name: &str) -> Result<Option<Date>, ApiError> {
        self.one(name)?
            .map(|text| {
                // `YYYY-MM-DD` only: the parser would take a time after the date too.
                (text.len() == 10)
                    .then(|| text.parse().ok())
                    .flatten()
                    .ok_or(ApiError::MalformedRequest)
            })
            .transpose()
    }

    fn units(&self) -> Result<Vec<BusinessUnitId>, ApiError> {
        let mut units: Vec<BusinessUnitId> = self
            .0
            .iter()
            .filter(|(key, _)| key == "business_unit_id")
            .map(|(_, value)| {
                Uuid::parse_str(value)
                    .map(BusinessUnitId::from_uuid)
                    .map_err(|_| ApiError::MalformedRequest)
            })
            .collect::<Result<_, _>>()?;
        units.sort_unstable_by_key(|unit| unit.as_uuid());
        units.dedup();
        Ok(units)
    }

    fn job(&self) -> Result<Option<JobId>, ApiError> {
        self.one("job_id")?
            .map(|text| {
                Uuid::parse_str(text)
                    .map(JobId::from_uuid)
                    .map_err(|_| ApiError::MalformedRequest)
            })
            .transpose()
    }
}

/// The filters of a dashboard and of its drill-down, parsed and checked before the database
/// is read.
struct Filters {
    dashboard: Dashboard,
    period: Period,
    requested: Vec<BusinessUnitId>,
    job: Option<JobId>,
    feedback_sla_hours: u16,
}

/// `feedback_sla_hours`: `interviews` only, 1 to 336, default 48.
fn feedback_sla_hours(dashboard: Dashboard, parameters: &Parameters) -> Result<u16, ApiError> {
    let Some(text) = parameters.one("feedback_sla_hours")? else {
        return Ok(DEFAULT_FEEDBACK_SLA_HOURS);
    };
    if dashboard != Dashboard::Interviews
        || text.is_empty()
        || !text.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Err(ApiError::MalformedRequest);
    }
    text.parse::<u16>()
        .ok()
        .filter(|hours| (1..=336).contains(hours))
        .ok_or_else(|| {
            ApiError::Validation(vec![FieldError::new(
                "/feedback_sla_hours",
                "Choose from one to 336 hours.",
            )])
        })
}

fn filters(
    state: &AppState,
    ctx: &AuthContext,
    dashboard: Dashboard,
    parameters: &Parameters,
) -> Result<Filters, ApiError> {
    if dashboard == Dashboard::TalentPrivacy {
        ctx.require(OrgPermission::PrivacyRead)?;
    }
    let job = parameters.job()?;
    if job.is_some() && dashboard != Dashboard::JobsFunnel {
        return Err(ApiError::MalformedRequest);
    }
    let period = Period::resolve(
        parameters.date("from")?,
        parameters.date("to")?,
        state.clock.now(),
    )
    .map_err(|_| ApiError::AnalyticsPeriodInvalid)?;
    Ok(Filters {
        dashboard,
        feedback_sla_hours: feedback_sla_hours(dashboard, parameters)?,
        period,
        requested: parameters.units()?,
        job,
    })
}

/// The units a request covers (spec §6.1): those it names, each of which needs `permissions`,
/// or else every unit where the caller holds `analytics.read`. A unit of another organization
/// is `404`, and so is an archived one without `business_units.manage`. `talent_privacy` covers
/// the whole organization.
async fn resolve_units(
    ctx: &AuthContext,
    snapshot: &mut AnalyticsSnapshot,
    filters: &Filters,
    listing: bool,
) -> Result<Vec<BusinessUnitId>, ApiError> {
    let all = snapshot.business_units().await?;
    if filters.dashboard == Dashboard::TalentPrivacy {
        return Ok(all.into_iter().map(|(unit, _)| unit).collect());
    }
    let manages = ctx.require(OrgPermission::BusinessUnitsManage).is_ok();
    let all: Vec<_> = all
        .into_iter()
        .filter(|(_, archived)| manages || !archived)
        .map(|(unit, _)| unit)
        .collect();
    let units = if filters.requested.is_empty() {
        let visible: Vec<_> = all
            .into_iter()
            .filter(|unit| ctx.require_in(*unit, UnitPermission::AnalyticsRead).is_ok())
            .collect();
        if visible.is_empty() {
            return Err(AuthError::Forbidden.into());
        }
        visible
    } else {
        if !filters.requested.iter().all(|unit| all.contains(unit)) {
            return Err(ApiError::NotFound);
        }
        for unit in &filters.requested {
            ctx.require_in(*unit, UnitPermission::AnalyticsRead)?;
        }
        filters.requested.clone()
    };
    if listing {
        // A list never leaves out a unit the number counts.
        for unit in &units {
            ctx.require_in(*unit, UnitPermission::ApplicationsRead)?;
        }
    }
    Ok(units)
}

/// A place among the analytics requests that run at once, held until the snapshot is finished.
/// Take it before the snapshot takes a connection and reads the database time.
/// The organizations take turns, and each refusal is logged so that they can be counted.
async fn admit(
    state: &AppState,
    organization: OrganizationId,
    dashboard: Dashboard,
) -> Result<OwnedSemaphorePermit, ApiError> {
    state
        .analytics_gate
        .enter(organization, ANALYTICS_WAIT)
        .await
        .map_err(|refusal| {
            tracing::warn!(
                reason = refusal.as_str(),
                dashboard = dashboard.as_str(),
                "an analytics request was refused at the gate"
            );
            ApiError::lock_timeout(RETRY_AFTER)
        })
}

fn analytics_error(
    error: AnalyticsError,
    snapshot: &AnalyticsSnapshot,
    dashboard: Dashboard,
) -> ApiError {
    match error {
        AnalyticsError::NotFound => ApiError::NotFound,
        AnalyticsError::NotDrillable => ApiError::MalformedRequest,
        AnalyticsError::Database(DbError::BudgetExceeded) => {
            tracing::warn!(
                dashboard = dashboard.as_str(),
                widget = snapshot.last_widget(),
                "an analytics statement passed its time limit"
            );
            ApiError::lock_timeout(RETRY_AFTER)
        }
        AnalyticsError::Database(error) => error.into(),
    }
}

#[utoipa::path(
    get, path = "/v1/analytics/dashboards/{dashboard}", tag = "analytics",
    operation_id = "getAnalyticsDashboard",
    description = "The widgets of a recruiting dashboard, computed from live data. Requires analytics.read in every included business unit; talent_privacy requires privacy.read and covers the whole organization.",
    params(
        ("dashboard" = String, Path, description = "executive, jobs_funnel, sourcing, talent_privacy, interviews, or offers"),
        ("from" = Option<String>, Query, format = "date", description = "First day of the period (UTC). Default: 89 days before `to`."),
        ("to" = Option<String>, Query, format = "date", description = "Last day of the period (UTC). Default: today."),
        ("business_unit_id" = Option<Vec<String>>, Query, description = "Repeatable. Default: every unit where the caller holds analytics.read. Ignored by talent_privacy."),
        ("job_id" = Option<String>, Query, format = "uuid", description = "jobs_funnel only: show this job's funnel."),
        ("feedback_sla_hours" = Option<u16>, Query, minimum = 1, maximum = 336, description = "interviews only: the hours within which feedback is on time, 1 to 336, default 48."),
    ),
    responses(
        (status = 200, description = "The dashboard.", body = AnalyticsDashboard),
        (status = 400, description = "Malformed query.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Unknown dashboard, or a unit or job outside the caller's scope.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "analytics-period-invalid, or feedback_sla_hours outside 1 to 336.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "The data could not be read in time; retry.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_analytics_dashboard(
    State(state): State<AppState>,
    ctx: AuthContext,
    Path(raw_dashboard): Path<String>,
    Query(query): Query<Vec<(String, String)>>,
) -> Result<impl IntoResponse, ApiError> {
    let dashboard = Dashboard::parse(&raw_dashboard).ok_or(ApiError::NotFound)?;
    let filters = filters(&state, &ctx, dashboard, &Parameters(query))?;
    let admission = admit(&state, ctx.organization_id, filters.dashboard).await?;
    let mut snapshot = ctx
        .analytics_snapshot(state.analytics_statement_timeout, state.lock_timeout)
        .await?;
    let units = resolve_units(&ctx, &mut snapshot, &filters, false).await?;
    let request = DashboardRequest {
        dashboard,
        units,
        period: filters.period,
        job: filters.job,
        feedback_sla_hours: filters.feedback_sla_hours,
    };
    let widgets = analytics::dashboard(&mut snapshot, &request)
        .await
        .map_err(|error| analytics_error(error, &snapshot, dashboard))?;
    let as_of = snapshot.as_of().to_string();
    snapshot.finish().await?;
    drop(admission);
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(AnalyticsDashboard {
            dashboard: dashboard.as_str().to_owned(),
            as_of,
            period: AnalyticsPeriod {
                from: request.period.from.to_string(),
                to: request.period.to.to_string(),
            },
            business_unit_ids: request.units.iter().map(|unit| unit.as_uuid()).collect(),
            widgets,
        }),
    ))
}

fn page_limit(limit: Option<&str>) -> Result<u16, ApiError> {
    let limit = limit.unwrap_or("50");
    if limit.is_empty() || !limit.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(ApiError::MalformedRequest);
    }
    limit
        .parse::<u16>()
        .ok()
        .filter(|limit| (1..=100).contains(limit))
        .ok_or_else(|| {
            ApiError::Validation(vec![FieldError::new(
                "/limit",
                "Choose a page size from one to 100.",
            )])
        })
}

/// The application as the caller may see it: the name is masked as on the board.
fn drilldown_item(
    state: &AppState,
    ctx: &AuthContext,
    item: DrilldownItem,
) -> DrilldownApplication {
    let unit = BusinessUnitId::from_uuid(item.business_unit_id);
    let display_name = item
        .full_name
        .filter(|_| !item.anonymized)
        .and_then(|name| {
            state
                .extensions
                .pii_masker
                .mask(ctx.viewer(), unit, PiiField::FullName, &name)
                .into_option()
        });
    DrilldownApplication {
        application_id: item.application_id,
        offer_id: item.offer_id,
        business_unit_id: item.business_unit_id,
        job: DrilldownJob {
            id: item.job_id,
            title: item.job_title,
        },
        candidate: DrilldownCandidate {
            id: item.candidate_id,
            display_name,
            anonymized: item.anonymized,
        },
        current_stage: DrilldownStage {
            id: item.stage_id,
            name: item.stage_name,
            default_key: item.stage_default_key,
            category: item.stage_category,
        },
        source: item.source,
        created_at: item.created_at.to_string(),
        event_at: item.event_at.to_string(),
    }
}

#[utoipa::path(
    get, path = "/v1/analytics/drilldown", tag = "analytics",
    operation_id = "getAnalyticsDrilldown",
    description = "The applications behind a funnel bar or a breakdown cell, with the dashboard's own filters. Requires analytics.read and applications.read in every included business unit.",
    params(
        ("dashboard" = String, Query, description = "executive, jobs_funnel, sourcing, or offers"),
        ("widget" = String, Query, description = "The widget's key: a funnel (funnel, offer_funnel) or a drillable breakdown (jobs, sources, hires_by_source, job_boards)."),
        ("bar" = String, Query, description = "The bar's or row's key; offer_funnel: created, approved, sent, or accepted."),
        ("measure" = Option<String>, Query, description = "A funnel: reached (default), moved_on, or did_not_move_on. A breakdown: applications, reached_interview, or hires."),
        ("from" = Option<String>, Query, format = "date"),
        ("to" = Option<String>, Query, format = "date"),
        ("business_unit_id" = Option<Vec<String>>, Query, description = "Repeatable."),
        ("job_id" = Option<String>, Query, format = "uuid", description = "jobs_funnel only."),
        ("cursor" = Option<String>, Query),
        ("limit" = Option<u16>, Query, description = "1 to 100, default 50."),
    ),
    responses(
        (status = 200, description = "A page of the list.", body = AnalyticsDrilldown),
        (status = 400, description = "Malformed query or cursor, or a widget or bar that is not drillable.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "A unit or job outside the caller's scope.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "analytics-period-invalid, or an invalid limit.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "The data could not be read in time; retry.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_analytics_drilldown(
    State(state): State<AppState>,
    ctx: AuthContext,
    Query(query): Query<Vec<(String, String)>>,
) -> Result<impl IntoResponse, ApiError> {
    let parameters = Parameters(query);
    let required = |name| parameters.one(name)?.ok_or(ApiError::MalformedRequest);
    let dashboard = Dashboard::parse(required("dashboard")?)
        .filter(|dashboard| *dashboard != Dashboard::TalentPrivacy)
        .ok_or(ApiError::MalformedRequest)?;
    let widget = required("widget")?.to_owned();
    let bar = required("bar")?.to_owned();
    let measure = parameters
        .one("measure")?
        .map(|text| Measure::parse(text).ok_or(ApiError::MalformedRequest))
        .transpose()?;
    let cursor = parameters
        .one("cursor")?
        .map(|text| analytics::decode_cursor(text).ok_or(ApiError::MalformedRequest))
        .transpose()?;
    let limit = page_limit(parameters.one("limit")?)?;
    let filters = filters(&state, &ctx, dashboard, &parameters)?;
    // Refused here, a request that the fixed sets cannot answer never waits at the gate.
    analytics::check_drilldown(dashboard, &widget, &bar, measure, filters.job)
        .map_err(|_| ApiError::MalformedRequest)?;
    let admission = admit(&state, ctx.organization_id, filters.dashboard).await?;

    let mut snapshot = ctx
        .analytics_snapshot(state.analytics_statement_timeout, state.lock_timeout)
        .await?;
    let units = resolve_units(&ctx, &mut snapshot, &filters, true).await?;
    let request = DrilldownRequest {
        filters: DashboardRequest {
            dashboard,
            units,
            period: filters.period,
            job: filters.job,
            feedback_sla_hours: filters.feedback_sla_hours,
        },
        widget,
        bar,
        measure,
        cursor,
        limit,
    };
    let page = analytics::drilldown(&mut snapshot, &request)
        .await
        .map_err(|error| analytics_error(error, &snapshot, dashboard))?;
    snapshot.finish().await?;
    drop(admission);
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(AnalyticsDrilldown {
            total: page.total,
            items: page
                .items
                .into_iter()
                .map(|item| drilldown_item(&state, &ctx, item))
                .collect(),
            next_cursor: page.next_cursor,
        }),
    ))
}
