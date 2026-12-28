//! The calendar endpoints of both providers, and what a test reads and changes about them.

use std::collections::HashMap;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, RawQuery, State as Extracted};
use axum::http::{HeaderMap, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use jiff::Timestamp;
use jiff::civil::DateTime;
use jiff::tz::Offset;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::oauth::Provider;
use crate::{Shared, State};

/// One busy block of an account. Microsoft reports `status`; Google has only busy time.
#[derive(Debug, Clone, Deserialize)]
pub struct BusyBlock {
    pub start: Timestamp,
    pub end: Timestamp,
    #[serde(default)]
    pub status: Option<String>,
}

/// An event on an account's primary calendar.
#[derive(Debug, Clone, Serialize)]
pub struct MockEvent {
    pub account: String,
    pub id: String,
    /// The event as the adapter sent it, attendee changes applied.
    pub body: Value,
    pub cancelled: bool,
}

/// A calendar request as it arrived. The bearer token is left out.
#[derive(Debug, Clone, PartialEq)]
pub struct Recorded {
    pub method: String,
    pub path: String,
    /// Decoded, in order.
    pub query: Vec<(String, String)>,
    pub prefer: Option<String>,
    pub body: Value,
}

/// What the next calendar request of an account answers instead of the mock's own answer.
#[derive(Debug, Clone)]
pub(crate) struct Scripted {
    pub status: u16,
    pub body: Value,
}

#[derive(Default)]
pub(crate) struct Calendars {
    pub busy: HashMap<String, Vec<BusyBlock>>,
    pub events: Vec<MockEvent>,
    pub requests: Vec<Recorded>,
    pub scripted: HashMap<String, std::collections::VecDeque<Scripted>>,
    /// New Google events answer with a conference that is still pending.
    pub pending_conference: bool,
}

pub(crate) fn router() -> Router<Arc<Shared>> {
    Router::new()
        .route("/calendar/v3/freeBusy", post(handle))
        .route("/calendar/v3/calendars/primary/events", post(handle))
        .route(
            "/calendar/v3/calendars/primary/events/{id}",
            get(handle).patch(handle).delete(handle),
        )
        .route("/v1.0/me/calendar", get(handle))
        .route("/v1.0/me/calendar/getSchedule", post(handle))
        .route("/v1.0/me/events", get(handle).post(handle))
        .route("/v1.0/me/events/{id}", axum::routing::delete(handle))
        .route("/inspector/events", get(events))
        .route("/inspector/accounts/{email}/busy", post(add_busy))
}

async fn events(Extracted(shared): Extracted<Arc<Shared>>) -> Json<Vec<MockEvent>> {
    Json(shared.state().calendars.events.clone())
}

#[derive(Deserialize)]
struct Busy {
    busy: Vec<BusyBlock>,
}

async fn add_busy(
    Extracted(shared): Extracted<Arc<Shared>>,
    Path(email): Path<String>,
    Json(body): Json<Busy>,
) -> StatusCode {
    shared
        .state()
        .calendars
        .busy
        .entry(email)
        .or_default()
        .extend(body.busy);
    StatusCode::NO_CONTENT
}

fn refusal(status: StatusCode, code: &str) -> Response {
    (status, Json(json!({ "error": { "code": code } }))).into_response()
}

/// Every calendar request: recorded, held or scripted when a test asks, then answered.
async fn handle(
    Extracted(shared): Extracted<Arc<Shared>>,
    method: Method,
    uri: Uri,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let text = |name| {
        headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
    };
    let token = text(header::AUTHORIZATION.as_str())
        .and_then(|value| value.strip_prefix("Bearer ").map(str::to_owned));
    let query: Vec<(String, String)> = query
        .and_then(|query| reqwest::Url::parse(&format!("http://mock/?{query}")).ok())
        .map(|url| url.query_pairs().into_owned().collect())
        .unwrap_or_default();
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let held = shared.state().calendar_hold.take();
    if let Some((reached, release)) = held {
        let _ = reached.send(());
        let _ = release.await;
    }
    let mut state = shared.state();
    state.calendars.requests.push(Recorded {
        method: method.to_string(),
        path: uri.path().to_owned(),
        query: query.clone(),
        prefer: text("prefer"),
        body: body.clone(),
    });
    let Some(granted) = token.and_then(|token| state.access_tokens.get(&token).cloned()) else {
        return refusal(StatusCode::UNAUTHORIZED, "unauthenticated");
    };
    let email = granted.account.email.clone();
    let scripted = state
        .calendars
        .scripted
        .get_mut(&email)
        .and_then(std::collections::VecDeque::pop_front);
    if let Some(Scripted { status, body }) = scripted {
        let status = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        return (status, Json(body)).into_response();
    }
    let path = uri.path();
    match granted.provider {
        Provider::Google if path.starts_with("/calendar/v3/") => {
            google(&mut state, &email, &method, path, &query, &body)
        }
        Provider::Microsoft if path.starts_with("/v1.0/") => {
            microsoft(&mut state, &email, &method, path, &query, &body)
        }
        // A token of one provider is nothing to the other.
        _ => refusal(StatusCode::UNAUTHORIZED, "unauthenticated"),
    }
}

/// The busy blocks of `email` that overlap `[from, to)`.
fn busy_in(state: &State, email: &str, from: Timestamp, to: Timestamp) -> Vec<BusyBlock> {
    state
        .calendars
        .busy
        .get(email)
        .into_iter()
        .flatten()
        .filter(|block| block.start < to && from < block.end)
        .cloned()
        .collect()
}

fn event_of<'a>(state: &'a mut State, email: &str, id: &str) -> Option<&'a mut MockEvent> {
    state
        .calendars
        .events
        .iter_mut()
        .find(|event| event.account == email && event.id == id)
}

