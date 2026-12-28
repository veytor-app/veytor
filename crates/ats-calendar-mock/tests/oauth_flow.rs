//! The real adapters against the mock, over loopback HTTP.

mod common;

use std::sync::Arc;
use std::time::Duration;

use ats_calendar_mock::{Account, CalendarMock, Fault};
use ats_core::ai::ManualClock;
use ats_core::scheduling::calendar::adapters::google;
use ats_core::scheduling::calendar::{
    AuthorizationRequest, CalendarError, CalendarProvider, Interval, ReconnectReason, TokenError,
};
use ats_core::secret::Secret;
use common::*;

const FAILED: CalendarError = CalendarError::Permanent {
    code: "exchange_failed",
};
const SCOPE_MISSING: CalendarError = CalendarError::Permanent {
    code: "scope_missing",
};

#[tokio::test]
async fn each_provider_grants_a_refresh_token_and_a_stable_identity() {
    let mock = CalendarMock::start().await.expect("mock");
    mock.sign_in_as(Account::new("ana@mock.test"));
    let google = connect(&client(&mock, Provider::Google))
        .await
        .expect("google");
    assert_eq!(google.provider_account_id, "sub-ana@mock.test");
    assert_eq!(google.account_email.as_deref(), Some("ana@mock.test"));
    let microsoft = connect(&client(&mock, Provider::Microsoft))
        .await
        .expect("microsoft");
    assert_eq!(
        microsoft.provider_account_id,
        "11111111-1111-1111-1111-111111111111:oid-ana@mock.test"
    );
    assert!(!format!("{google:?}{microsoft:?}").contains("mock-refresh"));
}

#[tokio::test]
async fn a_microsoft_account_without_an_email_claim_still_connects() {
    let mock = CalendarMock::start().await.expect("mock");
    mock.sign_in_as(Account {
        omit_email: true,
        ..Account::new("bo@mock.test")
    });
    let grant = connect(&client(&mock, Provider::Microsoft))
        .await
        .expect("grant");
    assert_eq!(grant.account_email.as_deref(), Some("bo@mock.test"));
}

#[tokio::test]
async fn the_authorization_urls_ask_for_exactly_the_spec_scopes() {
    let mock = CalendarMock::start().await.expect("mock");
    let url = |provider| {
        client(&mock, provider).authorization_url(&AuthorizationRequest {
            state: Secret::new("s".to_owned()),
            nonce: Secret::new("n".to_owned()),
            code_challenge: "c".to_owned(),
            redirect_uri: REDIRECT.to_owned(),
        })
    };
    let google = url(Provider::Google);
    assert_eq!(
        parameter(&google, "scope").as_deref(),
        Some(
            "openid email https://www.googleapis.com/auth/calendar.events \
             https://www.googleapis.com/auth/calendar.freebusy"
        )
    );
    assert_eq!(
        parameter(&google, "access_type").as_deref(),
        Some("offline")
    );
    assert_eq!(parameter(&google, "prompt").as_deref(), Some("consent"));
    let microsoft = url(Provider::Microsoft);
    assert_eq!(microsoft.path(), "/organizations/oauth2/v2.0/authorize");
    assert_eq!(
        parameter(&microsoft, "scope").as_deref(),
        Some("openid email profile offline_access Calendars.ReadWrite")
    );
    assert_eq!(
        parameter(&microsoft, "prompt").as_deref(),
        Some("select_account")
    );
    assert_eq!(
        parameter(&microsoft, "code_challenge_method").as_deref(),
        Some("S256")
    );
}

#[tokio::test]
async fn every_bad_grant_is_refused() {
    let mock = CalendarMock::start().await.expect("mock");
    for provider in BOTH {
        let client = client(&mock, provider);
        for (fault, expected) in [
            (Fault::MissingScope, SCOPE_MISSING),
            (Fault::NoRefreshToken, FAILED),
            (Fault::WrongNonce, FAILED),
            (Fault::WrongAudience, FAILED),
            (Fault::WrongIssuer, FAILED),
            (Fault::BadSignature, FAILED),
            (Fault::Expired, FAILED),
        ] {
            mock.fail_next_authorization(fault);
            let result = connect(&client).await.map(|_| ());
            assert_eq!(result, Err(expected), "{provider:?} {fault:?}");
        }
        mock.fail_next_authorization(Fault::Denied);
        let callback = approve(&client, "the-nonce").await;
        assert_eq!(
            parameter(&callback, "error").as_deref(),
            Some("access_denied")
        );
        mock.fail_next_token_request(500);
        let result = connect(&client).await.map(|_| ());
        assert_eq!(result, Err(FAILED));
        mock.sign_in_as(Account {
            tid: "9188040d-6c67-4c5b-b112-36a304b66dad".to_owned(),
            ..Account::default()
        });
        let personal = connect(&client).await;
        assert_eq!(personal.is_ok(), provider == Provider::Google);
        mock.sign_in_as(Account::default());
    }
}

#[tokio::test]
async fn a_code_needs_its_verifier_and_works_once() {
    let mock = CalendarMock::start().await.expect("mock");
    let client = client(&mock, Provider::Google);
    let code = parameter(&approve(&client, "the-nonce").await, "code").expect("code");
    let wrong = exchange(&client, code, "another-verifier").await;
    assert_eq!(wrong.map(|_| ()), Err(FAILED));
    let code = parameter(&approve(&client, "the-nonce").await, "code").expect("code");
    assert!(exchange(&client, code.clone(), VERIFIER).await.is_ok());
    let replay = exchange(&client, code, VERIFIER).await;
    assert_eq!(replay.map(|_| ()), Err(FAILED));
}

