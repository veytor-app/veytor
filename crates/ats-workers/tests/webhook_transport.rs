//! The real webhook transport against a loopback receiver (ADR 0020 B4).

use std::net::IpAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use ats_core::webhooks::address::AddressPolicy;
use ats_core::webhooks::settings::WebhookSettings;
use ats_core::webhooks::transport::{Admission, Attempt, Outcome, SendError, WebhookTransport};
use ats_workers::webhook_transport::{HttpWebhookTransport, Resolved, Resolver};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

struct Answer(bool);

impl Admission for Answer {
    fn admit<'a>(&'a self) -> Pin<Box<dyn Future<Output = bool> + Send + 'a>> {
        Box::pin(async move { self.0 })
    }
}

/// Answers its first lookup with `first`, any later one with a loopback address.
struct Rebinding {
    first: Vec<IpAddr>,
    lookups: AtomicUsize,
}

impl Resolver for Rebinding {
    fn resolve<'a>(&'a self, _host: &'a str, _port: u16) -> Resolved<'a> {
        let first = self.lookups.fetch_add(1, Ordering::SeqCst) == 0;
        let answer = if first {
            self.first.clone()
        } else {
            vec![IpAddr::from([127, 0, 0, 2])]
        };
        Box::pin(async move { Ok(answer) })
    }
}

fn settings(allowed: &str) -> WebhookSettings {
    WebhookSettings::from_lookup(|name| match name {
        "WEBHOOK_ALLOW_HTTP" => Some("true".to_owned()),
        "WEBHOOK_ALLOWED_CIDRS" => Some(allowed.to_owned()),
        _ => None,
    })
    .unwrap()
}

fn attempt(url: &str) -> Attempt {
    Attempt {
        target: settings("127.0.0.0/8").check(url).unwrap(),
        headers: vec![("x-veytor-event", "webhook.test".to_owned())],
        body: br#"{"id":"1"}"#.to_vec(),
        budget: Duration::from_secs(10),
    }
}

/// Reads one request and answers it; returns what was read (empty when nothing was written).
async fn receiver(response: &'static str) -> (u16, tokio::task::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let task = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        let mut buffer = [0; 1024];
        while !request.ends_with(br#"{"id":"1"}"#) {
            let read = stream.read(&mut buffer).await.unwrap();
            if read == 0 {
                break;
            }
            request.extend_from_slice(&buffer[..read]);
        }
        if !request.is_empty() {
            stream.write_all(response.as_bytes()).await.unwrap();
        }
        String::from_utf8(request).unwrap()
    });
    (port, task)
}

fn transport(policy: AddressPolicy) -> HttpWebhookTransport {
    HttpWebhookTransport::new(policy).unwrap()
}

#[tokio::test]
async fn an_admitted_attempt_posts_the_exact_body_once() {
    let (port, received) =
        receiver("HTTP/1.1 429 Too Many Requests\r\nretry-after: 7\r\ncontent-length: 0\r\n\r\n")
            .await;
    let transport = transport(settings("127.0.0.0/8").addresses);
    let url = format!("http://127.0.0.1:{port}/hook?a=1");
    let outcome = transport.send(&attempt(&url), &Answer(true)).await;
    assert_eq!(
        outcome,
        Outcome::Response {
            status: 429,
            retry_after: Some("7".to_owned())
        }
    );
    let request = received.await.unwrap();
    assert!(
        request.starts_with("POST /hook?a=1 HTTP/1.1\r\n"),
        "{request}"
    );
    assert!(request.contains(&format!("host: 127.0.0.1:{port}\r\n")));
    assert!(request.contains("x-veytor-event: webhook.test\r\n"));
    assert!(request.ends_with("\r\n\r\n{\"id\":\"1\"}"));
}

#[tokio::test]
async fn a_redirect_is_the_outcome_and_is_not_followed() {
    let (port, received) = receiver(
        "HTTP/1.1 302 Found\r\nlocation: http://127.0.0.1:1/\r\ncontent-length: 0\r\n\r\n",
    )
    .await;
    let transport = transport(settings("127.0.0.0/8").addresses);
    let outcome = transport
        .send(
            &attempt(&format!("http://127.0.0.1:{port}/")),
            &Answer(true),
        )
        .await;
    assert!(matches!(outcome, Outcome::Response { status: 302, .. }));
    received.await.unwrap();
}

#[tokio::test]
async fn a_refused_admission_writes_nothing() {
    let (port, received) = receiver("").await;
    let transport = transport(settings("127.0.0.0/8").addresses);
    let outcome = transport
        .send(
            &attempt(&format!("http://127.0.0.1:{port}/")),
            &Answer(false),
        )
        .await;
    assert_eq!(outcome, Outcome::NotAdmitted);
    assert_eq!(received.await.unwrap(), "");
}

#[tokio::test]
async fn the_name_is_resolved_once_and_the_checked_address_is_used() {
    let (port, received) = receiver("HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n").await;
    let resolver = Arc::new(Rebinding {
        first: vec![IpAddr::from([127, 0, 0, 1])],
        lookups: AtomicUsize::new(0),
    });
    let transport = transport(settings("127.0.0.1/32").addresses).with_resolver(resolver.clone());
    let url = format!("http://hooks.example.com:{port}/");
    let outcome = transport.send(&attempt(&url), &Answer(true)).await;
    assert!(matches!(outcome, Outcome::Response { status: 200, .. }));
    assert_eq!(resolver.lookups.load(Ordering::SeqCst), 1);
    received.await.unwrap();
}

#[tokio::test]
async fn one_blocked_address_among_the_resolved_ones_refuses_the_attempt() {
    let resolver = Arc::new(Rebinding {
        first: vec![IpAddr::from([127, 0, 0, 1]), IpAddr::from([10, 0, 0, 1])],
        lookups: AtomicUsize::new(0),
    });
    let transport = transport(settings("127.0.0.0/8").addresses).with_resolver(resolver);
    let outcome = transport
        .send(&attempt("http://hooks.example.com/"), &Answer(true))
        .await;
    assert_eq!(outcome, Outcome::Failed(SendError::BlockedAddress));
}
