//! The Resend sender (`POST {base}/emails`). TLS is rustls with the operating system's roots,
//! through the workspace `reqwest`. The API key goes only in `Authorization: Bearer`, marked
//! sensitive; redirects are never followed, so it can never be replayed to another host.
//!
//! A response maps by its HTTP status alone. The provider's error body is never read into an
//! error or a log line.

use std::fmt;
use std::time::Duration;

use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use serde_json::{Map, Value, json};

use crate::email::{
    BoxFuture, EmailError, EmailSender, IDEMPOTENCY_HEADER, Mailbox, OLD_IDEMPOTENCY_HEADER,
    OutboundEmail, SentEmail, log_send, message_id_for,
};
use crate::secret::Secret;

/// How long opening a connection to the API may take; the whole request is bounded by
/// [`ResendSettings::timeout`].
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// `RESEND_API_KEY`, `RESEND_BASE_URL`, and the request timeout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResendSettings {
    pub api_key: Secret<String>,
    /// An `http` or `https` URL without a trailing slash. Tests point it at a local mock.
    pub base_url: String,
    pub timeout: Duration,
}

impl ResendSettings {
    pub const DEFAULT_BASE_URL: &'static str = "https://api.resend.com";
}

/// Sends through the Resend HTTP API.
pub struct ResendSender {
    client: reqwest::Client,
    endpoint: String,
    authorization: HeaderValue,
    from: Mailbox,
}

impl fmt::Debug for ResendSender {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResendSender").finish_non_exhaustive()
    }
}

impl ResendSender {
    /// The production sender. It honours the standard proxy variables (`HTTPS_PROXY`,
    /// `NO_PROXY`, …) for deployments whose egress goes through a proxy.
    pub fn new(settings: &ResendSettings, from: Mailbox) -> Result<Self, EmailError> {
        Self::build(reqwest::Client::builder(), settings, from)
    }

    /// A sender that ignores the proxy variables and connects directly. Tests use it, so a
    /// proxy set on the host can never route a test request off the loopback interface.
    pub fn direct(settings: &ResendSettings, from: Mailbox) -> Result<Self, EmailError> {
        Self::build(reqwest::Client::builder().no_proxy(), settings, from)
    }

    fn build(
        builder: reqwest::ClientBuilder,
        settings: &ResendSettings,
        from: Mailbox,
    ) -> Result<Self, EmailError> {
        let client = builder
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(settings.timeout)
            .user_agent(concat!("veytor/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|_| EmailError::NotConfigured)?;
        let mut authorization =
            HeaderValue::from_str(&format!("Bearer {}", settings.api_key.expose()))
                .map_err(|_| EmailError::NotConfigured)?;
        authorization.set_sensitive(true);
        Ok(Self {
            client,
            endpoint: format!("{}/emails", settings.base_url.trim_end_matches('/')),
            authorization,
            from,
        })
    }

    async fn deliver(&self, email: &OutboundEmail, message_id: &str) -> Result<(), EmailError> {
        let headers = self.request_headers(email)?;
        let body = serde_json::to_vec(&request_body(&self.from, email, message_id))
            .map_err(|_| EmailError::InvalidHeader)?;
        let response = self
            .client
            .post(&self.endpoint)
            .headers(headers)
            .body(body)
            .send()
            .await
            .map_err(|err| {
                if err.is_builder() {
                    // An unusable base URL: a configuration problem, not an outage.
                    EmailError::NotConfigured
                } else if err.is_connect() {
                    EmailError::Rejected {
                        permanent: false,
                        cause: crate::email::RejectionCause::Other,
                    }
                } else {
                    EmailError::Unavailable
                }
            })?;
        let status = response.status().as_u16();
        map_status(status)
    }

    fn request_headers(&self, email: &OutboundEmail) -> Result<HeaderMap, EmailError> {
        let key = email.idempotency_key().as_str();
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, self.authorization.clone());
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        let mut idempotency = HeaderValue::from_str(key).map_err(|_| EmailError::InvalidHeader)?;
        idempotency.set_sensitive(true);
        headers.insert(HeaderName::from_static("idempotency-key"), idempotency);
        Ok(headers)
    }
}

impl EmailSender for ResendSender {
    fn send(&self, email: OutboundEmail) -> BoxFuture<'_, Result<SentEmail, EmailError>> {
        Box::pin(async move {
            let message_id = message_id_for(&email, &self.from);
            let result = self.deliver(&email, &message_id).await.map(|()| SentEmail {
                message_id: message_id.clone(),
            });
            log_send("resend", &message_id, &email, &result);
            result
        })
    }
}

/// Maps a Resend response by its status: 2xx is success; 401 and 403 (missing or invalid key)
/// mean the sender is not configured. A 429 confirms the provider refused the request and can
/// be retried. A 408 or 5xx leaves acceptance uncertain. Other client errors are permanent
/// rejections, except the transient conflict for a concurrent request with the same key.
fn map_status(status: u16) -> Result<(), EmailError> {
    match status {
        200..=299 => Ok(()),
        401 | 403 => Err(EmailError::NotConfigured),
        408 => Err(EmailError::Unavailable),
        409 | 429 => Err(EmailError::Rejected {
            permanent: false,
            cause: crate::email::RejectionCause::Other,
        }),
        400..=499 => Err(EmailError::Rejected {
            permanent: true,
            cause: crate::email::RejectionCause::Other,
        }),
        _ => Err(EmailError::Unavailable),
    }
}

