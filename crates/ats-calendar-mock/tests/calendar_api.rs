//! Free/busy and events: the real adapters against the mock, over loopback HTTP (spec §7.2,
//! ADR 0023 A1). The fixtures are answers in the shape the providers document.

mod common;

use std::time::Instant;

use ats_calendar_mock::{Account, BusyBlock, CalendarMock, Recorded};
use ats_core::ids::ScheduledEventId;
use ats_core::scheduling::calendar::{
    CalendarError, CalendarProvider, Credential, Interval, NewEvent, OAuthClient, ProviderEventId,
    ReconnectReason,
};
use common::*;
use jiff::Timestamp;
use serde_json::{Value, json};
use uuid::Uuid;

const EMAIL: &str = "interviewer@mock.test";

fn at(text: &str) -> Timestamp {
    text.parse().expect("an instant")
}

fn interval(start: &str, end: &str) -> Interval {
    Interval {
        start: at(start),
        end: at(end),
    }
}

fn day() -> Interval {
    interval("2026-03-02T00:00:00Z", "2026-03-03T00:00:00Z")
}

async fn connected(mock: &CalendarMock, provider: Provider) -> (OAuthClient, Credential) {
    mock.sign_in_as(Account::new(EMAIL));
    let client = client(mock, provider);
    let grant = connect(&client).await.expect("grant");
    let credential = credential(&grant);
    (client, credential)
}

fn event(id: u128) -> NewEvent {
    NewEvent {
        scheduled_event_id: ScheduledEventId::from_uuid(Uuid::from_u128(id)),
        title: "First interview".to_owned(),
        organization_name: "Acme".to_owned(),
        starts_at: at("2026-03-02T13:00:00Z"),
        ends_at: at("2026-03-02T14:00:00Z"),
        attendee_email: Some("candidate@example.test".to_owned()),
    }
}

/// The calendar requests that `calls` made.
async fn requests_of<T>(mock: &CalendarMock, calls: impl Future<Output = T>) -> (T, Vec<Recorded>) {
    let before = mock.calendar_requests().len();
    let result = calls.await;
    (result, mock.calendar_requests().split_off(before))
}

fn request(method: &str, path: &str, query: &[(&str, &str)], body: Value) -> Recorded {
    Recorded {
        method: method.to_owned(),
        path: path.to_owned(),
        query: query
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect(),
        prefer: None,
        body,
    }
}

#[tokio::test]
async fn busy_blocks_added_through_the_inspector_are_read_back_through_each_adapter() {
    let mock = CalendarMock::start().await.expect("mock");
    let http = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("client");
    let block = |start: &str, status: &str| {
        json!({ "start": format!("2026-03-02T{start}:00:00Z"),
                "end": format!("2026-03-02T{start}:30:00Z"), "status": status })
    };
    let added = http
        .post(format!("{}/inspector/accounts/{EMAIL}/busy", mock.url()))
        .header("content-type", "application/json")
        .body(
            json!({ "busy": [
                block("09", "busy"), block("10", "tentative"), block("11", "oof"),
                block("12", "free"), block("13", "workingElsewhere"), block("14", "unknown"),
            ] })
            .to_string(),
        )
        .send()
        .await
        .expect("inspector");
    assert!(added.status().is_success());
    // Outside the window.
    mock.add_busy(
        EMAIL,
        [BusyBlock {
            start: at("2026-03-05T09:00:00Z"),
            end: at("2026-03-05T10:00:00Z"),
            status: None,
        }],
    );
    let half = |hour: &str| {
        interval(
            &format!("2026-03-02T{hour}:00:00Z"),
            &format!("2026-03-02T{hour}:30:00Z"),
        )
    };

    let (google, credential) = connected(&mock, Provider::Google).await;
    let (busy, sent) = requests_of(&mock, google.free_busy(&credential, day())).await;
    // Google has one kind of busy time; the mock leaves out only what is free.
    assert_eq!(busy, Ok(["09", "10", "11", "13", "14"].map(half).to_vec()));
    assert_eq!(
        sent,
        [request(
            "POST",
            "/calendar/v3/freeBusy",
            &[],
            json!({ "timeMin": "2026-03-02T00:00:00Z", "timeMax": "2026-03-03T00:00:00Z",
                    "items": [{ "id": "primary" }] }),
        )]
    );

    let (microsoft, credential) = connected(&mock, Provider::Microsoft).await;
    let (busy, sent) = requests_of(&mock, microsoft.free_busy(&credential, day())).await;
    assert_eq!(busy, Ok(["09", "10", "11", "14"].map(half).to_vec()));
    let mut schedule = request(
        "POST",
        "/v1.0/me/calendar/getSchedule",
        &[],
        json!({ "schedules": [EMAIL],
                "startTime": { "dateTime": "2026-03-02T00:00:00", "timeZone": "UTC" },
                "endTime": { "dateTime": "2026-03-03T00:00:00", "timeZone": "UTC" },
                "availabilityViewInterval": 5 }),
    );
    schedule.prefer = Some("outlook.timezone=\"UTC\"".to_owned());
    assert_eq!(
        sent,
        [
            request("GET", "/v1.0/me/calendar", &[], Value::Null),
            schedule
        ]
    );
    // The mailbox is read once.
    let (_, sent) = requests_of(&mock, microsoft.free_busy(&credential, day())).await;
    assert_eq!(sent.len(), 1);
}

