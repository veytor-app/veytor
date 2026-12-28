//! The authorization, token, revocation and key endpoints of both providers.

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::{Form, Path, Query, State as Extracted};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jiff::Timestamp;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use crate::{Account, CLIENT_SECRET, Fault, Shared, State};

type Parameters = HashMap<String, String>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Provider {
    Google,
    Microsoft,
}

#[derive(Clone)]
pub(crate) struct Granted {
    pub provider: Provider,
    client_id: String,
    pub account: Account,
    scope: String,
}

pub(crate) struct PendingCode {
    granted: Granted,
    redirect_uri: String,
    code_challenge: String,
    nonce: String,
    offline: bool,
    fault: Option<Fault>,
}

pub(crate) fn router(shared: Arc<Shared>) -> Router {
    Router::new()
        .route(
            "/o/oauth2/v2/auth",
            get(|state, query| authorize(Provider::Google, state, query)),
        )
        .route(
            "/token",
            post(|state, form| token(Provider::Google, state, form)),
        )
        .route("/oauth2/v3/certs", get(keys))
        .route("/revoke", post(revoke_token))
        .route(
            "/organizations/oauth2/v2.0/authorize",
            get(|state, query| authorize(Provider::Microsoft, state, query)),
        )
        .route(
            "/organizations/oauth2/v2.0/token",
            post(|state, form| token(Provider::Microsoft, state, form)),
        )
        .route("/organizations/discovery/v2.0/keys", get(keys))
        .route("/inspector/next-account", post(next_account))
        .route("/inspector/next-fault", post(next_fault))
        .route("/inspector/accounts/{email}/revoke", post(revoke_account))
        .route("/inspector/fail-next", post(fail_next))
        .merge(crate::calendar::router())
        .with_state(shared)
}

pub(crate) fn revoke(state: &mut State, email: &str) {
    let ended: Vec<String> = state
        .refresh_tokens
        .iter()
        .filter(|(_, granted)| granted.account.email == email)
        .map(|(token, _)| token.clone())
        .collect();
    for token in ended {
        state.refresh_tokens.remove(&token);
        state.revoked.insert(token);
    }
    state
        .access_tokens
        .retain(|_, granted| granted.account.email != email);
}

fn error(status: StatusCode, code: &str) -> Response {
    (status, Json(json!({ "error": code }))).into_response()
}

async fn authorize(
    provider: Provider,
    Extracted(shared): Extracted<Arc<Shared>>,
    Query(query): Query<Parameters>,
) -> Response {
    let text = |name: &str| query.get(name).cloned().unwrap_or_default();
    let required = [
        "client_id",
        "redirect_uri",
        "state",
        "nonce",
        "code_challenge",
    ];
    if required.iter().any(|name| text(name).is_empty())
        || text("response_type") != "code"
        || text("code_challenge_method") != "S256"
    {
        return error(StatusCode::BAD_REQUEST, "invalid_request");
    }
    let Ok(mut location) = reqwest::Url::parse(&text("redirect_uri")) else {
        return error(StatusCode::BAD_REQUEST, "invalid_request");
    };
    let mut state = shared.state();
    let fault = state.fault.take();
    if fault == Some(Fault::Denied) {
        location
            .query_pairs_mut()
            .append_pair("error", "access_denied")
            .append_pair("state", &text("state"));
    } else {
        let code = next(&mut state, "code");
        let scope = text("scope");
        let asked = |wanted: &str| scope.split(' ').any(|s| s == wanted);
        // Google returns a refresh token on a repeat consent only when asked twice over;
        // Microsoft only with `offline_access`.
        let offline = match provider {
            Provider::Google => text("access_type") == "offline" && text("prompt") == "consent",
            Provider::Microsoft => asked("offline_access"),
        };
        let granted = Granted {
            provider,
            client_id: text("client_id"),
            account: state.account.clone(),
            scope,
        };
        state.codes.insert(
            code.clone(),
            PendingCode {
                granted,
                redirect_uri: text("redirect_uri"),
                code_challenge: text("code_challenge"),
                nonce: text("nonce"),
                offline,
                fault,
            },
        );
        location
            .query_pairs_mut()
            .append_pair("code", &code)
            .append_pair("state", &text("state"));
    }
    (
        StatusCode::FOUND,
        [(header::LOCATION, location.to_string())],
    )
        .into_response()
}

