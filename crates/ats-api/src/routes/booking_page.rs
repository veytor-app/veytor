//! The candidate booking page (interview scheduling spec §7.5). Public: the link's token is the
//! only credential, and every refusal is the same `invalid-token` body.

use ats_core::country_packs::NoticeLocale;
use ats_core::ids::ScheduledEventId;
use ats_core::portal::portal_path;
use ats_core::privacy::audit::TraceId;
use ats_core::scheduling::availability::check_window;
use ats_core::scheduling::booking::access::{self, SchedulingContext};
use ats_core::scheduling::booking::book::{Booking, BookingError, BookingRequest, DatabaseSeam};
use ats_core::scheduling::booking::calendar_file::{CalendarEntry, calendar_file};
use ats_core::scheduling::booking::change::{Change, ChangeError, RESCHEDULES, change_booking};
use ats_core::scheduling::booking::link::LinkToken;
use ats_core::scheduling::booking::offer::{self, OfferError, Wanted};
use ats_core::scheduling::booking::state::{self, MessagingChoice, State as LinkState};
use ats_core::scheduling::booking::{ReminderChannel, SchedulingLinkStatus};
use ats_core::scheduling::tz;
use axum::extract::rejection::QueryRejection;
use axum::extract::{FromRequestParts, Query, State};
use axum::http::HeaderValue;
use axum::http::header::{AUTHORIZATION, CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_TYPE};
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use jiff::{SignedDuration, Timestamp};
use uuid::Uuid;

use crate::app::AppState;
use crate::auth::ClientIp;
use crate::booking_page_contract::{
    BookSchedulingSlot, ChangeSchedulingBooking, SchedulingBooking, SchedulingConflict,
    SchedulingInterview, SchedulingNotice, SchedulingReminderChannel, SchedulingReminderOption,
    SchedulingSlot, SchedulingSlots, SchedulingState, SchedulingStateStatus,
};
use crate::error::{ApiError, ApiJson, FieldError, ProblemDetails};
use crate::request_id::RequestId;
use crate::routes::auth::trace_id;
use crate::routes::calendar_connection;
use crate::routes::team::database_error;

/// One request of the booking page whose link token was verified and counted. As an extractor it
/// runs before the body is read, so a refused token answers the one `401` whatever the body is.
pub struct LinkAccess {
    context: SchedulingContext,
    named: LinkToken,
}

impl FromRequestParts<AppState> for LinkAccess {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        let Ok(ClientIp(ip)) = ClientIp::from_request_parts(parts, state).await;
        let token = parts
            .headers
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
        Ok(Self { context, named })
    }
}

