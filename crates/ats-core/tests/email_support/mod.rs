//! Shared by the email tests: the mock Resend API on `127.0.0.1:0`, the recorded fixtures in
//! `tests/fixtures/email/resend/`, and a sample message.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ats_core::email::{
    EmailTag, IdempotencyKey, Mailbox, OutboundEmail, ResendSender, ResendSettings,
};
use ats_core::secret::Secret;
use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, Method, Response, Uri};
use serde::Deserialize;
use serde_json::Value;
use tokio::net::TcpListener;
use tokio::sync::oneshot;

/// A key that only exists in these tests. It is never a real key.
pub const TEST_KEY: &str = "re_test_not_a_real_key_5b1f";
pub const MESSAGE_ID_PLACEHOLDER: &str = "<MESSAGE-ID>";

pub fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/email/resend")
}

/// A recorded answer: `{"status": …, "headers": {…}, "body": <JSON>}`.
#[derive(Debug, Clone, Deserialize)]
pub struct Fixture {
    pub status: u16,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    pub body: Value,
}

impl Fixture {
    pub fn load(name: &str) -> Self {
        let path = fixtures_dir().join(format!("{name}.json"));
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|err| panic!("read {}: {err}", path.display()));
        serde_json::from_str(&text).unwrap_or_else(|err| panic!("parse {}: {err}", path.display()))
    }

    pub fn response(&self) -> Response<Body> {
        let mut builder = Response::builder()
            .status(self.status)
            .header("content-type", "application/json");
        for (name, value) in &self.headers {
            builder = builder.header(name, value);
        }
        builder
            .body(Body::from(self.body.to_string()))
            .expect("fixture response")
    }
}

#[derive(Debug, Clone)]
pub struct Captured {
    pub method: Method,
    pub target: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Captured {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
}

/// The mock Resend API: it answers every request with one fixture and records the requests.
pub struct MockResend {
    addr: SocketAddr,
    requests: Arc<Mutex<Vec<Captured>>>,
    shutdown: Option<oneshot::Sender<()>>,
}

impl MockResend {
    pub async fn start(reply: Fixture) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        assert!(addr.ip().is_loopback());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = requests.clone();
        let app = axum::Router::new().fallback(
            move |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| {
                let recorded = recorded.clone();
                let reply = reply.clone();
                async move {
                    recorded.lock().unwrap().push(Captured {
                        method,
                        target: uri.to_string(),
                        headers: headers
                            .iter()
                            .map(|(n, v)| {
                                (
                                    n.as_str().to_owned(),
                                    String::from_utf8_lossy(v.as_bytes()).into_owned(),
                                )
                            })
                            .collect(),
                        body: body.to_vec(),
                    });
                    reply.response()
                }
            },
        );
        let (shutdown, stop) = oneshot::channel();
        tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = stop.await;
                })
                .await
                .expect("mock Resend server");
        });
        Self {
            addr,
            requests,
            shutdown: Some(shutdown),
        }
    }

    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn requests(&self) -> Vec<Captured> {
        self.requests.lock().unwrap().clone()
    }
}

impl Drop for MockResend {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
    }
}

pub fn settings(base_url: String) -> ResendSettings {
    ResendSettings {
        api_key: Secret::new(TEST_KEY.to_owned()),
        base_url,
        timeout: Duration::from_secs(10),
    }
}

pub fn sender(mock: &MockResend) -> ResendSender {
    let from = Mailbox::with_name("no-reply@veytor.test", "Veytor Notifications").unwrap();
    ResendSender::direct(&settings(mock.base_url()), from).unwrap()
}

pub fn email() -> OutboundEmail {
    OutboundEmail::new(
        vec![
            Mailbox::with_name("ana.souza@example.com", "Ana \"Ana\" Souza").unwrap(),
            Mailbox::new("joao@example.com.br").unwrap(),
        ],
        "Interview on Monday",
        "Hello Ana,\nyour interview is on Monday.",
        IdempotencyKey::new("invite-0f3e9a").unwrap(),
    )
    .unwrap()
    .with_html_body("<p>Hello Ana,</p>")
    .with_reply_to(Mailbox::with_name("recruiter@example.com", "Rita, Recruiter").unwrap())
    .with_tags(vec![EmailTag::new("kind", "interview_invite").unwrap()])
}
