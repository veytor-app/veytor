//! The WhatsApp Cloud API adapter (spec §7.2, §7.3, §7.10; ADR 0018 A1): sends through the Graph
//! API, downloads inbound audio, and checks an account before it is stored. No retries here, no
//! redirects, and no token, number, body, or provider response in any error or log line.

use std::collections::BTreeSet;
use std::fmt;
use std::time::Duration;

use reqwest::header::CONTENT_TYPE;
use reqwest::{Method, RequestBuilder, StatusCode, Url};
use ring::digest;
use serde_json::{Value, json};

use crate::ai::BoxFuture;
use crate::business_units::FieldIssue;
use crate::config::{ConfigError, lookup_var};
use crate::country_packs::messaging::{MessageKind, placeholders};
use crate::country_packs::{CountryPackRegistry, NoticeLocale};
use crate::messaging::accounts::{AccountCheck, AccountValidator};
use crate::messaging::templates::{
    TemplateButton, TemplateDefinition, TemplateReadError, TemplateReader, TemplateText,
};
use crate::messaging::{
    AudioMedia, Capabilities, ChannelAccount, ChannelKind, MediaError, MediaRef, MessagingChannel,
    OutboundBody, OutboundMessage, SendFailure, SendResult, Sent, WindowDecision,
};
use crate::secret::Secret;

pub const BASE_URL_VARIABLE: &str = "WHATSAPP_GRAPH_BASE_URL";
pub const MEDIA_HOSTS_VARIABLE: &str = "WHATSAPP_MEDIA_HOSTS";
const DEFAULT_BASE_URL: &str = "https://graph.facebook.com/v21.0";
/// The host Meta serves media downloads from.
const DEFAULT_MEDIA_HOST: &str = "lookaside.fbsbx.com";
const MIN_MAJOR_VERSION: u32 = 21;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
/// One request to the Graph API (the send deadline of ADR 0018 A1).
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
/// The message `POST` ends before the delivery's own deadline does, so an accepted send whose
/// answer stalls is reported as accepted and not as a send to repeat.
const MESSAGE_TIMEOUT: Duration = Duration::from_secs(14);
/// The media metadata and download together.
const MEDIA_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_MEDIA_BYTES: usize = super::super::audio::MAX_BYTES;
const MAX_REPLY_BYTES: usize = 1024 * 1024;
/// Pages of a Graph list the account check follows.
const MAX_PAGES: usize = 20;

/// Where the Graph API is and which hosts media comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphSettings {
    base_url: String,
    media_hosts: Vec<String>,
}

impl GraphSettings {
    /// Reads [`BASE_URL_VARIABLE`] and [`MEDIA_HOSTS_VARIABLE`]. A base URL below `v21.0`, or
    /// over plain HTTP to anything but this machine, refuses startup.
    pub fn from_lookup(lookup: &impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        let base_url = lookup_var(lookup, BASE_URL_VARIABLE)
            .unwrap_or_else(|| DEFAULT_BASE_URL.to_owned())
            .trim_end_matches('/')
            .to_owned();
        if !acceptable_base_url(&base_url) {
            return Err(ConfigError::Invalid {
                name: BASE_URL_VARIABLE,
            });
        }
        let media_hosts: Vec<String> = lookup_var(lookup, MEDIA_HOSTS_VARIABLE)
            .unwrap_or_else(|| DEFAULT_MEDIA_HOST.to_owned())
            .split(',')
            .map(|host| host.trim().to_ascii_lowercase())
            .filter(|host| !host.is_empty())
            .collect();
        if media_hosts.is_empty() {
            return Err(ConfigError::Invalid {
                name: MEDIA_HOSTS_VARIABLE,
            });
        }
        Ok(Self {
            base_url,
            media_hosts,
        })
    }
}

fn acceptable_base_url(raw: &str) -> bool {
    let Ok(url) = Url::parse(raw) else {
        return false;
    };
    let loopback = matches!(url.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"));
    let scheme = url.scheme() == "https" || (url.scheme() == "http" && loopback);
    let major = url
        .path_segments()
        .and_then(|mut segments| segments.next_back())
        .and_then(|segment| segment.strip_prefix('v'))
        .and_then(|version| version.split('.').next())
        .and_then(|major| major.parse::<u32>().ok());
    scheme
        && url.query().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && major.is_some_and(|major| major >= MIN_MAJOR_VERSION)
}

/// The adapter could not be built.
#[derive(Debug, thiserror::Error)]
#[error("the WhatsApp HTTP client could not be built")]
pub struct ClientError;

/// The adapter of `whatsapp_cloud` accounts.
#[derive(Clone)]
pub struct WhatsappCloud {
    http: reqwest::Client,
    settings: GraphSettings,
}

impl fmt::Debug for WhatsappCloud {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WhatsappCloud").finish_non_exhaustive()
    }
}