#[tokio::test]
async fn a_google_event_has_a_meet_link_and_the_candidate_as_its_only_attendee() {
    let mock = CalendarMock::start().await.expect("mock");
    let (google, credential) = connected(&mock, Provider::Google).await;
    let id = "000000000000000000000000000000a1";
    let path = format!("/calendar/v3/calendars/primary/events/{id}");

    let (created, sent) = requests_of(&mock, google.create_event(&credential, &event(0xa1))).await;
    let created = created.expect("created");
    assert_eq!(created.id, ProviderEventId(id.to_owned()));
    assert_eq!(
        created.join_url,
        Some(format!("https://meet.example.test/{id}"))
    );
    assert_eq!(
        sent,
        [
            request("GET", &path, &[], Value::Null),
            request(
                "POST",
                "/calendar/v3/calendars/primary/events",
                &[("sendUpdates", "all"), ("conferenceDataVersion", "1")],
                json!({
                    "id": id,
                    "summary": "First interview",
                    "description": "First interview\nAcme",
                    "start": { "dateTime": "2026-03-02T13:00:00Z" },
                    "end": { "dateTime": "2026-03-02T14:00:00Z" },
                    "attendees": [{ "email": "candidate@example.test" }],
                    "conferenceData": { "createRequest": {
                        "requestId": id,
                        "conferenceSolutionKey": { "type": "hangoutsMeet" },
                    } },
                }),
            ),
        ]
    );

    let (deleted, sent) = requests_of(&mock, google.delete_event(&credential, &created.id)).await;
    assert_eq!(deleted, Ok(()));
    assert_eq!(
        sent,
        [request(
            "DELETE",
            &path,
            &[("sendUpdates", "all")],
            Value::Null
        )]
    );
    // Gone is done, and a cancelled event is not found.
    assert_eq!(google.delete_event(&credential, &created.id).await, Ok(()));
    let unknown = ProviderEventId("unknown".to_owned());
    assert_eq!(google.delete_event(&credential, &unknown).await, Ok(()));
    assert_eq!(
        google
            .find_event(&credential, event(0xa1).scheduled_event_id)
            .await,
        Ok(None)
    );
}

#[tokio::test]
async fn a_google_purge_removes_the_attendee_and_then_deletes_without_a_message() {
    let mock = CalendarMock::start().await.expect("mock");
    let (google, credential) = connected(&mock, Provider::Google).await;
    let created = google
        .create_event(&credential, &event(0xa2))
        .await
        .expect("created");
    let path = format!("/calendar/v3/calendars/primary/events/{}", created.id.0);

    let (purged, sent) = requests_of(&mock, google.purge_event(&credential, &created.id)).await;

    assert_eq!(purged, Ok(()));
    let silent = [("sendUpdates", "none")];
    assert_eq!(
        sent,
        [
            request("PATCH", &path, &silent, json!({ "attendees": [] })),
            request("DELETE", &path, &silent, Value::Null),
        ]
    );
    assert_eq!(mock.events()[0].body["attendees"], json!([]));
    assert!(mock.events()[0].cancelled);
    assert_eq!(google.purge_event(&credential, &created.id).await, Ok(()));
}