#[tokio::test]
async fn refresh_rotates_at_microsoft_and_a_revoked_grant_asks_for_a_reconnect() {
    let mock = CalendarMock::start().await.expect("mock");
    for provider in BOTH {
        let client = client(&mock, provider);
        let grant = connect(&client).await.expect("grant");
        let refreshed = client.refresh(&grant.refresh_token).await.expect("refresh");
        assert_eq!(refreshed.expires_in, Duration::from_secs(3600));
        assert_eq!(
            refreshed.refresh_token.is_some(),
            provider == Provider::Microsoft
        );
        mock.fail_next_token_request(429);
        let busy = client.refresh(&grant.refresh_token).await.map(|_| ());
        assert_eq!(busy, Err(TokenError::Retryable));
        mock.revoke("interviewer@mock.test");
        let revoked = client.refresh(&grant.refresh_token).await.map(|_| ());
        assert_eq!(revoked, Err(TokenError::Revoked));
    }
}

#[tokio::test]
async fn revoke_ends_the_google_grant_and_does_nothing_at_microsoft() {
    let mock = CalendarMock::start().await.expect("mock");
    for provider in BOTH {
        let client = client(&mock, provider);
        let grant = connect(&client).await.expect("grant");
        let credential = credential(&grant);
        client.revoke(&credential).await.expect("revoke");
        let after = client.refresh(&grant.refresh_token).await.map(|_| ());
        let expected = match provider {
            Provider::Google => Err(TokenError::Revoked),
            Provider::Microsoft => Ok(()),
        };
        assert_eq!(after, expected, "{provider:?}");
    }
}

#[tokio::test]
async fn a_calendar_call_with_a_refused_token_asks_for_a_reconnect_and_never_reports_free_time() {
    let mock = CalendarMock::start().await.expect("mock");
    for provider in BOTH {
        let client = client(&mock, provider);
        let credential = credential(&connect(&client).await.expect("grant"));
        let window = Interval {
            start: jiff::Timestamp::UNIX_EPOCH,
            end: jiff::Timestamp::now(),
        };
        assert_eq!(client.free_busy(&credential, window).await, Ok(Vec::new()));
        // Microsoft rotates on every refresh; the caller gets the new token to store.
        assert_eq!(
            credential.take_rotated_token().is_some(),
            provider == Provider::Microsoft
        );
        mock.revoke("interviewer@mock.test");
        // The cached access token is refused first, and not used again.
        assert_eq!(
            client.free_busy(&credential, window).await,
            Err(CalendarError::Retryable)
        );
        assert_eq!(
            client.free_busy(&credential, window).await,
            Err(CalendarError::NeedsReconnect {
                reason: ReconnectReason::TokenRevoked
            })
        );
    }
}

#[tokio::test]
async fn keys_are_cached_and_an_unknown_key_refetches_once_a_minute() {
    let mock = CalendarMock::start().await.expect("mock");
    let clock = Arc::new(ManualClock::new(jiff::Timestamp::now()));
    let client = client_on(&mock, Provider::Google, clock.clone());
    connect(&client).await.expect("first");
    connect(&client).await.expect("cached");
    assert_eq!(mock.key_fetches(), 1);
    mock.rotate_key_id();
    connect(&client)
        .await
        .expect("refetched for the unknown key");
    assert_eq!(mock.key_fetches(), 2);
    mock.rotate_key_id();
    assert!(connect(&client).await.is_err());
    assert_eq!(mock.key_fetches(), 2);
    clock.advance(Duration::from_secs(60));
    connect(&client).await.expect("a minute later");
    assert_eq!(mock.key_fetches(), 3);
}

#[tokio::test]
async fn a_held_exchange_answers_after_the_release() {
    let mock = CalendarMock::start().await.expect("mock");
    let client = client(&mock, Provider::Google);
    let mut hold = mock.hold_next_code_exchange();
    let (grant, ()) = tokio::join!(connect(&client), async {
        hold.reached().await;
        hold.release();
    });
    assert!(grant.is_ok());
}

#[test]
fn a_provider_needs_both_credentials_and_a_safe_base_url() {
    let with = |pairs: &'static [(&str, &str)]| {
        google::settings(move |name| {
            pairs
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| (*value).to_owned())
        })
    };
    assert!(
        with(&[("GOOGLE_OAUTH_CLIENT_ID", "id")])
            .expect("valid")
            .is_none()
    );
    assert!(with(&[("GOOGLE_OAUTH_BASE_URL", "http://provider.example")]).is_err());
    assert!(with(&[("GOOGLE_OAUTH_BASE_URL", "https://provider.example")]).is_ok());
    assert!(with(&[("GOOGLE_OAUTH_BASE_URL", "http://[::1]:9")]).is_ok());
}

#[tokio::test]
async fn an_access_token_is_reused_until_a_minute_before_it_expires() {
    let mock = CalendarMock::start().await.expect("mock");
    let start = jiff::Timestamp::now();
    let clock = Arc::new(ManualClock::new(start));
    let client = client_on(&mock, Provider::Google, clock.clone());
    let credential = credential(&connect(&client).await.expect("grant"));
    let window = Interval {
        start,
        end: start + Duration::from_secs(3600),
    };
    client.free_busy(&credential, window).await.expect("first");

    // The mock's tokens live for an hour. A token request fails from here on, so a call that
    // succeeds has reused the token.
    mock.fail_next_token_request(503);
    clock.advance(Duration::from_secs(3600 - 61));
    client.free_busy(&credential, window).await.expect("reused");

    clock.advance(Duration::from_secs(1));
    assert_eq!(
        client.free_busy(&credential, window).await,
        Err(CalendarError::Retryable)
    );
    client.free_busy(&credential, window).await.expect("fresh");
}
