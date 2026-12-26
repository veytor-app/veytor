//! Compliance export packs (consent and privacy spec §7.9, ADR 0004 §8).
//!
//! The route, its permission checks, the verification limit, and the tenant transaction live
//! here for both builds. The build's `ComplianceExporter` turns the data of
//! `ats_core::privacy::reports` into the document: the Community build answers
//! `403 enterprise-feature`.

pub mod document;
mod download;

use ats_core::auth::permissions::OrgPermission;
use ats_core::extensions::compliance::{ComplianceError, ComplianceExportRequest, Pack};
use ats_core::ids::BusinessUnitId;
use ats_core::privacy::ai_audit::VerifyThrottle;
use ats_core::privacy::audit::{AuditEvent, NewAuditEntry, Subject, TraceId};
use ats_core::privacy::reports::{Verification, Window};
use ats_core::repo;
use ats_core::tenancy::TenantTx;
use axum::Extension;
use axum::extract::State;
use axum::http::header::{CACHE_CONTROL, CONTENT_LENGTH, CONTENT_TYPE};
use axum::response::IntoResponse;
use jiff::Timestamp;
use serde::Deserialize;
use utoipa::ToSchema;
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::AuthContext;
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use crate::request_id::RequestId;
use crate::routes::auth::trace_id;
use document::ComplianceExportDocument;

/// What to export.
#[derive(Debug, Deserialize, ToSchema)]
pub struct ComplianceExportBody {
    /// `dpo` or `eu_ai_act`. Any other value, `fcra` included, is `422`.
    pub pack: String,
    /// The start of the period, inclusive (RFC 3339).
    #[schema(format = "date-time")]
    pub from: String,
    /// The end of the period, exclusive (RFC 3339). Must be after `from`.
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
        (Ok(from), Ok(to)) => Ok((from, to)),
        (from, to) => Err([from.err(), to.err()].into_iter().flatten().collect()),
    }
}

/// Export a compliance pack.
///
/// Needs `privacy.read` for `dpo` and `privacy.manage` for `eu_ai_act`. Only owner and admin
/// users can export `eu_ai_act`. Returns a JSON document with the keys `pack`, `period`, `generated_at`,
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
/// The response has a fixed download deadline. A download interrupted by the deadline is
/// incomplete. Retry the request to obtain a complete document.
///
/// Enterprise only: the Community build answers `403` with the `enterprise-feature` type.
#[utoipa::path(
    post,
    path = "/v1/compliance-exports",
    extensions(("x-enterprise-module" = json!("advanced_compliance_exports"))),
    tag = "privacy",
    operation_id = "createComplianceExport",
    request_body = ComplianceExportBody,
    responses(
        (status = 200, description = "The pack as a JSON document.", body = ComplianceExportDocument, content_type = "application/json"),
        (status = 401, description = "Unauthenticated: no session, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller lacks `privacy.read` (`dpo`) or `privacy.manage` (`eu_ai_act`, every API key); Enterprise Feature: this is the Community build; or CSRF Rejected: `Origin` is missing or not the public origin.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not Found: `business_unit_id` is not a unit of the organization.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed: an unknown `pack` (`fcra` too), or a `from` and `to` that are not a valid RFC 3339 period.", body = ProblemDetails, content_type = "application/problem+json"),
        (
            status = 429,
            description = "Rate Limited: an `eu_ai_act` pack verifies the chain, and the organization ran 5 verifications this hour.",
            body = ProblemDetails,
            content_type = "application/problem+json",
            headers(("Retry-After" = u64, description = "Seconds until the limit resets.")),
        ),
        (status = 503, description = "Service Unavailable, in one of two cases that `detail` tells apart. Export storage is not configured on this server: only an operator can fix it. Or export admission or spool storage is unavailable: retry later or request a smaller export.", body = ProblemDetails, content_type = "application/problem+json"),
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
    if !exporter.available(ctx.organization_id, ctx.license().at()) {
        return Err(ApiError::EnterpriseFeature);
    }
    let permit = state
        .compliance_export_admission
        .clone()
        .try_acquire_owned()
        .map_err(ApiError::service_unavailable)?;
    let unit = body.business_unit_id.map(BusinessUnitId::from_uuid);
    let now = state.clock.now();
    // Release the unit-validation connection before preparing storage or charging quota.
    if let Some(unit) = unit {
        let mut lookup = ctx.tenant_tx().await?;
        require_unit(&mut lookup, unit).await?;
        lookup.commit().await?;
    }
    let verification = Verification {
        actor: ctx.actor(),
        trace_id: TraceId::parse(trace_id(&request_id)),
    };
    let request = ComplianceExportRequest {
        pack,
        window: Window { from, to, unit },
        now,
        verification: verification.clone(),
    };
    let prepared = exporter.prepare(request).await.map_err(export_error)?;
    if pack == Pack::EuAiAct
        && let Err(retry_after) = VerifyThrottle::new(state.pool.clone())
            .take(ctx.organization_id, now)
            .await?
    {
        return Err(ApiError::RateLimited { retry_after });
    }

    let mut tx = ctx.tenant_write_snapshot().await?;
    if let Some(unit) = unit {
        require_unit(&mut tx, unit).await?;
    }
    let document = prepared.export(&mut tx).await.map_err(export_error)?;
    let subject = unit.map_or_else(
        || Subject::Organization(tx.organization_id()),
        Subject::BusinessUnit,
    );
    repo::audit_logs::append(
        &mut tx,
        &NewAuditEntry {
            business_unit_id: unit,
            actor: verification.actor,
            subject,
            event: AuditEvent::ComplianceExportGenerated { pack, from, to },
            trace_id: verification.trace_id,
            occurred_at: now,
        },
    )
    .await?;
    tx.commit().await?;

    Ok((
        [
            (CACHE_CONTROL, "private, no-store".to_owned()),
            (CONTENT_TYPE, "application/json".to_owned()),
            (CONTENT_LENGTH, document.byte_len.to_string()),
        ],
        download::body(document, permit),
    ))
}

fn export_error(error: ComplianceError) -> ApiError {
    match error {
        ComplianceError::EnterpriseFeature => ApiError::EnterpriseFeature,
        ComplianceError::Database(error) => error.into(),
        ComplianceError::Serialization(error) => ApiError::internal(error),
        ComplianceError::Write(error) => ApiError::internal(error),
        ComplianceError::NotConfigured => ApiError::ComplianceExportNotConfigured,
        ComplianceError::Capacity => ApiError::service_unavailable(error),
    }
}

async fn require_unit(tx: &mut TenantTx, unit: BusinessUnitId) -> Result<(), ApiError> {
    if repo::business_units::get(tx, unit).await?.is_none() {
        return Err(ApiError::NotFound);
    }
    Ok(())
}
