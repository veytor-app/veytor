//! The adapters that talk to the mock, and the connect flow that gives them a token.

#![allow(dead_code)]

use std::sync::Arc;

use ats_calendar_mock::{CLIENT_SECRET, CalendarMock};
use ats_core::ai::{Clock, SystemClock};
use ats_core::ids::CalendarConnectionId;
use ats_core::scheduling::calendar::adapters::{google, microsoft};
use ats_core::scheduling::calendar::{
    AuthorizationRequest, CalendarError, CalendarProvider, CodeExchange, Credential, Grant,
    OAuthClient, code_challenge,
};
use ats_core::secret::Secret;
use reqwest::Url;

pub const REDIRECT: &str = "https://veytor.example/v1/calendar/oauth/callback";
pub const VERIFIER: &str = "a-verifier-that-only-the-server-knows-0123456789";

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Provider {
    Google,
    Microsoft,
}

pub const BOTH: [Provider; 2] = [Provider::Google, Provider::Microsoft];

pub fn client_on(mock: &CalendarMock, provider: Provider, clock: Arc<dyn Clock>) -> OAuthClient {
    let url = mock.url().to_owned();
    let lookup = move |name: &str| {
        if name.ends_with("_BASE_URL") {
            Some(url.clone())
        } else if name.ends_with("_CLIENT_ID") {
            Some("veytor-client".to_owned())
        } else {
            Some(CLIENT_SECRET.to_owned())
        }
    };
    let settings = match provider {
        Provider::Google => google::settings(lookup),
        Provider::Microsoft => microsoft::settings(lookup),
    };
    let settings = settings.expect("valid settings").expect("configured");
    OAuthClient::new(settings, clock).expect("client")
}

pub fn client(mock: &CalendarMock, provider: Provider) -> OAuthClient {
    client_on(mock, provider, Arc::new(SystemClock))
}

pub fn credential(grant: &Grant) -> Credential {
    let token = grant.refresh_token.expose().clone();
    Credential::new(CalendarConnectionId::new(), 1, Secret::new(token))
}

/// Follows the authorization URL and returns the callback's query.
pub async fn approve(client: &OAuthClient, nonce: &str) -> Url {
    let authorization = client.authorization_url(&AuthorizationRequest {
        state: Secret::new("the-state".to_owned()),
        nonce: Secret::new(nonce.to_owned()),
        code_challenge: code_challenge(VERIFIER),
        redirect_uri: REDIRECT.to_owned(),
    });
    let http = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("client");
    let response = http.get(authorization).send().await.expect("authorize");
    let location = response.headers()["location"].to_str().expect("location");
    Url::parse(location).expect("callback URL")
}

pub fn parameter(url: &Url, name: &str) -> Option<String> {
    url.query_pairs()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.into_owned())
}

pub async fn exchange(
    client: &OAuthClient,
    code: String,
    verifier: &str,
) -> Result<Grant, CalendarError> {
    client
        .exchange_code(&CodeExchange {
            code: Secret::new(code),
            code_verifier: Secret::new(verifier.to_owned()),
            nonce: Secret::new("the-nonce".to_owned()),
            redirect_uri: REDIRECT.to_owned(),
            now: SystemClock.now(),
        })
        .await
}

pub async fn connect(client: &OAuthClient) -> Result<Grant, CalendarError> {
    let callback = approve(client, "the-nonce").await;
    assert_eq!(parameter(&callback, "state").as_deref(), Some("the-state"));
    let code = parameter(&callback, "code").expect("code");
    exchange(client, code, VERIFIER).await
}