fn join_link(id: &str) -> String {
    format!("https://meet.example.test/{id}")
}

fn google_event(event: &MockEvent, pending: bool) -> Value {
    let mut answer = event.body.clone();
    answer["id"] = event.id.clone().into();
    answer["status"] = if event.cancelled {
        "cancelled"
    } else {
        "confirmed"
    }
    .into();
    answer["conferenceData"] = if pending {
        json!({ "createRequest": { "status": { "statusCode": "pending" } } })
    } else {
        json!({ "entryPoints": [{ "entryPointType": "video", "uri": join_link(&event.id) }] })
    };
    answer
}

fn google(
    state: &mut State,
    email: &str,
    method: &Method,
    path: &str,
    query: &[(String, String)],
    body: &Value,
) -> Response {
    let pending = state.calendars.pending_conference;
    if path == "/calendar/v3/freeBusy" {
        let instant = |name: &str| body[name].as_str().and_then(|text| text.parse().ok());
        let (Some(from), Some(to)) = (instant("timeMin"), instant("timeMax")) else {
            return refusal(StatusCode::BAD_REQUEST, "invalid");
        };
        let busy: Vec<Value> = busy_in(state, email, from, to)
            .iter()
            .filter(|block| block.status.as_deref() != Some("free"))
            .map(|block| json!({ "start": block.start, "end": block.end }))
            .collect();
        return Json(json!({ "calendars": { "primary": { "busy": busy } } })).into_response();
    }
    if path == "/calendar/v3/calendars/primary/events" {
        let Some(id) = body["id"].as_str().map(str::to_owned) else {
            return refusal(StatusCode::BAD_REQUEST, "invalid");
        };
        if event_of(state, email, &id).is_some() {
            return refusal(StatusCode::CONFLICT, "duplicate");
        }
        if !query.contains(&("conferenceDataVersion".to_owned(), "1".to_owned())) {
            return refusal(StatusCode::BAD_REQUEST, "invalid");
        }
        let event = MockEvent {
            account: email.to_owned(),
            id,
            body: body.clone(),
            cancelled: false,
        };
        let answer = google_event(&event, pending);
        state.calendars.events.push(event);
        return Json(answer).into_response();
    }
    let id = path.rsplit('/').next().unwrap_or_default();
    let Some(event) = event_of(state, email, id) else {
        return refusal(StatusCode::NOT_FOUND, "notFound");
    };
    match *method {
        Method::GET => Json(google_event(event, pending)).into_response(),
        _ if event.cancelled => refusal(StatusCode::GONE, "deleted"),
        Method::PATCH => {
            if let Some(attendees) = body.get("attendees") {
                event.body["attendees"] = attendees.clone();
            }
            Json(google_event(event, pending)).into_response()
        }
        _ => {
            event.cancelled = true;
            StatusCode::NO_CONTENT.into_response()
        }
    }
}

