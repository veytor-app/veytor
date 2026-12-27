//! The behavior of `FakeCalendarProvider` that other tests rely on.

use ats_core::ids::{CalendarConnectionId, ScheduledEventId};
use ats_core::scheduling::calendar::{
    CalendarError, CalendarProvider, CodeExchange, Credential, Interval, NewEvent, ProviderKind,
    ReconnectReason,
};
use ats_core::secret::Secret;
use ats_core::testing::fake_calendar::{FakeCalendarProvider, Method};
use jiff::Timestamp;

fn at(second: i64) -> Timestamp {
    Timestamp::from_second(second).unwrap()
}

fn interval(start: i64, end: i64) -> Interval {
    Interval {
        start: at(start),
        end: at(end),
    }
}

fn credential(token: &str) -> Credential {
    Credential::new(
        CalendarConnectionId::new(),
        1,
        Secret::new(token.to_owned()),
    )
}

fn event(id: ScheduledEventId) -> NewEvent {
    NewEvent {
        scheduled_event_id: id,
        title: "Interview".to_owned(),
        organization_name: "Acme".to_owned(),
        starts_at: at(100),
        ends_at: at(200),
        attendee_email: Some("jane@example.test".to_owned()),
    }
}

#[tokio::test]
async fn a_create_is_idempotent_and_findable_until_deleted() {
    let fake = FakeCalendarProvider::new();
    let account = fake.add_account("one", None);
    let credential = credential(&account.refresh_token);
    let id = ScheduledEventId::new();

    let first = fake.create_event(&credential, &event(id)).await.unwrap();
    let second = fake.create_event(&credential, &event(id)).await.unwrap();
    assert_eq!(first, second);
    assert_eq!(fake.events("one").len(), 1);
    let found = fake.find_event(&credential, id).await.unwrap();
    assert_eq!(found, Some(first.clone()));

    fake.delete_event(&credential, &first.id).await.unwrap();
    fake.delete_event(&credential, &first.id).await.unwrap();
    assert_eq!(fake.find_event(&credential, id).await.unwrap(), None);
}

#[tokio::test]
async fn busy_time_is_answered_for_the_window_only() {
    let fake = FakeCalendarProvider::new();
    let account = fake.add_account("one", None);
    fake.set_busy(
        "one",
        vec![interval(0, 10), interval(10, 20), interval(30, 40)],
    );

    let busy = fake
        .free_busy(&credential(&account.refresh_token), interval(10, 30))
        .await;

    assert_eq!(busy, Ok(vec![interval(10, 20)]));
}

#[tokio::test]
async fn a_held_call_answers_only_after_its_release() {
    let fake = FakeCalendarProvider::new();
    let account = fake.add_account("one", None);
    let credential = credential(&account.refresh_token);
    let new = event(ScheduledEventId::new());
    let mut hold = fake.hold_next(Method::CreateEvent);

    let mut create = fake.create_event(&credential, &new);
    tokio::select! {
        biased;
        _ = &mut create => panic!("the call was not held"),
        () = hold.reached() => {}
    }
    assert!(fake.events("one").is_empty());

    hold.release();
    assert!(create.await.is_ok());
    assert_eq!(fake.events("one").len(), 1);
}

#[tokio::test]
async fn rules_fail_calls_refuse_tokens_and_rotate_them() {
    let fake = FakeCalendarProvider::new();
    let account = fake.add_account("one", None);
    let old = credential(&account.refresh_token);
    let window = interval(0, 10);

    fake.fail_next(1, CalendarError::Retryable);
    assert_eq!(
        fake.free_busy(&old, window).await,
        Err(CalendarError::Retryable)
    );

    fake.rotate_refresh_tokens();
    fake.free_busy(&old, window).await.unwrap();
    let rotated = old.take_rotated_token().expect("a new refresh token");
    assert!(old.take_rotated_token().is_none());

    let revoked = Err(CalendarError::NeedsReconnect {
        reason: ReconnectReason::TokenRevoked,
    });
    assert_eq!(fake.free_busy(&old, window).await, revoked);
    let new = credential(rotated.expose());
    fake.refuse_refresh_token("one");
    assert_eq!(fake.free_busy(&new, window).await, revoked);
    assert_eq!(fake.calls().len(), 4);
}

fn exchange(code: &str) -> CodeExchange {
    CodeExchange {
        code: Secret::new(code.to_owned()),
        code_verifier: Secret::new("verifier".to_owned()),
        nonce: Secret::new("nonce".to_owned()),
        redirect_uri: "https://ats.example.test/callback".to_owned(),
        now: at(0),
    }
}

#[tokio::test]
async fn a_new_exchange_ends_the_refusal_and_grants_what_the_test_set() {
    let fake = FakeCalendarProvider::new();
    let account = fake.add_account("one", None);
    fake.refuse_refresh_token("one");
    fake.set_granted_scopes("one", &["freebusy"]);

    let grant = fake.exchange_code(&exchange(&account.code)).await.unwrap();

    assert_eq!(grant.granted_scopes, ["freebusy"]);
    let window = interval(0, 10);
    let new = credential(grant.refresh_token.expose());
    assert_eq!(fake.free_busy(&new, window).await, Ok(vec![]));
    let old = credential(&account.refresh_token);
    assert_eq!(
        fake.free_busy(&old, window).await,
        Err(CalendarError::NeedsReconnect {
            reason: ReconnectReason::TokenRevoked,
        })
    );
}

#[test]
fn the_fake_stands_in_for_the_provider_the_test_chooses() {
    assert_eq!(FakeCalendarProvider::new().kind(), ProviderKind::Google);
    let fake = FakeCalendarProvider::new().with_kind(ProviderKind::Microsoft);
    assert_eq!(fake.kind(), ProviderKind::Microsoft);
}

#[test]
fn debug_output_shows_no_candidate_data() {
    let text = format!("{:?}", event(ScheduledEventId::new()));
    for secret in ["jane", "Interview", "Acme"] {
        assert!(!text.contains(secret), "{text}");
    }
}