/// A call that got no usable answer.
enum Failure {
    /// No answer, a server error, or a throttle.
    Transient,
    /// A success status whose body could not be read: the provider took the request.
    Unread,
    /// The provider refused: its status and error code.
    Refused(StatusCode, i64),
}

/// The Graph API codes that say "later": throttles and temporary faults.
const TRANSIENT_CODES: [i64; 9] = [1, 2, 4, 80007, 130_429, 131_016, 131_048, 131_056, 133_016];
/// The recipient stopped messages from this business.
pub(super) const OPTED_OUT_CODE: i64 = 131_050;

/// What an error answer of the Graph API means.
fn failure(status: StatusCode, body: &Value) -> Failure {
    let code = body["error"]["code"].as_i64().unwrap_or(0);
    if status.is_server_error()
        || status == StatusCode::TOO_MANY_REQUESTS
        || TRANSIENT_CODES.contains(&code)
    {
        Failure::Transient
    } else {
        Failure::Refused(status, code)
    }
}

/// The send outcome of a failed call.
fn send_failure(failure: Failure) -> SendFailure {
    match failure {
        Failure::Transient => SendFailure::Retryable,
        // The message was accepted: a repeat could reach the candidate twice.
        Failure::Unread => SendFailure::Permanent {
            code: "answer_unreadable",
        },
        Failure::Refused(_, OPTED_OUT_CODE) => SendFailure::OptedOut,
        Failure::Refused(status, code) => SendFailure::Permanent {
            code: if status == StatusCode::UNAUTHORIZED || code == 190 {
                "access_refused"
            } else {
                "provider_refused"
            },
        },
    }
}

impl WhatsappCloud {
    pub fn new(settings: GraphSettings) -> Result<Self, ClientError> {
        Self::build(reqwest::Client::builder(), settings)
    }

    /// An adapter that ignores the proxy variables and also trusts `root`, a PEM certificate.
    /// Tests use it with the channel inspector.
    pub fn direct(settings: GraphSettings, root: Option<&[u8]>) -> Result<Self, ClientError> {
        let mut builder = reqwest::Client::builder().no_proxy();
        if let Some(pem) = root {
            builder = builder.add_root_certificate(
                reqwest::Certificate::from_pem(pem).map_err(|_| ClientError)?,
            );
        }
        Self::build(builder, settings)
    }

