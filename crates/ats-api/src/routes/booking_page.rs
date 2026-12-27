//! The candidate booking page (interview scheduling spec §7.5). Public: the link's token is the
//! only credential, and every refusal is the same `invalid-token` body.

use ats_core::country_packs::NoticeLocale;
use ats_core::portal::portal_path;
use ats_core::scheduling::booking::access;
use ats_core::scheduling::booking::link::LinkToken;
use ats_core::scheduling::booking::state::{self, State as LinkState};
use ats_core::scheduling::booking::{ReminderChannel, SchedulingLinkStatus};
use axum::Json;
use axum::extract::State;
use axum::http::header::{AUTHORIZATION, CACHE_CONTROL};
use axum::http::{HeaderMap, HeaderValue};
use axum::response::{IntoResponse, Response};
use jiff::SignedDuration;

use crate::app::AppState;
use crate::auth::ClientIp;
use crate::booking_page_contract::{
    SchedulingBooking, SchedulingInterview, SchedulingNotice, SchedulingReminderChannel,
    SchedulingReminderOption, SchedulingState, SchedulingStateStatus,
};
use crate::error::{ApiError, ProblemDetails};

/// The reschedules a link allows (spec P9).
const RESCHEDULES: i16 = 3;

#[utoipa::path(
    get, path = "/v1/scheduling/current", tag = "scheduling", operation_id = "getSchedulingState",
    description = "The state of the link's token. Public: the link token is the only credential.",
    params(("Authorization" = String, Header, description = "`Scheduling <token>`, the link token.")),
    responses(
        (status = 200, description = "The link's state.", body = SchedulingState, headers(("Cache-Control" = String, description = "no-store"))),
        (status = 401, description = "Invalid-token: one body for every refused link.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, description = "Rate limited.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = String, description = "When the client may retry."))),
        (status = 503, description = "Retryable: service unavailable.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
    security(()),
)]
pub async fn get_scheduling_state(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let token = headers
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Scheduling "))
        .ok_or(ApiError::SchedulingLinkInvalid)?;
    // The MAC first: a forged token costs no query.
    let named = LinkToken::verify(&state.scheduling_link_key, token)
        .ok_or(ApiError::SchedulingLinkInvalid)?;
    let now = state.clock.now();
    access::take_ip(&state.pool, ip, now)
        .await?
        .map_err(|retry_after| ApiError::RateLimited { retry_after })?;
    access::take_link(&state.pool, named, now)
        .await?
        .map_err(|retry_after| ApiError::RateLimited { retry_after })?;
    let context = access::verify(&state.pool, &state.scheduling_link_key, token)
        .await?
        .ok_or(ApiError::SchedulingLinkInvalid)?;
    let current = state::read(&state.pool, &context)
        .await?
        .ok_or(ApiError::SchedulingLinkInvalid)?;
    Ok((
        [(CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        Json(body(&state, current)?),
    )
        .into_response())
}

fn channel(channel: ReminderChannel) -> SchedulingReminderChannel {
    match channel {
        ReminderChannel::Email => SchedulingReminderChannel::Email,
        ReminderChannel::Whatsapp => SchedulingReminderChannel::Whatsapp,
        ReminderChannel::Sms => SchedulingReminderChannel::Sms,
        ReminderChannel::None => SchedulingReminderChannel::None,
    }
}

fn body(state: &AppState, current: LinkState) -> Result<SchedulingState, ApiError> {
    let malformed = || ApiError::internal("a stored scheduling link is malformed");
    let status = match current.status {
        SchedulingLinkStatus::Open => SchedulingStateStatus::Open,
        SchedulingLinkStatus::Booked => SchedulingStateStatus::Booked,
        _ => return Err(ApiError::SchedulingLinkInvalid),
    };
    let horizon = SignedDuration::from_hours(24 * i64::from(current.horizon_days));
    let origin = state.auth.public_origin.as_deref().unwrap_or_default();
    Ok(SchedulingState {
        organization_name: current.organization_name,
        job_title: current.job_title,
        locale: match current.locale {
            NoticeLocale::EnUs => "en-US",
            NoticeLocale::PtBr => "pt-BR",
        }
        .to_owned(),
        status,
        interview: SchedulingInterview {
            title: current.title,
            duration_minutes: u32::try_from(current.duration_minutes).map_err(|_| malformed())?,
        },
        horizon_end: current
            .server_now
            .checked_add(horizon)
            .map_err(|_| malformed())?
            .to_string(),
        // The messaging channels join with their reminders.
        reminder_channels: vec![SchedulingReminderOption {
            channel: if current.has_email {
                SchedulingReminderChannel::Email
            } else {
                SchedulingReminderChannel::None
            },
            destination_hint: None,
            reminder_offer: None,
            consent_text: None,
        }],
        booking: current.booking.map(|booking| SchedulingBooking {
            id: booking.id,
            starts_at: booking.starts_at.to_string(),
            ends_at: booking.ends_at.to_string(),
            interviewer_display_name: booking.interviewer_display_name,
            time_zone: booking.time_zone,
            video_url: booking.video_url,
            reminder_channel: channel(booking.reminder_channel),
        }),
        reschedules_left: u32::try_from((RESCHEDULES - current.reschedule_count).max(0))
            .map_err(|_| malformed())?,
        notice: SchedulingNotice {
            privacy_portal_url: format!(
                "{}{}",
                origin.trim_end_matches('/'),
                portal_path(&current.organization_slug)
            ),
        },
    })
}