fn private<T: IntoResponse>(body: T) -> Response {
    (
        [(CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        body,
    )
        .into_response()
}

async fn current(state: &AppState, context: &SchedulingContext) -> Result<LinkState, ApiError> {
    let messaging = state.scheduling_messaging();
    state::read(
        &state.pool,
        context,
        messaging.as_ref(),
        &state.scheduling_link_key,
    )
    .await?
    .ok_or(ApiError::SchedulingLinkInvalid)
}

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
    link: LinkAccess,
) -> Result<Response, ApiError> {
    let current = current(&state, &link.context).await?;
    Ok(private(Json(body(&state, current)?)))
}

fn offer_error(error: OfferError) -> ApiError {
    match error {
        OfferError::InvalidToken => ApiError::SchedulingLinkInvalid,
        OfferError::LinkAlreadyBooked => ApiError::LinkAlreadyBooked,
        OfferError::StartRefused => invalid("/starts_at", "scheduling.start_refused"),
        OfferError::CalendarUnavailable => ApiError::CalendarUnavailable,
        OfferError::Db(error) => error.into(),
    }
}

fn invalid(pointer: &str, code: &str) -> ApiError {
    let message = match code {
        "scheduling.window_invalid" => {
            "`from` and `to` are RFC 3339 instants, `to` later than `from` by at most 336 hours."
        }
        "scheduling.start_refused" => "The chosen time cannot be booked.",
        "scheduling.time_zone_unknown" => "The time zone is not known.",
        "scheduling.reminder_channel_unavailable" => "The reminder channel is not offered.",
        _ => "This member is not accepted here.",
    };
    ApiError::Validation(vec![FieldError::with_code(pointer, code, message)])
}

/// The query of a slot read. Both are required.
#[derive(serde::Deserialize)]
pub struct SlotWindow {
    from: Option<String>,
    to: Option<String>,
}

#[utoipa::path(
    get, path = "/v1/scheduling/current/slots", tag = "scheduling", operation_id = "listSchedulingSlots",
    description = "Public. A slot is in the window when from <= starts_at < to. The window is at most 336 elapsed hours (not 14 calendar days). The server cuts the window to the minimum notice and the horizon instead of refusing it, and a window with nothing left answers 200 with an empty list. At most 30 reads per link per minute.",
    params(
        ("Authorization" = String, Header, description = "`Scheduling <token>`, the link token."),
        ("from" = String, Query, format = DateTime, description = "The first instant of the range."),
        ("to" = String, Query, format = DateTime, description = "The end of the range, not included."),
    ),
    responses(
        (status = 200, description = "The free slots.", body = SchedulingSlots, headers(("Cache-Control" = String, description = "no-store"))),
        (status = 401, description = "Invalid-token: one body for every refused link.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Link-already-booked.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 422, description = "Validation-failed: a missing or malformed from or to, to <= from, or more than 336 hours.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, description = "Rate limited.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = String, description = "When the client may retry."))),
        (status = 503, description = "Calendar-unavailable: retryable.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = u64, description = "Seconds to wait before retrying."))),
    ),
    security(()),
)]
pub async fn list_scheduling_slots(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    link: LinkAccess,
    window: Result<Query<SlotWindow>, QueryRejection>,
) -> Result<Response, ApiError> {
    access::take_slots(&state.pool, link.named, state.clock.now())
        .await?
        .map_err(|retry_after| ApiError::RateLimited { retry_after })?;
    let wrong = || invalid("/from", "scheduling.window_invalid");
    let Query(window) = window.map_err(|_| wrong())?;
    let instant = |value: Option<String>| {
        value
            .and_then(|value| value.parse::<Timestamp>().ok())
            .ok_or_else(wrong)
    };
    let (from, to) = (instant(window.from)?, instant(window.to)?);
    // Before any provider call: the limit also bounds what the solver does.
    check_window(from, to).map_err(|_| wrong())?;
    let trace = TraceId::parse(trace_id(&request_id));
    let context = calendar_connection::context(&state, state.secrets.as_deref(), trace.as_ref());
    let found = offer::offer(context, &link.context, Wanted::Window { from, to })
        .await
        .map_err(offer_error)?;
    Ok(private(Json(SchedulingSlots {
        duration_minutes: found.duration_minutes.into(),
        slots: found
            .starts()
            .into_iter()
            .map(|start| SchedulingSlot {
                starts_at: start.to_string(),
            })
            .collect(),
        server_now: found.now.to_string(),
    })))
}

#[utoipa::path(
    post, path = "/v1/scheduling/current/book", tag = "scheduling", operation_id = "bookSchedulingSlot",
    description = "Public. Requires Origin.",
    params(("Authorization" = String, Header, description = "`Scheduling <token>`, the link token.")),
    request_body = BookSchedulingSlot,
    responses(
        (status = 200, description = "The state with the booking.", body = SchedulingState, headers(("Cache-Control" = String, description = "no-store"))),
        (status = 401, description = "Invalid-token: one body for every refused link.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Csrf-rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Slot-unavailable, link-already-booked, or reminder-destination-changed (with the current state in `scheduling`). After link-already-booked, read the state.", body = SchedulingConflict, content_type = "application/problem+json"),
        (status = 422, description = "Validation-failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, description = "Rate limited.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = String, description = "When the client may retry."))),
        (status = 503, description = "Calendar-unavailable, or a database lock wait timed out: retryable.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = u64, description = "Seconds to wait before retrying."))),
    ),
    security(()),
)]
pub async fn book_scheduling_slot(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    link: LinkAccess,
    ApiJson(request): ApiJson<BookSchedulingSlot>,
) -> Result<Response, ApiError> {
    let start: Timestamp = request
        .starts_at
        .parse()
        .map_err(|_| invalid("/starts_at", "scheduling.start_refused"))?;
    tz::zone(&request.time_zone)
        .map_err(|_| invalid("/time_zone", "scheduling.time_zone_unknown"))?;
    let reminder_channel = match request.reminder_channel {
        SchedulingReminderChannel::Email => ReminderChannel::Email,
        SchedulingReminderChannel::None => ReminderChannel::None,
        SchedulingReminderChannel::Whatsapp => ReminderChannel::Whatsapp,
        SchedulingReminderChannel::Sms => ReminderChannel::Sms,
    };
    let needs_no_offer = matches!(
        reminder_channel,
        ReminderChannel::Email | ReminderChannel::None
    );
    if needs_no_offer == request.reminder_offer.is_some() {
        return Err(invalid(
            "/reminder_offer",
            "scheduling.reminder_offer_refused",
        ));
    }
    let trace = TraceId::parse(trace_id(&request_id));
    let context = calendar_connection::context(&state, state.secrets.as_deref(), trace.as_ref());
    let found = offer::offer(context, &link.context, Wanted::Start(start))
        .await
        .map_err(offer_error)?;
    let messaging = state.scheduling_messaging();
    let booking = Booking {
        pool: &state.pool,
        queue: state.calendar_sync_queue.as_ref(),
        reminders: state.scheduling_reminders.as_ref(),
        seam: &DatabaseSeam,
        messaging: messaging.as_ref(),
        link_key: &state.scheduling_link_key,
        lock_timeout: state.lock_timeout,
    };
    let asked = BookingRequest {
        starts_at: start,
        candidate_time_zone: request.time_zone,
        reminder_channel,
        reminder_offer: request.reminder_offer,
        snapshot: found.free_at(start),
        trace_id: trace.clone(),
    };
    if let Err(error) = booking.book(&link.context, &asked).await {
        return Err(match error {
            BookingError::InvalidToken => ApiError::SchedulingLinkInvalid,
            BookingError::LinkAlreadyBooked => ApiError::LinkAlreadyBooked,
            BookingError::SlotUnavailable => ApiError::SlotUnavailable,
            BookingError::StartRefused => invalid("/starts_at", "scheduling.start_refused"),
            BookingError::TimeZoneUnknown => invalid("/time_zone", "scheduling.time_zone_unknown"),
            BookingError::ReminderChannelRefused => invalid(
                "/reminder_channel",
                "scheduling.reminder_channel_unavailable",
            ),
            BookingError::ReminderDestinationChanged => {
                let current = current(&state, &link.context).await?;
                ApiError::ReminderDestinationChanged {
                    scheduling: Box::new(body(&state, current)?),
                }
            }
            BookingError::Db(error) => database_error(error, state.lock_timeout),
        });
    }
    let current = current(&state, &link.context).await?;
    Ok(private(Json(body(&state, current)?)))
}