/// `Name <address>`, the name quoted with `"` and `\` escaped, or the bare address.
fn mailbox_string(mailbox: &Mailbox) -> String {
    match mailbox.display_name() {
        Some(name) => {
            let escaped = name.replace('\\', "\\\\").replace('"', "\\\"");
            format!("\"{escaped}\" <{}>", mailbox.address())
        }
        None => mailbox.address().to_owned(),
    }
}

fn request_body(from: &Mailbox, email: &OutboundEmail, message_id: &str) -> Value {
    let mut body = Map::new();
    body.insert(
        "from".into(),
        mailbox_string(&email.sender_mailbox(from)).into(),
    );
    body.insert(
        "to".into(),
        email
            .to()
            .iter()
            .map(mailbox_string)
            .collect::<Vec<_>>()
            .into(),
    );
    if let Some(reply_to) = email.reply_to() {
        body.insert("reply_to".into(), json!([mailbox_string(reply_to)]));
    }
    body.insert("subject".into(), email.subject().into());
    body.insert("text".into(), email.text_body().into());
    if let Some(html) = email.html_body() {
        body.insert("html".into(), html.into());
    }
    let mut headers = json!({
        "Message-ID": format!("<{message_id}>"),
        (IDEMPOTENCY_HEADER): email.idempotency_key().as_str(),
        (OLD_IDEMPOTENCY_HEADER): email.idempotency_key().as_str(),
    });
    for (name, value) in email.unsubscribe_headers() {
        headers[name] = value.into();
    }
    body.insert("headers".into(), headers);
    if !email.tags().is_empty() {
        let tags: Vec<Value> = email
            .tags()
            .iter()
            .map(|tag| json!({"name": tag.name(), "value": tag.value()}))
            .collect();
        body.insert("tags".into(), tags.into());
    }
    Value::Object(body)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outreach_request_headers_hide_sensitive_values_in_debug() {
        let settings = ResendSettings {
            api_key: Secret::new("test-key".to_owned()),
            base_url: ResendSettings::DEFAULT_BASE_URL.to_owned(),
            timeout: Duration::from_secs(5),
        };
        let sender =
            ResendSender::direct(&settings, Mailbox::new("no-reply@veytor.test").unwrap()).unwrap();
        let id = format!(
            "o.{}.signature@reply.veytor.test",
            uuid::Uuid::new_v4().simple()
        );
        let email = OutboundEmail::new(
            vec![Mailbox::new("ada@example.org").unwrap()],
            "Introduction",
            "Hello",
            crate::email::IdempotencyKey::new(&id).unwrap(),
        )
        .unwrap()
        .with_message_id(&id)
        .unwrap();
        let headers = sender.request_headers(&email).unwrap();
        assert_eq!(headers["idempotency-key"], id);
        assert!(!format!("{headers:?}").contains(&id));
    }

    #[test]
    fn statuses_map_by_class() {
        assert_eq!(map_status(200), Ok(()));
        assert_eq!(map_status(202), Ok(()));
        assert_eq!(map_status(301), Err(EmailError::Unavailable));
        assert_eq!(map_status(401), Err(EmailError::NotConfigured));
        assert_eq!(map_status(403), Err(EmailError::NotConfigured));
        assert_eq!(map_status(408), Err(EmailError::Unavailable));
        assert_eq!(
            map_status(429),
            Err(EmailError::Rejected {
                permanent: false,
                cause: crate::email::RejectionCause::Other
            })
        );
        assert_eq!(
            map_status(409),
            Err(EmailError::Rejected {
                permanent: false,
                cause: crate::email::RejectionCause::Other
            })
        );
        for permanent in [400, 404, 405, 422, 451] {
            assert_eq!(
                map_status(permanent),
                Err(EmailError::Rejected {
                    permanent: true,
                    cause: crate::email::RejectionCause::Other
                }),
                "{permanent}"
            );
        }
        assert_eq!(map_status(500), Err(EmailError::Unavailable));
    }

    #[test]
    fn display_names_are_quoted_and_escaped() {
        let mailbox = Mailbox::with_name("a@example.com", r#"A "B" \C"#).unwrap();
        assert_eq!(mailbox_string(&mailbox), r#""A \"B\" \\C" <a@example.com>"#);
        let bare = Mailbox::new("a@example.com").unwrap();
        assert_eq!(mailbox_string(&bare), "a@example.com");
    }

    #[test]
    fn a_key_that_is_not_a_header_value_is_not_configured() {
        let settings = ResendSettings {
            api_key: Secret::new("bad\nkey".to_owned()),
            base_url: ResendSettings::DEFAULT_BASE_URL.to_owned(),
            timeout: Duration::from_secs(5),
        };
        let from = Mailbox::new("no-reply@veytor.test").unwrap();
        assert_eq!(
            ResendSender::direct(&settings, from).unwrap_err(),
            EmailError::NotConfigured
        );
    }
}