#[tokio::test]
async fn a_microsoft_event_has_a_teams_link_and_is_purged_by_a_delete_alone() {
    let mock = CalendarMock::start().await.expect("mock");
    let (microsoft, credential) = connected(&mock, Provider::Microsoft).await;
    let id = "00000000-0000-0000-0000-0000000000b1";
    let property = "String {6c0f3a52-6f0e-4f63-9a55-2f3f2a0b9d41} Name VeytorScheduledEventId";
    let immutable = Some("IdType=\"ImmutableId\"".to_owned());

    let (created, mut sent) =
        requests_of(&mock, microsoft.create_event(&credential, &event(0xb1))).await;
    let created = created.expect("created");
    assert!(created.join_url.is_some());
    let filter = format!(
        "singleValueExtendedProperties/Any(ep: ep/id eq '{property}' and ep/value eq '{id}')"
    );
    let mut find = request(
        "GET",
        "/v1.0/me/events",
        &[("$filter", &filter)],
        Value::Null,
    );
    find.prefer = immutable.clone();
    let mut create = request(
        "POST",
        "/v1.0/me/events",
        &[],
        json!({
            "subject": "First interview",
            "body": { "contentType": "text", "content": "First interview\nAcme" },
            "start": { "dateTime": "2026-03-02T13:00:00", "timeZone": "UTC" },
            "end": { "dateTime": "2026-03-02T14:00:00", "timeZone": "UTC" },
            "attendees": [{ "emailAddress": { "address": "candidate@example.test" },
                            "type": "required" }],
            "isOnlineMeeting": true,
            "onlineMeetingProvider": "teamsForBusiness",
            "transactionId": id,
            "singleValueExtendedProperties": [{ "id": property, "value": id }],
        }),
    );
    create.prefer = immutable.clone();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent.pop(), Some(create));
    assert_eq!(sent.pop(), Some(find));

    let (purged, sent) = requests_of(&mock, microsoft.purge_event(&credential, &created.id)).await;
    assert_eq!(purged, Ok(()));
    let mut delete = request(
        "DELETE",
        &format!("/v1.0/me/events/{}", created.id.0),
        &[],
        Value::Null,
    );
    delete.prefer = immutable;
    assert_eq!(sent, [delete]);
    assert_eq!(
        microsoft.delete_event(&credential, &created.id).await,
        Ok(())
    );
}

#[tokio::test]
async fn a_repeated_create_makes_one_event_and_it_is_found_without_a_stored_result() {
    for provider in BOTH {
        let mock = CalendarMock::start().await.expect("mock");
        let (client, credential) = connected(&mock, provider).await;
        let new = NewEvent {
            attendee_email: None,
            ..event(0xc1)
        };
        // The first result is dropped, as when the write after it is lost.
        client.create_event(&credential, &new).await.expect("first");
        let found = client
            .find_event(&credential, new.scheduled_event_id)
            .await
            .expect("find")
            .expect("found");
        let again = client.create_event(&credential, &new).await.expect("again");
        assert_eq!(again, found, "{provider:?}");
        assert_eq!(mock.events().len(), 1, "{provider:?}");
        assert_eq!(mock.events()[0].body["attendees"], json!([]));
        assert_eq!(
            client
                .find_event(&credential, event(0xdead).scheduled_event_id)
                .await,
            Ok(None),
            "{provider:?}"
        );
    }
}

#[tokio::test]
async fn a_pending_conference_gives_the_event_without_a_link() {
    let mock = CalendarMock::start().await.expect("mock");
    let (google, credential) = connected(&mock, Provider::Google).await;
    mock.pend_conferences(true);
    let pending = google
        .create_event(&credential, &event(0xc2))
        .await
        .expect("created");
    assert_eq!(pending.join_url, None);
    mock.pend_conferences(false);
    let later = google
        .find_event(&credential, event(0xc2).scheduled_event_id)
        .await
        .expect("find")
        .expect("found");
    assert!(later.join_url.is_some());
}

#[tokio::test]
async fn a_rotated_refresh_token_is_handed_back_and_the_next_call_uses_it() {
    let mock = CalendarMock::start().await.expect("mock");
    let (microsoft, credential) = connected(&mock, Provider::Microsoft).await;

    // Concurrent callers share one refresh, so one of them gets the new token.
    let (first, second) = tokio::join!(
        microsoft.free_busy(&credential, day()),
        microsoft.free_busy(&credential, day())
    );
    assert_eq!((first, second), (Ok(Vec::new()), Ok(Vec::new())));
    let rotated = credential.take_rotated_token().expect("rotated");
    assert!(credential.take_rotated_token().is_none());

    // The rotated token is stored under a new version: the access token it came with still
    // serves it, so nothing is refreshed again.
    let next = Credential::new(credential.connection_id, 2, rotated.clone());
    assert_eq!(microsoft.free_busy(&next, day()).await, Ok(Vec::new()));
    assert!(next.take_rotated_token().is_none());

    // And it is the token the provider now takes.
    let restarted = client(&mock, Provider::Microsoft);
    let next = Credential::new(credential.connection_id, 2, rotated);
    assert_eq!(restarted.free_busy(&next, day()).await, Ok(Vec::new()));
    assert!(next.take_rotated_token().is_some());
}

