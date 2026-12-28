//! Google: its OAuth 2.0 endpoints and OpenID Connect claims, and Calendar API v3.

use jiff::Timestamp;
use reqwest::Method;
use serde_json::{Value, json};

use crate::config::ConfigError;
use crate::ids::ScheduledEventId;

use super::super::api::{Api, GOOGLE_PASSING_REASONS, join_url};
use super::super::id_token::{Claims, IssuerRule};
use super::super::oauth::{Dialect, Identity};
use super::super::{
    CalendarError, Interval, NewEvent, ProviderEvent, ProviderEventId, ProviderKind,
    ProviderSettings,
};
use super::{base_url, credentials, endpoint};

const CALENDAR: [&str; 2] = ["calendar", "v3"];
const FREE_BUSY_FAILED: CalendarError = CalendarError::Permanent {
    code: "calendar.free_busy_failed",
};

const SCOPES: &str = "openid email https://www.googleapis.com/auth/calendar.events \
                      https://www.googleapis.com/auth/calendar.freebusy";

pub(crate) static DIALECT: Dialect = Dialect {
    kind: ProviderKind::Google,
    scopes: SCOPES,
    required_scopes: &[
        "https://www.googleapis.com/auth/calendar.events",
        "https://www.googleapis.com/auth/calendar.freebusy",
    ],
    // Google returns a refresh token only the first time without both.
    authorization_parameters: &[("access_type", "offline"), ("prompt", "consent")],
    scope_prefix: "",
    identity,
};

/// The Google settings, or `None` when the deployment has no Google client.
/// `GOOGLE_OAUTH_BASE_URL` replaces all of Google's OAuth hosts, and `GOOGLE_CALENDAR_BASE_URL`
/// the Calendar API's, each with the same paths.
pub fn settings(
    lookup: impl Fn(&str) -> Option<String>,
) -> Result<Option<ProviderSettings>, ConfigError> {
    let base = base_url(&lookup, "GOOGLE_OAUTH_BASE_URL")?;
    let api_url = base_url(&lookup, "GOOGLE_CALENDAR_BASE_URL")?
        .unwrap_or_else(|| "https://www.googleapis.com".to_owned());
    let url =
        |real_host: &str, path: &str| format!("{}{path}", base.as_deref().unwrap_or(real_host));
    let Some((client_id, client_secret)) = credentials(
        &lookup,
        "GOOGLE_OAUTH_CLIENT_ID",
        "GOOGLE_OAUTH_CLIENT_SECRET",
    ) else {
        return Ok(None);
    };
    Ok(Some(ProviderSettings {
        dialect: &DIALECT,
        client_id,
        client_secret,
        authorization_url: endpoint(
            url("https://accounts.google.com", "/o/oauth2/v2/auth"),
            "GOOGLE_OAUTH_BASE_URL",
        )?,
        token_url: url("https://oauth2.googleapis.com", "/token"),
        keys_url: url("https://www.googleapis.com", "/oauth2/v3/certs"),
        revocation_url: Some(url("https://oauth2.googleapis.com", "/revoke")),
        issuer: IssuerRule::OneOf(&["https://accounts.google.com", "accounts.google.com"]),
        api_url,
    }))
}

fn identity(claims: &Claims) -> Option<Identity> {
    Some(Identity {
        provider_account_id: claims.text("sub")?.to_owned(),
        account_email: claims.text("email").map(str::to_owned),
    })
}

/// The busy time of the primary calendar. Google counts tentative and out-of-office time as busy.
pub(in crate::scheduling::calendar) async fn free_busy(
    api: &Api<'_>,
    window: Interval,
) -> Result<Vec<Interval>, CalendarError> {
    let body = json!({
        "timeMin": window.start.to_string(),
        "timeMax": window.end.to_string(),
        "items": [{ "id": "primary" }],
    });
    let path = [CALENDAR[0], CALENDAR[1], "freeBusy"];
    let answer = api
        .send(Method::POST, &path, &[], &[], Some(&body))
        .await?
        .success()?;
    let calendar = answer
        .pointer("/calendars/primary")
        .ok_or(CalendarError::Retryable)?;
    if let Some(errors) = calendar.get("errors").and_then(Value::as_array)
        && !errors.is_empty()
    {
        let passing = errors.iter().any(|error| {
            error
                .get("reason")
                .and_then(Value::as_str)
                .is_some_and(|reason| GOOGLE_PASSING_REASONS.contains(&reason))
        });
        return Err(if passing {
            CalendarError::Retryable
        } else {
            FREE_BUSY_FAILED
        });
    }
    let instant = |busy: &Value, name| busy.get(name)?.as_str()?.parse::<Timestamp>().ok();
    calendar
        .get("busy")
        .and_then(Value::as_array)
        .ok_or(CalendarError::Retryable)?
        .iter()
        .map(|busy| {
            Some(Interval {
                start: instant(busy, "start")?,
                end: instant(busy, "end")?,
            })
        })
        .collect::<Option<_>>()
        .ok_or(CalendarError::Retryable)
}

