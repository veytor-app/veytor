//! The compliance audit trail (consent and privacy spec §7.7): every privacy-relevant action by
//! staff, candidates, and the system, newest first. Rows hold IDs and closed-set values only.

use crate::error::Query;
use ats_core::auth::permissions::OrgPermission;
use ats_core::privacy::audit::{AuditAction, AuditCursor, AuditEntry, AuditFilter};
use ats_core::repo;
use axum::Json;
use axum::extract::State;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::AuthContext;
use crate::error::{ApiError, ProblemDetails};

/// The default and the largest page.
pub const DEFAULT_LIMIT: u32 = 50;
pub const MAX_LIMIT: u32 = 100;

/// Who acted.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct AuditActor {
    /// `user`, `api_key`, `candidate`, or `system`.
    pub kind: String,
    /// `null` for `system`.
    #[schema(value_type = Option<String>, format = "uuid")]
    pub id: Option<Uuid>,
}

/// What the action was about.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct AuditSubject {
    /// Such as `candidate`.
    pub kind: String,
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
}

/// One row of the trail.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct AuditLogEntry {
    #[schema(value_type = String, format = "uuid")]
    pub id: Uuid,
    #[schema(value_type = Option<String>, format = "uuid")]
    pub business_unit_id: Option<Uuid>,
    pub actor: AuditActor,
    /// One of the actions of the spec, such as `consent.granted`.
    pub action: String,
    pub subject: AuditSubject,
    /// Typed per action: IDs, purposes, versions, and outcomes only, never personal data.
    #[schema(value_type = std::collections::BTreeMap<String, serde_json::Value>)]
    pub details: serde_json::Value,
    /// The request ID of the request that caused it, when Veytor generated it.
    pub trace_id: Option<String>,
    #[schema(format = "date-time")]
    pub occurred_at: String,
}

/// A page of the trail.
#[derive(Debug, Serialize, ToSchema)]
pub struct AuditLogList {
    /// Newest first.
    pub items: Vec<AuditLogEntry>,
    /// Pass it as `cursor` for the next page; `null` on the last page.
    pub next_cursor: Option<String>,
}

/// Query parameters of the trail.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListAuditLogsQuery {
    /// Only rows about subjects of this kind, such as `candidate`.
    #[serde(default)]
    pub subject_kind: Option<String>,
    /// Only rows about this subject.
    #[serde(default)]
    #[param(value_type = Option<String>, format = "uuid")]
    pub subject_id: Option<Uuid>,
    /// Only rows of this action, such as `consent.granted`.
    #[serde(default)]
    pub action: Option<String>,
    /// The `next_cursor` of the previous page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// 1 to 100. Default 50.
    #[serde(default)]
    #[param(minimum = 1, maximum = 100)]
    pub limit: Option<u32>,
}

fn entry(row: AuditEntry) -> AuditLogEntry {
    let text = |value: &serde_json::Value, key: &str| {
        value
            .get(key)
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_owned()
    };
    let uuid = |value: &serde_json::Value| {
        value
            .get("id")
            .and_then(|v| v.as_str())
            .and_then(|id| Uuid::try_parse(id).ok())
    };
    AuditLogEntry {
        id: row.id.as_uuid(),
        business_unit_id: row.business_unit_id.map(|id| id.as_uuid()),
        actor: AuditActor {
            kind: text(&row.actor, "kind"),
            id: uuid(&row.actor),
        },
        action: row.action,
        subject: AuditSubject {
            kind: text(&row.subject, "kind"),
            id: uuid(&row.subject).unwrap_or_default(),
        },
        details: row.details,
        trace_id: row.trace_id,
        occurred_at: row.occurred_at.to_string(),
    }
}

/// The compliance audit trail.
///
/// Needs `privacy.read`. Newest first, `limit` per page (default 50, at most 100); pass
/// `next_cursor` back as `cursor` for the next page.
#[utoipa::path(
    get,
    path = "/v1/audit-logs",
    tag = "privacy",
    operation_id = "listAuditLogs",
    params(ListAuditLogsQuery),
    responses(
        (status = 200, description = "A page of the organization's trail.", body = AuditLogList),
        (status = 400, description = "Malformed Request: a query parameter has the wrong type, `limit` is outside 1 to 100, `action` is not an action of the trail, or `cursor` is not one this API returned.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 401, description = "Unauthenticated: no session, or it expired or ended.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Forbidden: the caller lacks `privacy.read`.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn list_audit_logs(
    State(_state): State<AppState>,
    ctx: AuthContext,
    Query(query): Query<ListAuditLogsQuery>,
) -> Result<Json<AuditLogList>, ApiError> {
    ctx.require(OrgPermission::PrivacyRead)?;
    let limit = query.limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(ApiError::MalformedQuery);
    }
    let action = query
        .action
        .as_deref()
        .map(|name| AuditAction::parse(name).ok_or(ApiError::MalformedQuery))
        .transpose()?;
    let after = query
        .cursor
        .as_deref()
        .map(|text| AuditCursor::decode(text).ok_or(ApiError::MalformedQuery))
        .transpose()?;
    let filter = AuditFilter {
        subject_kind: query.subject_kind,
        subject_id: query.subject_id,
        action,
    };
    let mut tx = ctx.tenant_tx().await?;
    let mut rows = repo::audit_logs::list(&mut tx, &filter, after, limit + 1).await?;
    tx.commit().await?;
    let more = rows.len() > limit as usize;
    rows.truncate(limit as usize);
    let next_cursor = rows.last().filter(|_| more).map(|last| {
        AuditCursor {
            occurred_at: last.occurred_at,
            id: last.id,
        }
        .encode()
    });
    Ok(Json(AuditLogList {
        items: rows.into_iter().map(entry).collect(),
        next_cursor,
    }))
}