    fn build(
        builder: reqwest::ClientBuilder,
        settings: GraphSettings,
    ) -> Result<Self, ClientError> {
        let http = builder
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(CONNECT_TIMEOUT)
            .user_agent(concat!("veytor/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|_| ClientError)?;
        Ok(Self { http, settings })
    }

    /// The Graph URL of `segments`, each one percent-encoded, so an identifier cannot leave its
    /// place in the path.
    fn url(&self, segments: &[&str]) -> Result<Url, Failure> {
        let mut url = Url::parse(&self.settings.base_url).map_err(|_| Failure::Transient)?;
        if segments.iter().any(|s| matches!(*s, "" | "." | "..")) {
            return Err(Failure::Refused(StatusCode::NOT_FOUND, 0));
        }
        url.path_segments_mut()
            .map_err(|()| Failure::Transient)?
            .extend(segments);
        Ok(url)
    }

    fn request(&self, method: Method, url: Url, token: &Secret<String>) -> RequestBuilder {
        self.http
            .request(method, url)
            .bearer_auth(token.expose())
            .timeout(REQUEST_TIMEOUT)
    }

    async fn answer(&self, request: RequestBuilder) -> Result<Value, Failure> {
        let response = request.send().await.map_err(|_| Failure::Transient)?;
        let status = response.status();
        let body = read(response, MAX_REPLY_BYTES).await.map_err(|_| {
            if status.is_success() {
                Failure::Unread
            } else {
                Failure::Transient
            }
        })?;
        let value: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        if status.is_success() {
            return Ok(value);
        }
        Err(failure(status, &value))
    }

    /// The request body of a message.
    fn payload(message: &OutboundMessage) -> Value {
        let recipient = message.recipient.expose().trim_start_matches('+');
        let mut payload = json!({
            "messaging_product": "whatsapp",
            "recipient_type": "individual",
            "to": recipient,
        });
        match &message.body {
            OutboundBody::Text(text) => {
                payload["type"] = json!("text");
                payload["text"] = json!({ "preview_url": false, "body": text.expose() });
            }
            OutboundBody::Template {
                name,
                language,
                parameters,
                buttons,
            } => {
                let mut components = Vec::new();
                if !parameters.is_empty() {
                    let parameters: Vec<Value> = parameters
                        .iter()
                        .map(|p| json!({ "type": "text", "text": p.expose() }))
                        .collect();
                    components.push(json!({ "type": "body", "parameters": parameters }));
                }
                components.extend(buttons.iter().enumerate().map(|(index, payload)| {
                    json!({
                        "type": "button",
                        "sub_type": "quick_reply",
                        "index": index.to_string(),
                        "parameters": [{ "type": "payload", "payload": payload.expose() }],
                    })
                }));
                payload["type"] = json!("template");
                payload["template"] = json!({
                    "name": name,
                    "language": { "code": language },
                    "components": components,
                });
            }
        }
        payload
    }

    async fn deliver(
        &self,
        account: Option<&ChannelAccount>,
        message: &OutboundMessage,
        window: WindowDecision,
    ) -> SendResult {
        let permanent = |code| Err(SendFailure::Permanent { code });
        let Some(account) = account.filter(|account| account.kind == ChannelKind::Whatsapp) else {
            return permanent("account_missing");
        };
        if matches!(message.body, OutboundBody::Text(_))
            && window == WindowDecision::TemplateRequired
        {
            return permanent("template_required");
        }
        let url = self
            .url(&[&account.sender_id, "messages"])
            .map_err(send_failure)?;
        let request = self
            .request(Method::POST, url, &account.access_secret)
            .timeout(MESSAGE_TIMEOUT)
            .header(CONTENT_TYPE, "application/json")
            .body(Self::payload(message).to_string());
        let answer = self.answer(request).await.map_err(send_failure)?;
        match answer["messages"][0]["id"].as_str() {
            Some(id) => Ok(Sent {
                provider_message_id: Secret::new(id.to_owned()),
            }),
            // Accepted without an ID: a repeat could reach the candidate twice.
            None => permanent("answer_unreadable"),
        }
    }

    async fn media(
        &self,
        account: &ChannelAccount,
        media: &MediaRef,
    ) -> Result<AudioMedia, MediaError> {
        if account.kind != ChannelKind::Whatsapp {
            return Err(MediaError::Unsupported);
        }
        let failed = |failure| match failure {
            Failure::Transient | Failure::Unread => MediaError::Retryable,
            Failure::Refused(StatusCode::NOT_FOUND, _) => MediaError::NotFound,
            Failure::Refused(..) => MediaError::Permanent {
                code: "provider_refused",
            },
        };
        let refused = |code| MediaError::Permanent { code };
        let url = self.url(&[media.0.expose()]).map_err(failed)?;
        let request = self.request(Method::GET, url, &account.access_secret);
        let about = self.answer(request).await.map_err(failed)?;

        // The token goes to this URL, so it is checked first.
        let url = about["url"]
            .as_str()
            .and_then(|url| Url::parse(url).ok())
            .ok_or_else(|| refused("media_url"))?;
        let allowed = url.scheme() == "https"
            && url.username().is_empty()
            && url.password().is_none()
            && url
                .host_str()
                .is_some_and(|host| self.settings.media_hosts.iter().any(|h| h == host));
        if !allowed {
            return Err(refused("media_url"));
        }
        let response = self
            .request(Method::GET, url, &account.access_secret)
            .timeout(MEDIA_TIMEOUT)
            .send()
            .await
            .map_err(|_| MediaError::Retryable)?;
        let status = response.status();
        if status == StatusCode::NOT_FOUND {
            return Err(MediaError::NotFound);
        }
        if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS {
            return Err(MediaError::Retryable);
        }
        if !status.is_success() {
            return Err(refused("media_refused"));
        }
        validate_media(&about, read(response, MAX_MEDIA_BYTES).await?)
    }

    /// Every item of a Graph list, following its cursors.
    async fn list(
        &self,
        check: &AccountCheck,
        edge: &str,
        query: &[(&str, &str)],
    ) -> Result<Vec<Value>, Failure> {
        let mut items = Vec::new();
        let mut after: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let mut url = self.url(&[&check.provider_account_id, edge])?;
            url.query_pairs_mut()
                .extend_pairs(query)
                .append_pair("limit", "100")
                .extend_pairs(after.as_deref().map(|cursor| ("after", cursor)));
            let request = self.request(Method::GET, url, &check.access_secret);
            let mut answer = self.answer(request).await?;
            if let Value::Array(page) = answer["data"].take() {
                items.extend(page);
            }
            after = answer["paging"]["cursors"]["after"]
                .as_str()
                .filter(|_| answer["paging"]["next"].is_string())
                .map(str::to_owned);
            if after.is_none() {
                break;
            }
        }
        Ok(items)
    }

    /// The check of ADR 0018 A1: the token reaches the business account, the number is one of
    /// its numbers, and each opening template says what the packs' opening says.
    async fn check(&self, check: &AccountCheck) -> Result<(), Vec<FieldIssue>> {
        let failed = |failure, pointer| {
            vec![match failure {
                Failure::Transient | Failure::Unread => issue(
                    pointer,
                    "provider.unreachable",
                    "WhatsApp did not answer. Try again.",
                ),
                Failure::Refused(..) => issue(
                    pointer,
                    "provider.refused",
                    "WhatsApp refused this account ID and access token.",
                ),
            }]
        };
        let numbers = self
            .list(check, "phone_numbers", &[("fields", "id")])
            .await
            .map_err(|f| failed(f, "/access_secret"))?;
        if !numbers
            .iter()
            .any(|number| number["id"].as_str() == Some(&check.sender_id))
        {
            return Err(vec![issue(
                "/sender_id",
                "provider.number_unknown",
                "This phone number ID is not of the business account.",
            )]);
        }
        let Some(opening) = &check.templates.opening else {
            return Ok(());
        };
        let query = [
            ("name", opening.name.as_str()),
            ("fields", "name,language,status,components"),
        ];
        let templates = self
            .list(check, "message_templates", &query)
            .await
            .map_err(|f| failed(f, "/templates/opening/name"))?;
        let issues: Vec<FieldIssue> = [
            (NoticeLocale::EnUs, "/templates/opening/languages/en-US"),
            (NoticeLocale::PtBr, "/templates/opening/languages/pt-BR"),
        ]
        .into_iter()
        .filter(|(locale, _)| {
            !templates.iter().any(|template| {
                template["name"].as_str() == Some(&opening.name)
                    && template["language"].as_str() == Some(opening.languages.code(*locale))
                    && is_the_opening(template, *locale)
            })
        })
        .map(|(_, pointer)| {
            issue(
                pointer,
                "templates.opening_mismatch",
                "Register and approve the opening template with the documented text and the \
                 quick-reply buttons 1 and 2.",
            )
        })
        .collect();
        if issues.is_empty() {
            Ok(())
        } else {
            Err(issues)
        }
    }
}

fn issue(pointer: &'static str, code: &'static str, message: &'static str) -> FieldIssue {
    FieldIssue {
        pointer,
        code,
        message,
    }
}

/// A pack's text as Meta registers it: its placeholders numbered `{{1}}`, `{{2}}`, in order.
pub fn template_body(text: &str) -> Option<String> {
    let mut body = String::new();
    let mut rest = text;
    for (index, name) in placeholders(text).ok()?.into_iter().enumerate() {
        let (before, after) = rest.split_once(&format!("{{{name}}}"))?;
        body.push_str(before);
        body.push_str(&format!("{{{{{}}}}}", index + 1));
        rest = after;
    }
    body.push_str(rest);
    Some(body)
}

/// Whether an approved template is the opening of every pack in `locale`: the same body, and the
/// two quick-reply buttons `1` and `2`.
fn is_the_opening(template: &Value, locale: NoticeLocale) -> bool {
    let component = |kind: &str| {
        template["components"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|component| component["type"].as_str() == Some(kind))
    };
    let Some(body) = component("BODY").and_then(|body| body["text"].as_str()) else {
        return false;
    };
    let same_body = CountryPackRegistry::packs().iter().all(|pack| {
        pack.messaging_files()
            .text(MessageKind::Opening, locale)
            .and_then(template_body)
            .is_some_and(|expected| expected == body.replace("\r\n", "\n").trim_end())
    });
    let buttons: Option<Vec<(&str, &str)>> = component("BUTTONS")
        .and_then(|buttons| buttons["buttons"].as_array())
        .and_then(|buttons| {
            buttons
                .iter()
                .map(|b| Some((b["type"].as_str()?, b["text"].as_str()?)))
                .collect()
        });
    template["status"].as_str() == Some("APPROVED")
        && same_body
        && buttons.is_some_and(|b| b == [("QUICK_REPLY", "1"), ("QUICK_REPLY", "2")])
}

fn validate_media(about: &Value, bytes: Vec<u8>) -> Result<AudioMedia, MediaError> {
    let refused = |code| MediaError::Permanent { code };
    let media_type = about["mime_type"]
        .as_str()
        .and_then(|value| value.split(';').next())
        .map(|value| value.trim().to_ascii_lowercase());
    if media_type.as_deref() != Some("audio/ogg") {
        return Err(refused("media_type"));
    }
    if bytes.len() > MAX_MEDIA_BYTES {
        return Err(refused("media_size"));
    }
    if !bytes.starts_with(b"OggS") {
        return Err(refused("media_type"));
    }
    if let Some(expected) = about.get("sha256") {
        let expected = expected.as_str().ok_or_else(|| refused("media_digest"))?;
        let actual = hex::encode(digest::digest(&digest::SHA256, &bytes));
        if !expected.eq_ignore_ascii_case(&actual) {
            return Err(refused("media_digest"));
        }
    }
    Ok(AudioMedia {
        size: bytes.len() as u64,
        bytes,
        media_type: "audio/ogg".to_owned(),
    })
}

/// The body of a response, up to `limit` bytes.
async fn read(mut response: reqwest::Response, limit: usize) -> Result<Vec<u8>, MediaError> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| MediaError::Retryable)? {
        if body.len() + chunk.len() > limit {
            return Err(MediaError::TooLarge);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

impl MessagingChannel for WhatsappCloud {
    fn kind(&self) -> ChannelKind {
        ChannelKind::Whatsapp
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::WHATSAPP
    }

    fn send<'a>(
        &'a self,
        account: Option<&'a ChannelAccount>,
        message: &'a OutboundMessage,
        window: WindowDecision,
    ) -> BoxFuture<'a, SendResult> {
        Box::pin(self.deliver(account, message, window))
    }

    fn fetch_media<'a>(
        &'a self,
        account: &'a ChannelAccount,
        media: &'a MediaRef,
    ) -> BoxFuture<'a, Result<AudioMedia, MediaError>> {
        Box::pin(async move {
            tokio::time::timeout(MEDIA_TIMEOUT, self.media(account, media))
                .await
                .unwrap_or(Err(MediaError::Retryable))
        })
    }
}