/// The client-chosen event ID (ADR 0023 A1): 32 lowercase hexadecimal digits.
fn event_id(id: ScheduledEventId) -> String {
    id.as_uuid().simple().to_string()
}

fn provider_event(event: &Value) -> Result<ProviderEvent, CalendarError> {
    let id = event
        .get("id")
        .and_then(Value::as_str)
        .ok_or(CalendarError::Retryable)?;
    let video = event
        .pointer("/conferenceData/entryPoints")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|entry| entry.get("entryPointType").and_then(Value::as_str) == Some("video"))
        .and_then(|entry| entry.get("uri"));
    Ok(ProviderEvent {
        id: ProviderEventId(id.to_owned()),
        join_url: join_url(video.or_else(|| event.get("hangoutLink"))),
    })
}

pub(in crate::scheduling::calendar) async fn find_event(
    api: &Api<'_>,
    scheduled_event_id: ScheduledEventId,
) -> Result<Option<ProviderEvent>, CalendarError> {
    let id = event_id(scheduled_event_id);
    let path = [
        CALENDAR[0],
        CALENDAR[1],
        "calendars",
        "primary",
        "events",
        &id,
    ];
    let answer = api.send(Method::GET, &path, &[], &[], None).await?;
    if matches!(answer.status, 404 | 410) {
        return Ok(None);
    }
    let event = answer.success()?;
    if event.get("status").and_then(Value::as_str) == Some("cancelled") {
        return Ok(None);
    }
    provider_event(&event).map(Some)
}

pub(in crate::scheduling::calendar) async fn create_event(
    api: &Api<'_>,
    event: &NewEvent,
) -> Result<ProviderEvent, CalendarError> {
    if let Some(found) = find_event(api, event.scheduled_event_id).await? {
        return Ok(found);
    }
    let id = event_id(event.scheduled_event_id);
    let attendees: Vec<Value> = event
        .attendee_email
        .iter()
        .map(|email| json!({ "email": email }))
        .collect();
    let body = json!({
        "id": id,
        "summary": event.title,
        "description": format!("{}\n{}", event.title, event.organization_name),
        "start": { "dateTime": event.starts_at.to_string() },
        "end": { "dateTime": event.ends_at.to_string() },
        "attendees": attendees,
        "conferenceData": { "createRequest": {
            "requestId": id,
            "conferenceSolutionKey": { "type": "hangoutsMeet" },
        } },
    });
    let path = [CALENDAR[0], CALENDAR[1], "calendars", "primary", "events"];
    let query = [("sendUpdates", "all"), ("conferenceDataVersion", "1")];
    let answer = api
        .send(Method::POST, &path, &query, &[], Some(&body))
        .await?;
    // The ID is taken: by an attempt that ran beside this one, or by a cancelled event.
    if answer.status == 409 {
        return find_event(api, event.scheduled_event_id)
            .await?
            .ok_or(CalendarError::Permanent {
                code: "calendar.event_cancelled",
            });
    }
    provider_event(&answer.success()?)
}

async fn delete(
    api: &Api<'_>,
    event: &ProviderEventId,
    send_updates: &str,
) -> Result<(), CalendarError> {
    let path = [
        CALENDAR[0],
        CALENDAR[1],
        "calendars",
        "primary",
        "events",
        &event.0,
    ];
    let query = [("sendUpdates", send_updates)];
    api.send(Method::DELETE, &path, &query, &[], None)
        .await?
        .done_or_gone()?;
    Ok(())
}

pub(in crate::scheduling::calendar) async fn delete_event(
    api: &Api<'_>,
    event: &ProviderEventId,
) -> Result<(), CalendarError> {
    delete(api, event, "all").await
}

/// Removes the attendees and then the event, both without a message.
pub(in crate::scheduling::calendar) async fn purge_event(
    api: &Api<'_>,
    event: &ProviderEventId,
) -> Result<(), CalendarError> {
    let path = [
        CALENDAR[0],
        CALENDAR[1],
        "calendars",
        "primary",
        "events",
        &event.0,
    ];
    let query = [("sendUpdates", "none")];
    let body = json!({ "attendees": [] });
    let present = api
        .send(Method::PATCH, &path, &query, &[], Some(&body))
        .await?
        .done_or_gone()?;
    if present {
        delete(api, event, "none").await?;
    }
    Ok(())
}
