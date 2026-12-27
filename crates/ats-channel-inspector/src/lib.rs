//! A local stand-in for the messaging providers (async screening spec §7.15, ADR 0018 A8), for
//! the integration and end-to-end tests. It serves the subset of the Graph API the WhatsApp
//! adapter uses, and a test side that reads what was sent and delivers signed webhooks.
//!
//! It is a test tool: it holds synthetic credentials and message contents in memory, and is
//! never part of a release build.

mod templates;
mod tls;

use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine as _;
use ring::{digest, hmac};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

pub use templates::{OPENING, RESUME, documented as documented_templates};
pub use tls::CERTIFICATE_PEM;

/// The voice note every audio fixture serves.
pub const VOICE_NOTE: &[u8] = include_bytes!("../fixtures/voice-note.ogg");

/// One WhatsApp business account with its one number.
#[derive(Clone)]
pub struct WhatsappAccount {
    pub phone_number_id: String,
    pub business_account_id: String,
    pub access_token: String,
    pub app_secret: String,
    /// What the Graph API lists as the account's message templates.
    pub templates: Vec<Value>,
}

impl WhatsappAccount {
    /// An account with the documented templates.
    #[must_use]
    pub fn new(
        phone_number_id: &str,
        business_account_id: &str,
        access_token: &str,
        app_secret: &str,
    ) -> Self {
        Self {
            phone_number_id: phone_number_id.to_owned(),
            business_account_id: business_account_id.to_owned(),
            access_token: access_token.to_owned(),
            app_secret: app_secret.to_owned(),
            templates: documented_templates(),
        }
    }
}

/// A message an adapter sent.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SentMessage {
    pub id: String,
    pub phone_number_id: String,
    pub to: String,
    /// The request body as the provider received it.
    pub payload: Value,
    /// The text, or the template's body with its parameters filled in.
    pub text: String,
}

/// An inbound message a candidate writes.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Inbound {
    pub account_id: String,
    /// The number the candidate writes from; defaults to the first account's.
    #[serde(default)]
    pub phone_number_id: Option<String>,
    pub from: String,
    #[serde(default)]
    pub text: Option<String>,
    /// Sends a voice note.
    #[serde(default)]
    pub audio_fixture: Option<String>,
    /// Taps the quick-reply button with this label on the message named by `context`.
    #[serde(default)]
    pub button: Option<String>,
    /// The provider ID of the message replied to.
    #[serde(default)]
    pub context: Option<String>,
    /// A message of another kind: `image`, `document`, `location`, `reaction`.
    #[serde(default)]
    pub kind: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Receipt {
    pub account_id: String,
    #[serde(default)]
    pub phone_number_id: Option<String>,
    /// The provider ID of a sent message.
    pub message_id: String,
    pub status: String,
    /// The provider's error code of a `failed` status.
    #[serde(default)]
    pub error_code: Option<i64>,
}

/// A signed webhook request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Webhook {
    pub account_id: String,
    pub body: Vec<u8>,
    /// The `X-Hub-Signature-256` value.
    pub signature: String,
}

/// What a delivery got.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Delivery {
    pub delivery_id: usize,
    pub status: u16,
}

/// A request a media endpoint received, to show where an access token went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaRequest {
    pub path: String,
    pub authorized: bool,
}

#[derive(Default)]
struct Store {
    accounts: Vec<WhatsappAccount>,
    sent: Vec<SentMessage>,
    deliveries: Vec<Webhook>,
    /// Media ID to the `url` of its metadata.
    media: HashMap<String, String>,
    media_requests: Vec<MediaRequest>,
    counter: u64,
}

impl Store {
    fn next_id(&mut self, number: &str) -> String {
        self.counter += 1;
        // Like Meta's, the ID encodes the other party's number.
        let raw = format!("{}:{number}", self.counter);
        format!(
            "wamid.{}",
            base64::engine::general_purpose::STANDARD.encode(raw)
        )
    }

    fn account(&self, phone_number_id: Option<&str>) -> Option<&WhatsappAccount> {
        match phone_number_id {
            Some(id) => self.accounts.iter().find(|a| a.phone_number_id == id),
            None => self.accounts.first(),
        }
    }
}

#[derive(Clone)]
struct Shared {
    store: Arc<Mutex<Store>>,
    veytor_url: Arc<Mutex<String>>,
    media_url: Arc<str>,
    http: reqwest::Client,
}

