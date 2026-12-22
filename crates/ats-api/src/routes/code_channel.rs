//! The code channel status and ceiling for staff (consent spec §7.13). The counters it reports
//! are the ones the delivery claim reserves against; a raise of today's ceiling adds to the
//! recovery lane and to nothing else, so a flood of public requests cannot spend it.

use ats_core::auth::permissions::OrgPermission;
use ats_core::identity::delivery::{Allowances, DEFAULT_DAILY_CEILING};
use ats_core::privacy::audit::{AuditEvent, NewAuditEntry, Subject, TraceId};
use ats_core::repo::{self, identity_quota};
use ats_core::tenancy::TenantTx;
use axum::extract::State;
use axum::{Extension, Json};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

use crate::app::AppState;
use crate::auth::AuthContext;
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use crate::request_id::RequestId;
use crate::routes::auth::trace_id;

/// The smallest daily ceiling (consent spec §7.13: it keeps a public allowance of at least 10).
pub const MIN_DAILY_CEILING: i64 = 40;
/// The largest ceiling, daily or raised.
pub const MAX_CEILING: i64 = 10_000;

/// One lane's sends of the day against its allowance.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
pub struct LaneUsage {
    pub sent: i64,
    pub allowance: i64,
}

/// The four lanes of the day.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
pub struct CodeChannelLanes {
    pub public: LaneUsage,
    pub confirm: LaneUsage,
    pub notice: LaneUsage,
    pub recovery: LaneUsage,
}

/// The code channel as staff see it: configuration, the day, and the four lanes.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub struct CodeChannelStatus {
    /// The organization has a messaging account for the code channel.
    pub channel_configured: bool,
    /// The portal offers phone sign-in (the channel; it reads no counter).
    pub phone_sign_in: bool,
    /// The career form offers the phone as a key (the channel; it reads no counter).
    pub phone_form: bool,
    /// The UTC day the counters and the raise belong to.
    #[schema(format = "date")]
    pub day: String,
    pub daily_ceiling: i64,
    /// `daily_ceiling` plus today's staff raise.
    pub today_ceiling: i64,
    /// Unclaimed pending privacy notices still within their delivery window across all units.
    #[schema(minimum = 0)]
    pub deferred_privacy_notices: i64,
    pub lanes: CodeChannelLanes,
}

/// The UTC day of an instant, `YYYY-MM-DD`.
fn day_of(at: Timestamp) -> String {
    at.to_string().chars().take(10).collect()
}

/// The status of the organization at `now`.
async fn status(
    tx: &mut TenantTx,
    state: &AppState,
    now: Timestamp,
) -> Result<CodeChannelStatus, ApiError> {
    let organization = tx.organization_id();
    let daily_ceiling = repo::organizations::code_send_ceiling(tx)
        .await?
        .map_or(DEFAULT_DAILY_CEILING, i64::from);
    let quota = identity_quota::day(tx, &day_of(now))
        .await?
        .unwrap_or_default();
    let allowances = Allowances::of(daily_ceiling, quota.recovery_raise);
    let configured = state.extensions.code_channel.is_configured(organization);
    Ok(CodeChannelStatus {
        channel_configured: configured,
        phone_sign_in: configured,
        phone_form: configured,
        day: day_of(now),
        daily_ceiling,
        today_ceiling: daily_ceiling + quota.recovery_raise,
        deferred_privacy_notices: ats_core::identity::notice::deferred_count(tx, now).await?,
        lanes: CodeChannelLanes {
            public: LaneUsage {
                sent: quota.public_sent,
                allowance: allowances.public,
            },
            confirm: LaneUsage {
                sent: quota.confirm_sent,
                allowance: allowances.confirm,
            },
            notice: LaneUsage {
                sent: quota.notice_sent,
                allowance: allowances.notice,
            },
            recovery: LaneUsage {
                sent: quota.recovery_sent,
                allowance: allowances.recovery,
            },
        },
    })
}

fn invalid(pointer: &str, code: &str, message: &str) -> ApiError {
    ApiError::Validation(vec![FieldError::with_code(pointer, code, message)])
}

/// The code channel's status and the four lanes of the day.
///
/// Requires `privacy.read`. The counters are the reservations of the delivery claim; the
/// allowances split the daily ceiling (a recovery reserve of 10% at least 10, a quarter each for
/// confirmations and notices, the rest for public sign-in) plus today's raise.
#[utoipa::path(
    get,
    path = "/v1/privacy/code-channel",
    tag = "privacy",
    operation_id = "getCodeChannel",
    responses(
        (status = 200, description = "The channel, the day, and the four lanes.", body = CodeChannelStatus),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "The caller lacks privacy.read.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable: too many requests are in progress. Nothing was done; retry the request.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn get_code_channel(
    State(state): State<AppState>,
    ctx: AuthContext,
) -> Result<Json<CodeChannelStatus>, ApiError> {
    ctx.require(OrgPermission::PrivacyRead)?;
    let mut tx = ctx.tenant_tx().await?;
    let status = status(&mut tx, &state, state.clock.now()).await?;
    tx.commit().await?;
    Ok(Json(status))
}

/// A new daily ceiling.
#[derive(Debug, Clone, Copy, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SetDailyCeiling {
    /// 40 to 10,000 billable messages per UTC day.
    pub daily_ceiling: i64,
}

/// A new ceiling for today.
#[derive(Debug, Clone, Copy, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RaiseToday {
    /// Above today's ceiling and at most 10,000: the difference adds to the recovery lane only.
    pub today_ceiling: i64,
}

