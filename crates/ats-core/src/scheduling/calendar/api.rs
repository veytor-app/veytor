//! The authorized HTTP calls of the calendar APIs, and what their failures mean.
//!
//! No provider text, URL, or token crosses an error.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use reqwest::header::CONTENT_TYPE;
use reqwest::{Method, Url};
use serde_json::Value;
use tokio::sync::OnceCell;

use crate::secret::Secret;

use super::oauth::read_bounded;
use super::{CalendarError, ReconnectReason};

/// An access token and what was learnt with it. Kept in memory only.
pub(super) struct Access {
    pub token: Secret<String>,
    /// The mailbox of the account, which Microsoft's free/busy is asked for by.
    pub mailbox: OnceCell<String>,
}

/// The calendar API of one provider, for one trait call.
pub(super) struct Api<'a> {
    pub http: &'a reqwest::Client,
    pub base: &'a str,
    pub access: Arc<Access>,
    /// Set when the provider refused the access token, so that it is not used again.
    pub unauthorized: Arc<AtomicBool>,
}

pub(super) struct Answer {
    pub status: u16,
    pub body: Option<Value>,
}

impl Answer {
    /// The body of a successful answer. Anything else is the failure it means.
    pub fn success(self) -> Result<Value, CalendarError> {
        if !(200..300).contains(&self.status) {
            return Err(failure(self.status, self.body.as_ref()));
        }
        self.body.ok_or(CalendarError::Retryable)
    }

    /// For a delete or an edit of an event: `false` when the event is already gone.
    pub fn done_or_gone(self) -> Result<bool, CalendarError> {
        match self.status {
            200..300 => Ok(true),
            404 | 410 => Ok(false),
            status => Err(failure(status, self.body.as_ref())),
        }
    }
}

impl Api<'_> {
    /// One request. `path` is split into segments by the caller, so that an ID from the provider
    /// is always one segment.
    pub async fn send(
        &self,
        method: Method,
        path: &[&str],
        query: &[(&str, &str)],
        headers: &[(&str, &str)],
        body: Option<&Value>,
    ) -> Result<Answer, CalendarError> {
        let mut url = Url::parse(self.base).map_err(|_| CalendarError::Retryable)?;
        url.path_segments_mut()
            .map_err(|()| CalendarError::Retryable)?
            .pop_if_empty()
            .extend(path);
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        let mut request = self
            .http
            .request(method, url)
            .bearer_auth(self.access.token.expose());
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        if let Some(body) = body {
            request = request
                .header(CONTENT_TYPE, "application/json")
                .body(body.to_string());
        }
        let response = request.send().await.map_err(|_| CalendarError::Retryable)?;
        let status = response.status().as_u16();
        if status == 401 {
            self.unauthorized.store(true, Ordering::Relaxed);
        }
        let body = read_bounded(response)
            .await
            .ok_or(CalendarError::Retryable)?;
        Ok(Answer {
            status,
            body: serde_json::from_slice(&body).ok(),
        })
    }
}

/// Google's reasons for a `403` that passes.
pub(super) const GOOGLE_PASSING_REASONS: [&str; 4] = [
    "rateLimitExceeded",
    "userRateLimitExceeded",
    "quotaExceeded",
    "internalError",
];

fn failure(status: u16, body: Option<&Value>) -> CalendarError {
    let reasons = |pointer: &str| {
        body.and_then(|body| body.pointer(pointer))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|entry| entry.get("reason")?.as_str())
    };
    let google_reason = |wanted: &[&str]| {
        reasons("/error/errors")
            .chain(reasons("/error/details"))
            .any(|reason| wanted.contains(&reason))
    };
    match status {
        // An expired or withdrawn access token: the next call refreshes, and a refused refresh
        // token is then reported as such.
        401 | 408 | 429 | 500.. => CalendarError::Retryable,
        403 if google_reason(&GOOGLE_PASSING_REASONS) => CalendarError::Retryable,
        403 if google_reason(&["insufficientPermissions", "ACCESS_TOKEN_SCOPE_INSUFFICIENT"]) => {
            CalendarError::NeedsReconnect {
                reason: ReconnectReason::ScopeMissing,
            }
        }
        _ => CalendarError::Permanent {
            code: "calendar.request_refused",
        },
    }
}

/// A join link is shown to the candidate, so only an `https` address is one.
pub(super) fn join_url(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .filter(|url| url.starts_with("https://"))
        .map(str::to_owned)
}