fn next(state: &mut State, kind: &str) -> String {
    state.issued += 1;
    format!("mock-{kind}-{}", state.issued)
}

fn kid(state: &State) -> String {
    format!("mock-key-{}", state.key_number)
}

async fn token(
    provider: Provider,
    Extracted(shared): Extracted<Arc<Shared>>,
    Form(form): Form<Parameters>,
) -> Response {
    let text = |name: &str| form.get(name).map(String::as_str).unwrap_or_default();
    let code_exchange = text("grant_type") == "authorization_code";
    let held = code_exchange.then(|| shared.state().hold.take()).flatten();
    if let Some((reached, release)) = held {
        let _ = reached.send(());
        let _ = release.await;
    }
    let mut state = shared.state();
    if let Some(status) = state.fail_token.pop_front() {
        let status = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        return error(status, "temporarily_unavailable");
    }
    if text("client_id").is_empty() || text("client_secret") != CLIENT_SECRET {
        return error(StatusCode::UNAUTHORIZED, "invalid_client");
    }
    match text("grant_type") {
        "authorization_code" => {
            let Some(code) = state.codes.remove(text("code")) else {
                return error(StatusCode::BAD_REQUEST, "invalid_grant");
            };
            let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(text("code_verifier")));
            if code.granted.provider != provider
                || code.granted.client_id != text("client_id")
                || code.redirect_uri != text("redirect_uri")
                || code.code_challenge != challenge
            {
                return error(StatusCode::BAD_REQUEST, "invalid_grant");
            }
            let id_token = id_token(&shared, &state, &code);
            let mut answer = issue(&mut state, &code.granted, code.offline);
            answer["id_token"] = Value::String(id_token);
            if code.fault == Some(Fault::MissingScope) {
                answer["scope"] = Value::from("openid email");
            }
            if code.fault == Some(Fault::NoRefreshToken)
                && let Some(answer) = answer.as_object_mut()
            {
                answer.remove("refresh_token");
            }
            Json(answer).into_response()
        }
        "refresh_token" => {
            let presented = text("refresh_token");
            let Some(granted) = state.refresh_tokens.get(presented).cloned() else {
                return error(StatusCode::BAD_REQUEST, "invalid_grant");
            };
            // Microsoft rotates the refresh token on every refresh; Google does not.
            Json(issue(&mut state, &granted, provider == Provider::Microsoft)).into_response()
        }
        _ => error(StatusCode::BAD_REQUEST, "unsupported_grant_type"),
    }
}

fn issue(state: &mut State, granted: &Granted, refresh: bool) -> Value {
    let access = next(state, "access");
    state.access_tokens.insert(access.clone(), granted.clone());
    let mut answer = json!({
        "access_token": access,
        "token_type": "Bearer",
        "expires_in": 3600,
        "scope": granted.scope,
    });
    if refresh {
        let token = next(state, "refresh");
        state.refresh_tokens.insert(token.clone(), granted.clone());
        answer["refresh_token"] = Value::String(token);
    }
    answer
}

