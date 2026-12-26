//! A mailed-in message and the calls that post and review it.

#![allow(dead_code)] // each test binary uses its own part

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use ats_api::app::InboundEmailSettings;
use ats_core::email::{EmailError, EmailSender, OutboundEmail, SentEmail};
use ats_core::fast_apply::upload::Limits;
use axum::body::Body;
use axum::http::Request;
use serde_json::{Value, json};

use super::common::{ORIGIN, PEER, TestResponse, call, from_peer, send};
use super::support::{Fixture, fixture_built};

pub const AUTHSERV: &str = "mx.example.test";

/// The subjects of the emails the app sent.
#[derive(Default)]
pub struct Outbox(Mutex<Vec<String>>);

impl Outbox {
    pub fn subjects(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

impl EmailSender for Outbox {
    fn send(
        &self,
        message: OutboundEmail,
    ) -> Pin<Box<dyn Future<Output = Result<SentEmail, EmailError>> + Send + '_>> {
        Box::pin(async move {
            self.0.lock().unwrap().push(message.subject().to_owned());
            Ok(SentEmail {
                message_id: "accepted@example.com".to_owned(),
            })
        })
    }
}

async fn built(per_hour: u32, email: Option<Arc<Outbox>>) -> Fixture {
    fixture_built(
        ats_core::extensions::Extensions::community(),
        move |state| {
            let state = state
                .with_inbound_email(InboundEmailSettings {
                    authserv_id: Some(AUTHSERV.into()),
                    new_candidates_per_hour: per_hour,
                })
                // Two deliveries of one organization may be in flight together.
                .with_upload_limits(Limits {
                    total: 5,
                    per_organization: 2,
                });
            match email {
                Some(email) => state.with_email(email),
                None => state,
            }
        },
    )
    .await
}

pub async fn fixture_with_limit(per_hour: u32) -> Fixture {
    built(per_hour, None).await
}

/// A fixture that records the email the app sends.
pub async fn fixture_with_outbox(per_hour: u32) -> (Fixture, Arc<Outbox>) {
    let outbox = Arc::new(Outbox::default());
    (built(per_hour, Some(outbox.clone())).await, outbox)
}

pub async fn fixture() -> Fixture {
    fixture_with_limit(100).await
}

pub enum Who<'a> {
    Session(&'a str),
    Key(&'a str),
}

/// A message from `from` with one PDF holding `marker`.
pub fn message(headers: &str, from: &str, id: &str, marker: &str) -> String {
    format!(
        "{headers}From: Ana Souza <{from}>\r\nMessage-ID: <{id}>\r\n\
         Subject: SUBJECT-canary\r\nMIME-Version: 1.0\r\n\
         Content-Type: multipart/mixed; boundary=b\r\n\r\n\
         --b\r\nContent-Type: text/plain\r\n\r\nHello\r\n\
         --b\r\nContent-Type: application/pdf\r\n\
         Content-Disposition: attachment; filename=\"cv.pdf\"\r\n\r\n\
         %PDF-1.7\n% {marker}\n\r\n--b--\r\n"
    )
}

pub fn pass(domain: &str) -> String {
    format!("Authentication-Results: {AUTHSERV}; dmarc=pass header.from={domain}\r\n")
}

pub fn verified(from: &str, id: &str) -> String {
    let domain = from.rsplit('@').next().unwrap();
    message(&pass(domain), from, id, "resume")
}

pub fn ok(response: &TestResponse) -> Value {
    assert!(response.status.is_success(), "{}", response.text);
    response.json()
}

impl Fixture {
    pub fn unit_path(&self) -> String {
        format!("/v1/business-units/{}", self.unit)
    }

    pub async fn post_to(
        &self,
        unit: &str,
        who: Who<'_>,
        job: Option<&str>,
        body: String,
    ) -> TestResponse {
        let query = job.map_or_else(String::new, |job| format!("?job_id={job}"));
        let builder = Request::builder()
            .method("POST")
            .uri(format!("/v1/business-units/{unit}/inbound-email{query}"))
            .header("content-type", "message/rfc822");
        let builder = match who {
            Who::Session(token) => builder
                .header("cookie", format!("__Host-talvoro_session={token}"))
                .header("origin", ORIGIN),
            Who::Key(key) => builder.header("authorization", format!("Bearer {key}")),
        };
        send(
            &self.router,
            from_peer(builder.body(Body::from(body)).unwrap(), PEER),
        )
        .await
    }

    pub async fn deliver(&self, key: &str, job: Option<&str>, body: String) -> TestResponse {
        self.post_to(&self.unit, Who::Key(key), job, body).await
    }

    pub async fn new_key(&self, name: &str, relay: bool) -> TestResponse {
        self.new_key_in(&self.unit, name, relay).await
    }

    pub async fn new_key_in(&self, unit: &str, name: &str, relay: bool) -> TestResponse {
        let body = json!({
            "name": name,
            "grant": { "role": "recruiter", "business_unit_id": unit },
            "inbound_email_relay": relay,
        });
        call(
            &self.router,
            "POST",
            "/v1/api-keys",
            &self.owner,
            Some(body),
        )
        .await
    }

    pub async fn key(&self, name: &str, relay: bool) -> String {
        ok(&self.new_key(name, relay).await)["key"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    pub async fn documents(&self, candidate: &Value) -> Vec<Value> {
        let uri = format!(
            "{}/candidates/{}/documents",
            self.unit_path(),
            candidate.as_str().unwrap()
        );
        let list = ok(&call(&self.router, "GET", &uri, &self.owner, None).await);
        list["items"].as_array().unwrap().clone()
    }

    pub fn review_path(&self, candidate: &Value, document: &Value) -> String {
        format!(
            "{}/candidates/{}/documents/{}/review",
            self.unit_path(),
            candidate.as_str().unwrap(),
            document.as_str().unwrap()
        )
    }

    pub async fn review(&self, result: &Value, decision: &str) -> TestResponse {
        let uri = self.review_path(&result["candidate_id"], &result["document_ids"][0]);
        let body = json!({ "decision": decision });
        call(&self.router, "POST", &uri, &self.owner, Some(body)).await
    }

    pub async fn scalar(&self, sql: &str) -> i64 {
        let mut tx = self.app.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
            .execute(&mut *tx)
            .await
            .unwrap();
        let value = sqlx::query_scalar(sql).fetch_one(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
        value
    }

    pub async fn nothing_stored(&self) {
        for table in [
            "candidates",
            "candidate_documents",
            "inbound_email_receipts",
            "applications",
        ] {
            assert_eq!(self.count(table).await, 0, "{table}");
        }
    }
}