impl Shared {
    fn store(&self) -> MutexGuard<'_, Store> {
        self.store.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A running inspector. It stops when dropped.
pub struct Inspector {
    shared: Shared,
    url: String,
    servers: Vec<JoinHandle<()>>,
}

impl Drop for Inspector {
    fn drop(&mut self) {
        for server in &self.servers {
            server.abort();
        }
    }
}

/// The signature header of `body` under `app_secret`.
#[must_use]
pub fn sign(app_secret: &str, body: &[u8]) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA256, app_secret.as_bytes());
    format!("sha256={}", hex::encode(hmac::sign(&key, body)))
}

impl Inspector {
    /// Starts the provider side on two loopback ports: plain HTTP for the API, HTTPS for media.
    pub async fn start(accounts: Vec<WhatsappAccount>) -> io::Result<Self> {
        Self::start_on(accounts, 0).await
    }

    /// As [`Inspector::start`], with the plain HTTP port fixed, for a server that must know the
    /// address before the inspector runs. Port 0 takes a free one.
    pub async fn start_on(accounts: Vec<WhatsappAccount>, port: u16) -> io::Result<Self> {
        let http_listener = TcpListener::bind(("127.0.0.1", port)).await?;
        let tls_listener = tls::TlsListener::bind().await?;
        let url = format!("http://{}", http_listener.local_addr()?);
        let media_url = format!(
            "https://{}",
            axum::serve::Listener::local_addr(&tls_listener)?
        );
        let shared = Shared {
            store: Arc::new(Mutex::new(Store {
                accounts,
                ..Store::default()
            })),
            veytor_url: Arc::default(),
            media_url: media_url.into(),
            http: reqwest::Client::builder()
                .no_proxy()
                .build()
                .map_err(io::Error::other)?,
        };
        let api = Router::new()
            .route("/v21.0/{business}/phone_numbers", get(phone_numbers))
            .route("/v21.0/{business}/message_templates", get(templates_list))
            .route("/v21.0/{node}/messages", post(send))
            .route("/v21.0/{media}", get(media_metadata))
            .route("/inspector/messages", get(messages))
            .route("/inspector/whatsapp/inbound", post(inbound))
            .route("/inspector/receipts", post(receipts))
            .route("/inspector/replay/{delivery}", post(replay))
            .route("/media/{media}", get(media_download))
            .with_state(shared.clone());
        let media = Router::new()
            .route("/media/{media}", get(media_download))
            .route("/redirect/{media}", get(media_redirect))
            .with_state(shared.clone());
        let servers = vec![
            tokio::spawn(async move {
                let _ = axum::serve(http_listener, api).await;
            }),
            tokio::spawn(async move {
                let _ = axum::serve(tls_listener, media).await;
            }),
        ];
        Ok(Self {
            shared,
            url,
            servers,
        })
    }

    /// The value of `WHATSAPP_GRAPH_BASE_URL`.
    #[must_use]
    pub fn graph_url(&self) -> String {
        format!("{}/v21.0", self.url)
    }

    /// The test side's base URL.
    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    /// The HTTPS base URL of media downloads; its host is `127.0.0.1`.
    #[must_use]
    pub fn media_url(&self) -> &str {
        &self.shared.media_url
    }

    /// Where webhooks go: the Veytor origin.
    pub fn deliver_to(&self, veytor_url: &str) {
        *self
            .shared
            .veytor_url
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = veytor_url.trim_end_matches('/').to_owned();
    }

    pub fn set_templates(&self, business_account_id: &str, templates: Vec<Value>) {
        for account in &mut self.shared.store().accounts {
            if account.business_account_id == business_account_id {
                account.templates.clone_from(&templates);
            }
        }
    }

    /// Makes `media_id` resolve to `url`.
    pub fn set_media_url(&self, media_id: &str, url: &str) {
        self.shared
            .store()
            .media
            .insert(media_id.to_owned(), url.to_owned());
    }

    #[must_use]
    pub fn sent(&self) -> Vec<SentMessage> {
        self.shared.store().sent.clone()
    }

    #[must_use]
    pub fn media_requests(&self) -> Vec<MediaRequest> {
        self.shared.store().media_requests.clone()
    }

    /// The signed webhook of a candidate's message; `None` without a matching account.
    #[must_use]
    pub fn inbound_webhook(&self, inbound: &Inbound) -> Option<Webhook> {
        inbound_webhook(&self.shared, inbound)
    }

    /// The signed webhook of a delivery receipt.
    #[must_use]
    pub fn receipt_webhook(&self, receipt: &Receipt) -> Option<Webhook> {
        receipt_webhook(&self.shared, receipt)
    }
}