async fn change(
    state: AppState,
    request_id: Option<Extension<RequestId>>,
    link: LinkAccess,
    change: Change,
    booking: Uuid,
) -> Result<Response, ApiError> {
    // Read before the change: a cancel ends the link, so nothing can read it afterwards.
    let before = current(&state, &link.context).await?;
    let done = change_booking(
        &state.pool,
        state.scheduling_queues(state.scheduling_messaging().as_ref()),
        &link.context,
        change,
        ScheduledEventId::from_uuid(booking),
        TraceId::parse(trace_id(&request_id)),
        state.lock_timeout,
    )
    .await;
    match done {
        Ok(()) if change == Change::Cancel => {
            let mut cancelled = body(&state, before)?;
            cancelled.status = SchedulingStateStatus::Cancelled;
            cancelled.booking = None;
            Ok(private(Json(cancelled)))
        }
        Ok(()) => {
            let current = current(&state, &link.context).await?;
            Ok(private(Json(body(&state, current)?)))
        }
        Err(ChangeError::InvalidToken) => Err(ApiError::SchedulingLinkInvalid),
        Err(ChangeError::BookingChanged) => {
            let current = current(&state, &link.context).await?;
            Err(ApiError::BookingChanged {
                scheduling: Box::new(body(&state, current)?),
            })
        }
        Err(ChangeError::Closed) => Err(ApiError::SchedulingChangeClosed),
        Err(ChangeError::Db(error)) => Err(database_error(error, state.lock_timeout)),
    }
}

#[utoipa::path(
    post, path = "/v1/scheduling/current/reschedule", tag = "scheduling", operation_id = "rescheduleSchedulingBooking",
    description = "Public. Requires Origin. A retry with the same booking_id answers the current state.",
    params(("Authorization" = String, Header, description = "`Scheduling <token>`, the link token.")),
    request_body = ChangeSchedulingBooking,
    responses(
        (status = 200, description = "The state, open again.", body = SchedulingState, headers(("Cache-Control" = String, description = "no-store"))),
        (status = 401, description = "Invalid-token: one body for every refused link.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Csrf-rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Booking-changed (with the current state in `scheduling`) or scheduling-change-closed.", body = SchedulingConflict, content_type = "application/problem+json"),
        (status = 422, description = "Validation-failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, description = "Rate limited.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = String, description = "When the client may retry."))),
        (status = 503, description = "A database lock wait timed out: retryable.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
    security(()),
)]
pub async fn reschedule_scheduling_booking(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    link: LinkAccess,
    ApiJson(request): ApiJson<ChangeSchedulingBooking>,
) -> Result<Response, ApiError> {
    change(
        state,
        request_id,
        link,
        Change::Reschedule,
        request.booking_id,
    )
    .await
}