#[tokio::test]
async fn a_duplicate_transaction_id_finds_the_event_of_the_earlier_create() {
    let mock = CalendarMock::start().await.expect("mock");
    let (microsoft, credential) = connected(&mock, Provider::Microsoft).await;
    // The lookup before the create does not see the event yet; the create is refused.
    mock.answer_next_calendar_request(EMAIL, 200, json!({ "value": [] }));
    let duplicate = json!({ "error": { "code": "ErrorDuplicateTransactionId" } });
    mock.answer_next_calendar_request(EMAIL, 400, duplicate);
    mock.answer_next_calendar_request(EMAIL, 200, json!({ "value": [{ "id": "earlier" }] }));

    let created = microsoft
        .create_event(&credential, &event(0xd1))
        .await
        .expect("the earlier event");

    assert_eq!(created.id, ProviderEventId("earlier".to_owned()));
}

#[tokio::test]
async fn provider_answers_map_to_the_three_errors_and_never_to_free_time() {
    let fixtures: Vec<Value> =
        serde_json::from_str(include_str!("fixtures/errors.json")).expect("fixtures");
    let mock = CalendarMock::start().await.expect("mock");
    let google = connected(&mock, Provider::Google).await;
    let microsoft = connected(&mock, Provider::Microsoft).await;
    for fixture in fixtures {
        let name = fixture["name"].as_str().expect("name");
        let (client, credential) = match fixture["provider"].as_str() {
            Some("google") => &google,
            _ => &microsoft,
        };
        let status = u16::try_from(fixture["status"].as_u64().expect("status")).expect("status");
        mock.answer_next_calendar_request(EMAIL, status, fixture["body"].clone());
        let expected = match fixture["error"].as_str() {
            Some("retryable") => CalendarError::Retryable,
            Some("scope_missing") => CalendarError::NeedsReconnect {
                reason: ReconnectReason::ScopeMissing,
            },
            Some("free_busy_failed") => CalendarError::Permanent {
                code: "calendar.free_busy_failed",
            },
            _ => CalendarError::Permanent {
                code: "calendar.request_refused",
            },
        };
        assert_eq!(
            client.free_busy(credential, day()).await,
            Err(expected),
            "{name}"
        );
        for shown in [format!("{expected}"), format!("{expected:?}")] {
            assert!(!shown.contains("mock-access"), "{name}");
        }
    }
}

#[tokio::test]
async fn a_schedule_with_an_error_is_a_failure() {
    let mock = CalendarMock::start().await.expect("mock");
    let (microsoft, credential) = connected(&mock, Provider::Microsoft).await;
    microsoft
        .free_busy(&credential, day())
        .await
        .expect("the mailbox is cached");
    mock.answer_next_calendar_request(
        EMAIL,
        200,
        json!({ "value": [{ "scheduleId": EMAIL, "error": {
            "responseCode": "ErrorMailRecipientNotFound", "message": "not found" } }] }),
    );
    assert_eq!(
        microsoft.free_busy(&credential, day()).await,
        Err(CalendarError::Permanent {
            code: "calendar.free_busy_failed"
        })
    );
    mock.answer_next_calendar_request(EMAIL, 200, json!({ "value": [] }));
    assert_eq!(
        microsoft.free_busy(&credential, day()).await,
        Err(CalendarError::Retryable)
    );
}

#[tokio::test]
async fn a_call_that_the_provider_does_not_answer_ends_at_the_deadline() {
    let mock = CalendarMock::start().await.expect("mock");
    let (google, credential) = connected(&mock, Provider::Google).await;
    google
        .free_busy(&credential, day())
        .await
        .expect("the token is cached");
    let _held = mock.hold_next_calendar_request();
    let started = Instant::now();

    assert_eq!(
        google.free_busy(&credential, day()).await,
        Err(CalendarError::Retryable)
    );

    let waited = started.elapsed().as_secs();
    assert!((5..10).contains(&waited), "{waited}");
}
