//! Compliance export packs (consent and privacy spec §7.9, ADR 0004 §8).
//!
//! The route, its permission checks, the verification limit, and the tenant transaction live
//! here for both builds. The build's `ComplianceExporter` turns the data of
//! `ats_core::privacy::reports` into the document: the Community build answers
//! `403 enterprise-feature`.

use ats_core::auth::permissions::OrgPermission;
use ats_core::extensions::compliance::{ComplianceError, ComplianceExportRequest, Pack};
use ats_core::ids::BusinessUnitId;
use ats_core::privacy::ai_audit::VerifyThrottle;
use ats_core::privacy::audit::TraceId;
use ats_core::privacy::reports::{Verification, Window};
use ats_core::repo;
use axum::extract::State;
use axum::http::header::CACHE_CONTROL;
use axum::response::IntoResponse;
use axum::{Extension, Json};
use jiff::{SignedDuration, Timestamp};
use serde::Deserialize;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::AuthContext;
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use crate::request_id::RequestId;
use crate::routes::auth::trace_id;

/// The longest period one export covers.
pub const MAX_PERIOD_DAYS: i64 = 366;

/// What to export.
#[derive(Debug, Deserialize, ToSchema)]
pub struct ComplianceExportBody {
    /// `dpo` or `eu_ai_act`. Any other value, `fcra` included, is `422`.
    pub pack: String,
    /// The start of the period, inclusive (RFC 3339).
    #[schema(format = "date-time")]
    pub from: String,
    /// The end of the period, exclusive (RFC 3339). After `from`, at most 366 days later.
    #[schema(format = "date-time")]
    pub to: String,
    /// Only this business unit. Absent: the whole organization.
    #[serde(default)]
    #[schema(value_type = Option<String>, format = "uuid")]
    pub business_unit_id: Option<Uuid>,
}

/// The period of `body`, or the field errors that name what is wrong with it.
fn period(body: &ComplianceExportBody) -> Result<(Timestamp, Timestamp), Vec<FieldError>> {
    let parse = |value: &str, pointer: &str| {
        value.parse::<Timestamp>().map_err(|_| {
            FieldError::with_code(
                pointer,
                "period.invalid_timestamp",
                "Use an RFC 3339 date and time, such as 2026-01-01T00:00:00Z.",
            )
        })
    };
    let from = parse(&body.from, "/from");
    let to = parse(&body.to, "/to");
    match (from, to) {
        (Ok(from), Ok(to)) if to <= from => Err(vec![FieldError::with_code(
            "/to",
            "period.not_after_from",
            "The end of the period must be after its start.",
        )]),
        (Ok(from), Ok(to))
            if to.duration_since(from) > SignedDuration::from_hours(24 * MAX_PERIOD_DAYS) =>
        {
            Err(vec![FieldError::with_code(
                "/to",
                "period.too_long",
                "A period covers at most 366 days.",
            )])
        }
        (Ok(from), Ok(to)) => Ok((from, to)),
        (from, to) => Err([from.err(), to.err()].into_iter().flatten().collect()),
    }
}

/// Export a compliance pack.
///
/// Needs `privacy.read` for `dpo` and `privacy.manage` for `eu_ai_act` (owner and admin users,
/// never an API key). Returns a JSON document with the keys `pack`, `period`, `generated_at`,
/// `notes`, and the sections of the pack. It holds no candidate PII: candidates appear by ID only.
///
/// - `dpo`: the privacy request register with deadline adherence, the consent ledger totals per
///   purpose and notice version, the erasures and retention anonymizations, and the retention
///   setting of every unit.
/// - `eu_ai_act`: the AI audit log of the period with a verification of the whole chain and its
///   head, the inventory of features, providers, and models, the share of AI evaluations with a
///   human review request and their outcomes, and the AI notice versions shown. It runs a chain
///   verification and counts toward the same limit as `POST /v1/ai-audit-logs/verify`: at most 5
///   runs per organization per hour. The `input_digest` of an entry is comparison only.
///
/// Enterprise only: the Community build answers `403` with the `enterprise-feature` type.
#[utoipa::path(
    post,
    path = "/v1/compliance-exports",
    tag = "privacy",
    operation_id = "createComplianceExport",
    request_body = ComplianceExportBody,
    responses(
        (status = 200, description = "The pack as a JSON document.", body = Object, content_type = "application/json"),
        (status = 401, description = "Unauthenticated: no session, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller lacks `privacy.read` (`dpo`) or `privacy.manage` (`eu_ai_act`, every API key); Enterprise Feature: this is the Community build; or CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: `business_unit_id` is not a unit of the organization.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed: an unknown `pack` (`fcra` too), or a `from` and `to` that are not an RFC 3339 period of at most 366 days.", body = ProblemDetails, content_type = "application/problem+json"),
        (
            status = 429,
            description = "Rate Limited: an `eu_ai_act` pack verifies the chain, and the organization ran 5 verifications this hour.",
            body = ProblemDetails,
            content_type = "application/problem+json",
            headers(("Retry-After" = u64, description = "Seconds until the limit resets.")),
        ),
    ),
)]
pub async fn create_compliance_export(
    State(state): State<AppState>,
    ctx: AuthContext,
    request_id: Option<Extension<RequestId>>,
    ApiJson(body): ApiJson<ComplianceExportBody>,
) -> Result<impl IntoResponse, ApiError> {
    ctx.require(OrgPermission::PrivacyRead)?;
    let pack = Pack::parse(&body.pack);
    if pack == Some(Pack::EuAiAct) {
        ctx.require(OrgPermission::PrivacyManage)?;
    }
    let mut errors = Vec::new();
    if pack.is_none() {
        errors.push(FieldError::with_code(
            "/pack",
            "pack.unknown",
            "The pack must be `dpo` or `eu_ai_act`.",
        ));
    }
    let period = period(&body);
    if let Err(period_errors) = &period {
        errors.extend(period_errors.iter().cloned());
    }
    let (Some(pack), Ok((from, to))) = (pack, period) else {
        return Err(ApiError::Validation(errors));
    };
    let exporter = state.extensions.compliance_exporter.clone();
    if !exporter.available() {
        return Err(ApiError::EnterpriseFeature);
    }
    let unit = body.business_unit_id.map(BusinessUnitId::from_uuid);
    let now = state.clock.now();
    let mut tx = ctx.tenant_tx().await?;
    if let Some(unit) = unit
        && repo::business_units::get(&mut tx, unit).await?.is_none()
    {
        return Err(ApiError::NotFound);
    }
    if pack == Pack::EuAiAct
        && let Err(retry_after) = VerifyThrottle::new(state.pool.clone())
            .take(ctx.organization_id, now)
            .await?
    {
        return Err(ApiError::RateLimited { retry_after });
    }
    let request = ComplianceExportRequest {
        pack,
        window: Window { from, to, unit },
        now,
        verification: Verification {
            actor: ctx.actor(),
            trace_id: TraceId::parse(trace_id(&request_id)),
        },
    };
    let document = exporter
        .export(&mut tx, request)
        .await
        .map_err(|error| match error {
            ComplianceError::EnterpriseFeature => ApiError::EnterpriseFeature,
            ComplianceError::Database(error) => error.into(),
        })?;
    tx.commit().await?;
    Ok(([(CACHE_CONTROL, "private, no-store")], Json(document.0)))
}