impl TemplateReader for WhatsappCloud {
    fn templates<'a>(
        &'a self,
        account: &'a AccountCheck,
        name: &'a str,
    ) -> BoxFuture<'a, Result<Vec<TemplateDefinition>, TemplateReadError>> {
        Box::pin(async move {
            let query = [
                ("name", name),
                ("fields", "name,language,status,components"),
            ];
            let found = self
                .list(account, "message_templates", &query)
                .await
                .map_err(|failure| match failure {
                    Failure::Transient | Failure::Unread => TemplateReadError::Unreachable,
                    Failure::Refused(..) => TemplateReadError::Refused,
                })?;
            // The provider's name filter also matches longer names.
            Ok(found
                .iter()
                .filter(|template| template["name"].as_str() == Some(name))
                .filter_map(definition)
                .collect())
        })
    }
}

/// A template of the Graph API's list.
fn definition(template: &Value) -> Option<TemplateDefinition> {
    let mut text = TemplateText::default();
    for component in template["components"].as_array().into_iter().flatten() {
        let content = component["text"].as_str().map(str::to_owned);
        match component["type"].as_str() {
            Some("HEADER") => text.header = content,
            Some("BODY") => text.body = content.unwrap_or_default(),
            Some("FOOTER") => text.footer = content,
            Some("BUTTONS") => {
                text.buttons = component["buttons"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|button| TemplateButton {
                        quick_reply: button["type"].as_str() == Some("QUICK_REPLY"),
                        text: button["text"].as_str().unwrap_or_default().to_owned(),
                    })
                    .collect();
            }
            _ => {}
        }
    }
    let parameters: BTreeSet<&str> = text
        .body
        .split("{{")
        .skip(1)
        .filter_map(|rest| rest.split_once("}}").map(|(name, _)| name.trim()))
        .collect();
    let body_parameters = u16::try_from(parameters.len()).unwrap_or(u16::MAX);
    Some(TemplateDefinition {
        status: template["status"].as_str()?.to_owned(),
        language: template["language"].as_str()?.to_owned(),
        body_parameters,
        text,
    })
}

impl AccountValidator for WhatsappCloud {
    fn validate<'a>(
        &'a self,
        check: &'a AccountCheck,
    ) -> BoxFuture<'a, Result<(), Vec<FieldIssue>>> {
        Box::pin(self.check(check))
    }
}

#[cfg(test)]
mod tests;