fn graph_time(instant: Timestamp) -> Value {
    let utc = Offset::UTC.to_datetime(instant);
    json!({ "dateTime": format!("{utc}.0000000"), "timeZone": "UTC" })
}

fn microsoft_event(event: &MockEvent) -> Value {
    json!({
        "id": event.id,
        "isCancelled": event.cancelled,
        "onlineMeeting": { "joinUrl": join_link(&event.id) },
    })
}

fn microsoft(
    state: &mut State,
    email: &str,
    method: &Method,
    path: &str,
    query: &[(String, String)],
    body: &Value,
) -> Response {
    match path {
        "/v1.0/me/calendar" => Json(json!({ "owner": { "address": email } })).into_response(),
        "/v1.0/me/calendar/getSchedule" => {
            let instant = |name: &str| {
                let civil: DateTime = body[name]["dateTime"].as_str()?.parse().ok()?;
                Offset::UTC.to_timestamp(civil).ok()
            };
            let (Some(from), Some(to)) = (instant("startTime"), instant("endTime")) else {
                return refusal(StatusCode::BAD_REQUEST, "invalid");
            };
            let items: Vec<Value> = busy_in(state, email, from, to)
                .iter()
                .map(|block| {
                    json!({
                        "status": block.status.as_deref().unwrap_or("busy"),
                        "start": graph_time(block.start),
                        "end": graph_time(block.end),
                    })
                })
                .collect();
            Json(json!({ "value": [{ "scheduleId": email, "scheduleItems": items }] }))
                .into_response()
        }
        "/v1.0/me/events" if *method == Method::GET => {
            let filter = query
                .iter()
                .find(|(name, _)| name == "$filter")
                .map(|(_, value)| value.as_str())
                .unwrap_or_default();
            let found: Vec<Value> = state
                .calendars
                .events
                .iter()
                .filter(|event| event.account == email && !event.cancelled)
                .filter(|event| {
                    let property = &event.body["singleValueExtendedProperties"][0];
                    let text = |name: &str| property[name].as_str().unwrap_or("\n");
                    filter.contains(&format!("ep/id eq '{}'", text("id")))
                        && filter.contains(&format!("ep/value eq '{}'", text("value")))
                })
                .map(microsoft_event)
                .collect();
            Json(json!({ "value": found })).into_response()
        }
        "/v1.0/me/events" => {
            let transaction = &body["transactionId"];
            // Graph answers a repeated `transactionId` with the event it made.
            if let Some(event) =
                state.calendars.events.iter().find(|event| {
                    event.account == email && event.body["transactionId"] == *transaction
                })
            {
                return (StatusCode::CREATED, Json(microsoft_event(event))).into_response();
            }
            let event = MockEvent {
                account: email.to_owned(),
                id: format!("mock-event-{}", state.calendars.events.len() + 1),
                body: body.clone(),
                cancelled: false,
            };
            let answer = microsoft_event(&event);
            state.calendars.events.push(event);
            (StatusCode::CREATED, Json(answer)).into_response()
        }
        _ => {
            let id = path.rsplit('/').next().unwrap_or_default();
            match event_of(state, email, id) {
                Some(event) if !event.cancelled => {
                    event.cancelled = true;
                    StatusCode::NO_CONTENT.into_response()
                }
                _ => refusal(StatusCode::NOT_FOUND, "ErrorItemNotFound"),
            }
        }
    }
}