/// Change the daily code send ceiling.
///
/// Requires `privacy.manage`. From 40 to 10,000; it takes effect from the next UTC day (today's
/// raise is kept). Writes `code_channel.ceiling_changed` with the user and both values.
#[utoipa::path(
    put,
    path = "/v1/privacy/code-channel",
    tag = "privacy",
    operation_id = "putCodeChannelCeiling",
    request_body = SetDailyCeiling,
    responses(
        (status = 200, description = "The status after the change.", body = CodeChannelStatus),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "The caller lacks privacy.manage, or failed the origin check.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed: `daily_ceiling` is outside 40 to 10,000 (`daily_ceiling.out_of_range`), or a field is missing, unknown, or of the wrong type.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable: a lock timeout rolled back the write and provides Retry-After. Outcome Unknown (`outcome-unknown`): the commit could have succeeded. Check the current state before retrying.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn put_code_channel(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    ctx: AuthContext,
    ApiJson(body): ApiJson<SetDailyCeiling>,
) -> Result<Json<CodeChannelStatus>, ApiError> {
    ctx.require(OrgPermission::PrivacyManage)?;
    if !(MIN_DAILY_CEILING..=MAX_CEILING).contains(&body.daily_ceiling) {
        return Err(invalid(
            "/daily_ceiling",
            "daily_ceiling.out_of_range",
            "Use a ceiling from 40 to 10,000.",
        ));
    }
    let now = state.clock.now();
    let mut tx = ctx.guarded_tx(state.lock_timeout).await?;
    // One writer of the ceiling at a time, so the audit's previous value is the real one.
    repo::organizations::lock(&mut tx).await?;
    let previous = repo::organizations::code_send_ceiling(&mut tx)
        .await?
        .map_or(DEFAULT_DAILY_CEILING, i64::from);
    if previous != body.daily_ceiling {
        repo::organizations::set_code_send_ceiling(&mut tx, body.daily_ceiling as i32).await?;
        repo::audit_logs::append(
            &mut tx,
            &NewAuditEntry {
                business_unit_id: None,
                actor: ctx.actor(),
                subject: Subject::Organization(ctx.organization_id),
                event: AuditEvent::CodeChannelCeilingChanged {
                    previous,
                    ceiling: body.daily_ceiling,
                },
                trace_id: TraceId::parse(trace_id(&request_id)),
                occurred_at: now,
            },
        )
        .await?;
    }
    let status = status(&mut tx, &state, now).await?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    Ok(Json(status))
}

/// Raise today's code send ceiling.
///
/// Requires `privacy.manage`. Above today's ceiling and at most 10,000; the difference adds to
/// the recovery lane only and never to the public allowance. The next UTC day starts from
/// `daily_ceiling` again. Writes `code_channel.ceiling_raised_today` with the user and both
/// values.
#[utoipa::path(
    put,
    path = "/v1/privacy/code-channel/today",
    tag = "privacy",
    operation_id = "raiseCodeChannelToday",
    request_body = RaiseToday,
    responses(
        (status = 200, description = "The status after the change.", body = CodeChannelStatus),
        (status = 401, description = "Unauthenticated.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "The caller lacks privacy.manage, or failed the origin check.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation Failed: `today_ceiling` is not above today's ceiling or above 10,000 (`today_ceiling.out_of_range`), or a field is missing, unknown, or of the wrong type.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 503, description = "Service Unavailable: a lock timeout rolled back the write and provides Retry-After. Outcome Unknown (`outcome-unknown`): the commit could have succeeded. Check the current state before retrying.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
)]
pub async fn put_code_channel_today(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    ctx: AuthContext,
    ApiJson(body): ApiJson<RaiseToday>,
) -> Result<Json<CodeChannelStatus>, ApiError> {
    ctx.require(OrgPermission::PrivacyManage)?;
    let now = state.clock.now();
    let day = day_of(now);
    let mut tx = ctx.guarded_tx(state.lock_timeout).await?;
    repo::organizations::lock(&mut tx).await?;
    let daily_ceiling = repo::organizations::code_send_ceiling(&mut tx)
        .await?
        .map_or(DEFAULT_DAILY_CEILING, i64::from);
    let raise = identity_quota::day(&mut tx, &day)
        .await?
        .map_or(0, |quota| quota.recovery_raise);
    let today_ceiling = daily_ceiling + raise;
    if body.today_ceiling <= today_ceiling || body.today_ceiling > MAX_CEILING {
        return Err(invalid(
            "/today_ceiling",
            "today_ceiling.out_of_range",
            "Use a ceiling above today's and at most 10,000.",
        ));
    }
    identity_quota::raise_today(&mut tx, &day, body.today_ceiling - daily_ceiling).await?;
    repo::audit_logs::append(
        &mut tx,
        &NewAuditEntry {
            business_unit_id: None,
            actor: ctx.actor(),
            subject: Subject::Organization(ctx.organization_id),
            event: AuditEvent::CodeChannelCeilingRaisedToday {
                previous: today_ceiling,
                today_ceiling: body.today_ceiling,
            },
            trace_id: TraceId::parse(trace_id(&request_id)),
            occurred_at: now,
        },
    )
    .await?;
    let status = status(&mut tx, &state, now).await?;
    tx.commit().await.map_err(ApiError::commit_failed)?;
    Ok(Json(status))
}