fn webhook(account: &WhatsappAccount, account_id: &str, value: (&str, Value)) -> Webhook {
    let mut change = json!({
        "messaging_product": "whatsapp",
        "metadata": { "phone_number_id": account.phone_number_id },
    });
    change[value.0] = json!([value.1]);
    let body = json!({
        "object": "whatsapp_business_account",
        "entry": [{
            "id": account.business_account_id,
            "changes": [{ "field": "messages", "value": change }],
        }],
    })
    .to_string()
    .into_bytes();
    Webhook {
        account_id: account_id.to_owned(),
        signature: sign(&account.app_secret, &body),
        body,
    }
}

fn inbound_webhook(shared: &Shared, inbound: &Inbound) -> Option<Webhook> {
    let mut store = shared.store();
    let account = store.account(inbound.phone_number_id.as_deref())?.clone();
    let from = inbound.from.trim_start_matches('+');
    let id = store.next_id(from);
    let mut message = json!({
        "from": from,
        "id": id,
        "timestamp": jiff::Timestamp::now().as_second().to_string(),
    });
    if let Some(context) = &inbound.context {
        message["context"] = json!({ "id": context });
    }
    if let Some(label) = &inbound.button {
        let named = store
            .sent
            .iter()
            .find(|sent| Some(&sent.id) == inbound.context.as_ref())?;
        let payload = button_payload(&named.payload, label.parse().ok()?)?;
        message["type"] = json!("button");
        message["button"] = json!({ "text": label, "payload": payload });
    } else if inbound.audio_fixture.is_some() {
        let media = format!("media{}", store.counter);
        let url = format!("{}/media/{media}", shared.media_url);
        store.media.insert(media.clone(), url);
        message["type"] = json!("audio");
        message["audio"] = json!({ "id": media, "mime_type": "audio/ogg; codecs=opus" });
    } else if let Some(text) = &inbound.text {
        message["type"] = json!("text");
        message["text"] = json!({ "body": text });
    } else {
        message["type"] = json!(inbound.kind.as_deref()?);
    }
    Some(webhook(
        &account,
        &inbound.account_id,
        ("messages", message),
    ))
}

/// The payload of the button labelled `digit` (the buttons are `1` and `2`, in order).
fn button_payload(sent: &Value, digit: usize) -> Option<Value> {
    let index = digit.checked_sub(1)?.to_string();
    sent["template"]["components"]
        .as_array()?
        .iter()
        .find(|c| c["type"] == "button" && c["index"] == index.as_str())
        .map(|c| c["parameters"][0]["payload"].clone())
}

fn receipt_webhook(shared: &Shared, receipt: &Receipt) -> Option<Webhook> {
    let store = shared.store();
    let account = store.account(receipt.phone_number_id.as_deref())?;
    let mut status = json!({
        "id": receipt.message_id,
        "status": receipt.status,
        "timestamp": jiff::Timestamp::now().as_second().to_string(),
    });
    if let Some(code) = receipt.error_code {
        status["errors"] = json!([{ "code": code }]);
    }
    Some(webhook(account, &receipt.account_id, ("statuses", status)))
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
}

fn refused() -> Response {
    let body = json!({ "error": { "code": 190, "type": "OAuthException" } });
    (StatusCode::UNAUTHORIZED, Json(body)).into_response()
}

fn account_of(shared: &Shared, headers: &HeaderMap) -> Option<WhatsappAccount> {
    let token = bearer(headers)?;
    shared
        .store()
        .accounts
        .iter()
        .find(|account| account.access_token == token)
        .cloned()
}

async fn phone_numbers(
    State(shared): State<Shared>,
    Path(business): Path<String>,
    headers: HeaderMap,
) -> Response {
    match account_of(&shared, &headers) {
        Some(account) if account.business_account_id == business => {
            Json(json!({ "data": [{ "id": account.phone_number_id }] })).into_response()
        }
        _ => refused(),
    }
}

async fn templates_list(
    State(shared): State<Shared>,
    Path(business): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    match account_of(&shared, &headers) {
        Some(account) if account.business_account_id == business => {
            let named: Vec<&Value> = account
                .templates
                .iter()
                .filter(|t| {
                    query
                        .get("name")
                        .is_none_or(|name| t["name"] == name.as_str())
                })
                .collect();
            Json(json!({ "data": named })).into_response()
        }
        _ => refused(),
    }
}

