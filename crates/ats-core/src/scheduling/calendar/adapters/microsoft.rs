//! The Microsoft identity platform v2.0, `organizations` authority: work or school accounts
//! only, because Graph has no `getSchedule` for personal accounts.

use jiff::Timestamp;
use jiff::civil::DateTime;
use jiff::tz::Offset;
use reqwest::Method;
use serde_json::{Value, json};

use crate::config::ConfigError;
use crate::ids::ScheduledEventId;

use super::super::api::{Api, join_url};
use super::super::id_token::{Claims, IssuerRule};
use super::super::oauth::{Dialect, Identity};
use super::super::{
    CalendarError, Interval, NewEvent, ProviderEvent, ProviderEventId, ProviderKind,
    ProviderSettings,
};
use super::{base_url, credentials, endpoint};

/// The tenant that holds every personal Microsoft account.
const PERSONAL_TENANT: &str = "9188040d-6c67-4c5b-b112-36a304b66dad";

const VERSION: &str = "v1.0";
/// The single-value extended property that holds the scheduled event's ID (ADR 0023 A1). The
/// GUID names Veytor's property set and never changes.
const EVENT_PROPERTY: &str =
    "String {6c0f3a52-6f0e-4f63-9a55-2f3f2a0b9d41} Name VeytorScheduledEventId";
/// An event ID that stays the same when the event moves between folders.
const IMMUTABLE_IDS: (&str, &str) = ("Prefer", "IdType=\"ImmutableId\"");

pub(crate) static DIALECT: Dialect = Dialect {
    kind: ProviderKind::Microsoft,
    // `profile` is what makes Microsoft return the `oid` claim.
    scopes: "openid email profile offline_access Calendars.ReadWrite",
    required_scopes: &["Calendars.ReadWrite"],
    authorization_parameters: &[("prompt", "select_account")],
    // Microsoft may name a granted Graph scope with or without its resource.
    scope_prefix: "https://graph.microsoft.com/",
    identity,
};

/// The Microsoft settings, or `None` when the deployment has no Microsoft client.
/// `MICROSOFT_LOGIN_BASE_URL` replaces the login host, issuer included, and
/// `MICROSOFT_GRAPH_BASE_URL` the Graph host.
pub fn settings(
    lookup: impl Fn(&str) -> Option<String>,
) -> Result<Option<ProviderSettings>, ConfigError> {
    let base = base_url(&lookup, "MICROSOFT_LOGIN_BASE_URL")?
        .unwrap_or_else(|| "https://login.microsoftonline.com".to_owned());
    let api_url = base_url(&lookup, "MICROSOFT_GRAPH_BASE_URL")?
        .unwrap_or_else(|| "https://graph.microsoft.com".to_owned());
    let Some((client_id, client_secret)) = credentials(
        &lookup,
        "MICROSOFT_OAUTH_CLIENT_ID",
        "MICROSOFT_OAUTH_CLIENT_SECRET",
    ) else {
        return Ok(None);
    };
    Ok(Some(ProviderSettings {
        dialect: &DIALECT,
        client_id,
        client_secret,
        authorization_url: endpoint(
            format!("{base}/organizations/oauth2/v2.0/authorize"),
            "MICROSOFT_LOGIN_BASE_URL",
        )?,
        token_url: format!("{base}/organizations/oauth2/v2.0/token"),
        keys_url: format!("{base}/organizations/discovery/v2.0/keys"),
        revocation_url: None,
        issuer: IssuerRule::Tenant {
            base,
            refused: PERSONAL_TENANT,
        },
        api_url,
    }))
}

fn identity(claims: &Claims) -> Option<Identity> {
    let part = |name| claims.text(name).filter(|value| !value.contains(':'));
    Some(Identity {
        provider_account_id: format!("{}:{}", part("tid")?, part("oid")?),
        account_email: claims
            .text("email")
            .or_else(|| claims.text("preferred_username"))
            .map(str::to_owned),
    })
}

fn graph_time(instant: Timestamp) -> Value {
    // Whole seconds: Graph is not asked to read a finer instant.
    let whole = Timestamp::from_second(instant.as_second()).unwrap_or(instant);
    let utc = Offset::UTC.to_datetime(whole);
    json!({ "dateTime": utc.to_string(), "timeZone": "UTC" })
}

fn instant(time: &Value) -> Option<Timestamp> {
    if time.get("timeZone")?.as_str()? != "UTC" {
        return None;
    }
    let civil: DateTime = time.get("dateTime")?.as_str()?.parse().ok()?;
    Offset::UTC.to_timestamp(civil).ok()
}

async fn mailbox<'a>(api: &'a Api<'_>) -> Result<&'a str, CalendarError> {
    let address = api
        .access
        .mailbox
        .get_or_try_init(|| async {
            let calendar = api
                .send(Method::GET, &[VERSION, "me", "calendar"], &[], &[], None)
                .await?
                .success()?;
            calendar
                .pointer("/owner/address")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .ok_or(CalendarError::Retryable)
        })
        .await?;
    Ok(address)
}