fn id_token(shared: &Shared, state: &State, code: &PendingCode) -> String {
    let Granted {
        provider,
        client_id,
        account,
        scope,
    } = &code.granted;
    let now = state.now.unwrap_or_else(Timestamp::now).as_second();
    let mut claims = json!({
        "aud": client_id, "nonce": code.nonce, "iat": now, "exp": now + 3600,
    });
    let asked = |wanted: &str| scope.split(' ').any(|s| s == wanted);
    match provider {
        Provider::Google => {
            claims["iss"] = "https://accounts.google.com".into();
            claims["sub"] = account.sub.clone().into();
            if asked("email") {
                claims["email"] = account.email.clone().into();
            }
        }
        Provider::Microsoft => {
            claims["iss"] = format!("{}/{}/v2.0", shared.url, account.tid).into();
            claims["sub"] = account.sub.clone().into();
            claims["tid"] = account.tid.clone().into();
            // Microsoft returns `oid` only with `profile`.
            if asked("profile") {
                claims["oid"] = account.oid.clone().into();
                claims["preferred_username"] = account.email.clone().into();
            }
            if asked("email") && !account.omit_email {
                claims["email"] = account.email.clone().into();
            }
        }
    }
    match code.fault {
        Some(Fault::WrongNonce) => claims["nonce"] = "another-nonce".into(),
        Some(Fault::WrongAudience) => claims["aud"] = "another-client".into(),
        Some(Fault::WrongIssuer) => claims["iss"] = "https://issuer.mock.test".into(),
        Some(Fault::Expired) => claims["exp"] = (now - 120).into(),
        _ => {}
    }
    let token = shared.signer.sign(&kid(state), &claims);
    if code.fault != Some(Fault::BadSignature) {
        return token;
    }
    // Another payload under the same signature.
    claims["jti"] = "tampered".into();
    let other = shared.signer.sign(&kid(state), &claims);
    let signature = token.rsplit('.').next().unwrap_or_default();
    let signed = other.rsplit_once('.').map_or("", |(signed, _)| signed);
    format!("{signed}.{signature}")
}

async fn keys(Extracted(shared): Extracted<Arc<Shared>>) -> Json<Value> {
    let kid = {
        let mut state = shared.state();
        state.key_fetches += 1;
        kid(&state)
    };
    Json(shared.signer.key_set(&kid))
}

/// Google's revocation ends the account's whole grant.
async fn revoke_token(
    Extracted(shared): Extracted<Arc<Shared>>,
    Form(form): Form<Parameters>,
) -> Response {
    let held = shared.state().revocation_hold.take();
    if let Some((reached, release)) = held {
        let _ = reached.send(());
        let _ = release.await;
    }
    let mut state = shared.state();
    state.revocations += 1;
    if let Some(status) = state.fail_revocation.take() {
        let status = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        return error(status, "temporarily_unavailable");
    }
    let token = form.get("token").map(String::as_str).unwrap_or_default();
    let Some(email) = state
        .refresh_tokens
        .get(token)
        .map(|granted| granted.account.email.clone())
    else {
        return error(StatusCode::BAD_REQUEST, "invalid_token");
    };
    revoke(&mut state, &email);
    StatusCode::OK.into_response()
}

async fn next_account(
    Extracted(shared): Extracted<Arc<Shared>>,
    Json(account): Json<Account>,
) -> StatusCode {
    shared.state().account = account;
    StatusCode::NO_CONTENT
}

#[derive(serde::Deserialize)]
struct NextFault {
    fault: Fault,
}

async fn next_fault(
    Extracted(shared): Extracted<Arc<Shared>>,
    Json(body): Json<NextFault>,
) -> StatusCode {
    shared.state().fault = Some(body.fault);
    StatusCode::NO_CONTENT
}

async fn revoke_account(
    Extracted(shared): Extracted<Arc<Shared>>,
    Path(email): Path<String>,
) -> StatusCode {
    revoke(&mut shared.state(), &email);
    StatusCode::NO_CONTENT
}

#[derive(serde::Deserialize)]
struct FailNext {
    status: u16,
    /// With an address, the next calendar request of that account fails; without one, the next
    /// token request.
    email: Option<String>,
}

async fn fail_next(
    Extracted(shared): Extracted<Arc<Shared>>,
    Json(body): Json<FailNext>,
) -> StatusCode {
    let mut state = shared.state();
    match body.email {
        Some(email) => state
            .calendars
            .scripted
            .entry(email)
            .or_default()
            .push_back(crate::calendar::Scripted {
                status: body.status,
                body: json!({ "error": { "code": "temporarily_unavailable" } }),
            }),
        None => state.fail_token.push_back(body.status),
    }
    StatusCode::NO_CONTENT
}