/// The text a candidate reads.
fn rendered(account: &WhatsappAccount, payload: &Value) -> String {
    if let Some(text) = payload["text"]["body"].as_str() {
        return text.to_owned();
    }
    let template = &payload["template"];
    let mut text = account
        .templates
        .iter()
        .find(|t| t["name"] == template["name"] && t["language"] == template["language"]["code"])
        .and_then(|t| t["components"][0]["text"].as_str())
        .unwrap_or_default()
        .to_owned();
    let parameters = template["components"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["type"] == "body")
        .flat_map(|c| c["parameters"].as_array().into_iter().flatten());
    for (index, parameter) in parameters.enumerate() {
        let value = parameter["text"].as_str().unwrap_or_default();
        text = text.replace(&format!("{{{{{}}}}}", index + 1), value);
    }
    text
}

async fn send(
    State(shared): State<Shared>,
    Path(node): Path<String>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> Response {
    let Some(account) = account_of(&shared, &headers).filter(|a| a.phone_number_id == node) else {
        return refused();
    };
    let to = payload["to"].as_str().unwrap_or_default().to_owned();
    let text = rendered(&account, &payload);
    let mut store = shared.store();
    let id = store.next_id(&to);
    store.sent.push(SentMessage {
        id: id.clone(),
        phone_number_id: node,
        to,
        payload,
        text,
    });
    Json(json!({ "messaging_product": "whatsapp", "messages": [{ "id": id }] })).into_response()
}

async fn media_metadata(
    State(shared): State<Shared>,
    Path(media): Path<String>,
    headers: HeaderMap,
) -> Response {
    if account_of(&shared, &headers).is_none() {
        return refused();
    }
    let Some(url) = shared.store().media.get(&media).cloned() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    Json(json!({
        "id": media,
        "url": url,
        "mime_type": "audio/ogg; codecs=opus",
        "sha256": hex::encode(digest::digest(&digest::SHA256, VOICE_NOTE)),
        "file_size": VOICE_NOTE.len(),
    }))
    .into_response()
}

fn record_media(shared: &Shared, path: String, headers: &HeaderMap) {
    shared.store().media_requests.push(MediaRequest {
        path,
        authorized: headers.contains_key(header::AUTHORIZATION),
    });
}

async fn media_download(
    State(shared): State<Shared>,
    Path(media): Path<String>,
    headers: HeaderMap,
) -> Response {
    record_media(&shared, format!("/media/{media}"), &headers);
    if account_of(&shared, &headers).is_none() {
        return refused();
    }
    ([(header::CONTENT_TYPE, "audio/ogg")], VOICE_NOTE).into_response()
}

async fn media_redirect(
    State(shared): State<Shared>,
    Path(media): Path<String>,
    headers: HeaderMap,
) -> Response {
    record_media(&shared, format!("/redirect/{media}"), &headers);
    let location = format!("{}/media/{media}", shared.media_url);
    (StatusCode::FOUND, [(header::LOCATION, location)]).into_response()
}

async fn messages(State(shared): State<Shared>) -> Json<Value> {
    Json(json!({ "messages": shared.store().sent }))
}

/// Posts a webhook to Veytor and keeps it for a replay.
async fn post_webhook(shared: &Shared, webhook: Webhook) -> Response {
    let origin = shared
        .veytor_url
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    let url = format!(
        "{origin}/v1/webhooks/messaging/whatsapp_cloud/{}",
        webhook.account_id
    );
    let request = shared
        .http
        .post(url)
        .header(header::CONTENT_TYPE, "application/json")
        .header("x-hub-signature-256", &webhook.signature)
        .body(webhook.body.clone());
    let delivery_id = {
        let mut store = shared.store();
        store.deliveries.push(webhook);
        store.deliveries.len() - 1
    };
    match request.send().await {
        Ok(response) => Json(Delivery {
            delivery_id,
            status: response.status().as_u16(),
        })
        .into_response(),
        Err(_) => StatusCode::BAD_GATEWAY.into_response(),
    }
}

async fn inbound(State(shared): State<Shared>, Json(inbound): Json<Inbound>) -> Response {
    match inbound_webhook(&shared, &inbound) {
        Some(webhook) => post_webhook(&shared, webhook).await,
        None => StatusCode::UNPROCESSABLE_ENTITY.into_response(),
    }
}

async fn receipts(State(shared): State<Shared>, Json(receipt): Json<Receipt>) -> Response {
    match receipt_webhook(&shared, &receipt) {
        Some(webhook) => post_webhook(&shared, webhook).await,
        None => StatusCode::UNPROCESSABLE_ENTITY.into_response(),
    }
}

async fn replay(State(shared): State<Shared>, Path(delivery): Path<usize>) -> Response {
    let webhook = shared.store().deliveries.get(delivery).cloned();
    match webhook {
        Some(webhook) => post_webhook(&shared, webhook).await,
        None => StatusCode::NOT_FOUND.into_response(),
    }
}