/// The busy time of the mailbox. Every status but `free` and `workingElsewhere` is busy.
pub(in crate::scheduling::calendar) async fn free_busy(
    api: &Api<'_>,
    window: Interval,
) -> Result<Vec<Interval>, CalendarError> {
    let address = mailbox(api).await?;
    let body = json!({
        "schedules": [address],
        "startTime": graph_time(window.start),
        "endTime": graph_time(window.end),
        // The default of 30 is longer than the shortest interview's conflict check.
        "availabilityViewInterval": 5,
    });
    let path = [VERSION, "me", "calendar", "getSchedule"];
    let headers = [("Prefer", "outlook.timezone=\"UTC\"")];
    let answer = api
        .send(Method::POST, &path, &[], &headers, Some(&body))
        .await?
        .success()?;
    let schedule = answer
        .get("value")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|schedule| {
            schedule
                .get("scheduleId")
                .and_then(Value::as_str)
                .is_some_and(|id| id.eq_ignore_ascii_case(address))
        })
        .ok_or(CalendarError::Retryable)?;
    if schedule.get("error").is_some_and(|error| !error.is_null()) {
        return Err(CalendarError::Permanent {
            code: "calendar.free_busy_failed",
        });
    }
    let items = schedule
        .get("scheduleItems")
        .and_then(Value::as_array)
        .ok_or(CalendarError::Retryable)?;
    items
        .iter()
        .filter(|item| {
            !matches!(
                item.get("status").and_then(Value::as_str),
                Some("free" | "workingElsewhere")
            )
        })
        .map(|item| {
            Some(Interval {
                start: instant(item.get("start")?)?,
                end: instant(item.get("end")?)?,
            })
        })
        .collect::<Option<_>>()
        .ok_or(CalendarError::Retryable)
}

fn provider_event(event: &Value) -> Result<ProviderEvent, CalendarError> {
    let id = event
        .get("id")
        .and_then(Value::as_str)
        .ok_or(CalendarError::Retryable)?;
    Ok(ProviderEvent {
        id: ProviderEventId(id.to_owned()),
        join_url: join_url(event.pointer("/onlineMeeting/joinUrl")),
    })
}

pub(in crate::scheduling::calendar) async fn find_event(
    api: &Api<'_>,
    scheduled_event_id: ScheduledEventId,
) -> Result<Option<ProviderEvent>, CalendarError> {
    let filter = format!(
        "singleValueExtendedProperties/Any(ep: ep/id eq '{EVENT_PROPERTY}' and ep/value eq '{}')",
        scheduled_event_id.as_uuid()
    );
    let answer = api
        .send(
            Method::GET,
            &[VERSION, "me", "events"],
            &[("$filter", &filter)],
            &[IMMUTABLE_IDS],
            None,
        )
        .await?
        .success()?;
    answer
        .get("value")
        .and_then(Value::as_array)
        .ok_or(CalendarError::Retryable)?
        .iter()
        .find(|event| event.get("isCancelled").and_then(Value::as_bool) != Some(true))
        .map(provider_event)
        .transpose()
}

pub(in crate::scheduling::calendar) async fn create_event(
    api: &Api<'_>,
    event: &NewEvent,
) -> Result<ProviderEvent, CalendarError> {
    if let Some(found) = find_event(api, event.scheduled_event_id).await? {
        return Ok(found);
    }
    let id = event.scheduled_event_id.as_uuid().to_string();
    let attendees: Vec<Value> = event
        .attendee_email
        .iter()
        .map(|email| json!({ "emailAddress": { "address": email }, "type": "required" }))
        .collect();
    let body = json!({
        "subject": event.title,
        "body": {
            "contentType": "text",
            "content": format!("{}\n{}", event.title, event.organization_name),
        },
        "start": graph_time(event.starts_at),
        "end": graph_time(event.ends_at),
        "attendees": attendees,
        "isOnlineMeeting": true,
        "onlineMeetingProvider": "teamsForBusiness",
        "transactionId": id,
        "singleValueExtendedProperties": [{ "id": EVENT_PROPERTY, "value": id }],
    });
    let answer = api
        .send(
            Method::POST,
            &[VERSION, "me", "events"],
            &[],
            &[IMMUTABLE_IDS],
            Some(&body),
        )
        .await?;
    let duplicate = answer
        .body
        .as_ref()
        .and_then(|body| body.pointer("/error/code"))
        .and_then(Value::as_str)
        == Some("ErrorDuplicateTransactionId");
    if duplicate {
        // An earlier create of this ID made the event after the lookup above.
        return find_event(api, event.scheduled_event_id)
            .await?
            .ok_or(CalendarError::Retryable);
    }
    provider_event(&answer.success()?)
}

/// Graph tells the attendees of a meeting that its organizer deletes. It has no silent way, so
/// this is the purge of erasure too.
pub(in crate::scheduling::calendar) async fn delete_event(
    api: &Api<'_>,
    event: &ProviderEventId,
) -> Result<(), CalendarError> {
    let path = [VERSION, "me", "events", &event.0];
    api.send(Method::DELETE, &path, &[], &[IMMUTABLE_IDS], None)
        .await?
        .done_or_gone()?;
    Ok(())
}