#[utoipa::path(
    post, path = "/v1/scheduling/current/cancel", tag = "scheduling", operation_id = "cancelSchedulingBooking",
    description = "Public. Requires Origin. A cancel ends the link, so a retry answers 401.",
    params(("Authorization" = String, Header, description = "`Scheduling <token>`, the link token.")),
    request_body = ChangeSchedulingBooking,
    responses(
        (status = 200, description = "The cancelled state.", body = SchedulingState, headers(("Cache-Control" = String, description = "no-store"))),
        (status = 401, description = "Invalid-token: one body for every refused link.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 403, description = "Csrf-rejected.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 409, description = "Booking-changed (with the current state in `scheduling`) or scheduling-change-closed.", body = SchedulingConflict, content_type = "application/problem+json"),
        (status = 422, description = "Validation-failed.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, description = "Rate limited.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = String, description = "When the client may retry."))),
        (status = 503, description = "A database lock wait timed out: retryable.", body = ProblemDetails, content_type = "application/problem+json"),
    ),
    security(()),
)]
pub async fn cancel_scheduling_booking(
    State(state): State<AppState>,
    request_id: Option<Extension<RequestId>>,
    link: LinkAccess,
    ApiJson(request): ApiJson<ChangeSchedulingBooking>,
) -> Result<Response, ApiError> {
    change(state, request_id, link, Change::Cancel, request.booking_id).await
}

#[utoipa::path(
    get, path = "/v1/scheduling/current/calendar.ics", tag = "scheduling", operation_id = "getSchedulingCalendarFile",
    description = "Public. The interview as an RFC 5545 file, without the link or its token.",
    params(("Authorization" = String, Header, description = "`Scheduling <token>`, the link token.")),
    responses(
        (status = 200, description = "The calendar file.", body = String, content_type = "text/calendar", headers(("Cache-Control" = String, description = "no-store"), ("Content-Disposition" = String, description = "attachment"))),
        (status = 401, description = "Invalid-token: one body for every refused link.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 404, description = "Not-found: no confirmed booking.", body = ProblemDetails, content_type = "application/problem+json"),
        (status = 429, description = "Rate limited.", body = ProblemDetails, content_type = "application/problem+json", headers(("Retry-After" = String, description = "When the client may retry."))),
    ),
    security(()),
)]
pub async fn get_scheduling_calendar_file(
    State(state): State<AppState>,
    link: LinkAccess,
) -> Result<Response, ApiError> {
    let current = current(&state, &link.context).await?;
    let booking = current.booking.ok_or(ApiError::NotFound)?;
    let origin = state.auth.public_origin.as_deref().unwrap_or_default();
    let host = origin
        .split_once("://")
        .map_or(origin, |(_, host)| host)
        .trim_end_matches('/');
    let file = calendar_file(&CalendarEntry {
        uid: &format!("{}@{host}", booking.id),
        stamp: current.server_now,
        starts_at: booking.starts_at,
        ends_at: booking.ends_at,
        summary: current.title.as_deref().unwrap_or(&current.job_title),
        description: &format!("{}\n{}", current.organization_name, current.job_title),
        video_url: booking.video_url.as_deref(),
    });
    Ok(private((
        [
            (CONTENT_TYPE, "text/calendar; charset=utf-8"),
            (
                CONTENT_DISPOSITION,
                "attachment; filename=\"interview.ics\"",
            ),
        ],
        file,
    )))
}

fn channel(channel: ReminderChannel) -> SchedulingReminderChannel {
    match channel {
        ReminderChannel::Email => SchedulingReminderChannel::Email,
        ReminderChannel::Whatsapp => SchedulingReminderChannel::Whatsapp,
        ReminderChannel::Sms => SchedulingReminderChannel::Sms,
        ReminderChannel::None => SchedulingReminderChannel::None,
    }
}

/// Email, or none without an address, then each messaging channel that reaches the number.
fn reminder_options(
    has_email: bool,
    messaging: Vec<MessagingChoice>,
) -> Vec<SchedulingReminderOption> {
    let first = SchedulingReminderOption {
        channel: if has_email {
            SchedulingReminderChannel::Email
        } else {
            SchedulingReminderChannel::None
        },
        destination_hint: None,
        reminder_offer: None,
        consent_text: None,
    };
    std::iter::once(first)
        .chain(
            messaging
                .into_iter()
                .map(|choice| SchedulingReminderOption {
                    channel: channel(choice.channel),
                    destination_hint: Some(choice.destination_hint),
                    reminder_offer: Some(choice.reminder_offer),
                    consent_text: Some(choice.consent_text),
                }),
        )
        .collect()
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
        reminder_channels: reminder_options(current.has_email, current.messaging),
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
