//! Mailed-in resumes and their review over HTTP (resume matching spec §§7.1, 7.4; slice S2 items
//! 2, 3 and 5; ADR 0016 A7).

mod common;
#[path = "common/fast_apply.rs"]
mod support;

use ats_api::app::InboundEmailSettings;
use axum::body::Body;
use axum::http::Request;
use serde_json::{Value, json};

use common::{ORIGIN, PEER, TestResponse, call, from_peer, send};
use support::{Fixture, fixture_built, open_job};

const AUTHSERV: &str = "mx.example.test";

async fn fixture_with_limit(per_hour: u32) -> Fixture {
    fixture_built(
        ats_core::extensions::Extensions::community(),
        move |state| {
            state.with_inbound_email(InboundEmailSettings {
                authserv_id: Some(AUTHSERV.into()),
                new_candidates_per_hour: per_hour,
            })
        },
    )
    .await
}

async fn fixture() -> Fixture {
    fixture_with_limit(100).await
}

enum Who<'a> {
    Session(&'a str),
    Key(&'a str),
}

/// A message from `from` with one PDF holding `marker`.
fn message(headers: &str, from: &str, id: &str, marker: &str) -> String {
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

fn pass(domain: &str) -> String {
    format!("Authentication-Results: {AUTHSERV}; dmarc=pass header.from={domain}\r\n")
}

fn verified(from: &str, id: &str) -> String {
    let domain = from.rsplit('@').next().unwrap();
    message(&pass(domain), from, id, "resume")
}

fn ok(response: &TestResponse) -> Value {
    assert!(response.status.is_success(), "{}", response.text);
    response.json()
}

impl Fixture {
    fn unit_path(&self) -> String {
        format!("/v1/business-units/{}", self.unit)
    }

    async fn post_to(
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

    async fn deliver(&self, key: &str, job: Option<&str>, body: String) -> TestResponse {
        self.post_to(&self.unit, Who::Key(key), job, body).await
    }

    async fn new_key(&self, name: &str, relay: bool) -> TestResponse {
        let body = json!({
            "name": name,
            "grant": { "role": "recruiter", "business_unit_id": self.unit },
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

    async fn key(&self, name: &str, relay: bool) -> String {
        ok(&self.new_key(name, relay).await)["key"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    async fn documents(&self, candidate: &Value) -> Vec<Value> {
        let uri = format!(
            "{}/candidates/{}/documents",
            self.unit_path(),
            candidate.as_str().unwrap()
        );
        let list = ok(&call(&self.router, "GET", &uri, &self.owner, None).await);
        list["items"].as_array().unwrap().clone()
    }

    fn review_path(&self, candidate: &Value, document: &Value) -> String {
        format!(
            "{}/candidates/{}/documents/{}/review",
            self.unit_path(),
            candidate.as_str().unwrap(),
            document.as_str().unwrap()
        )
    }

    async fn review(&self, result: &Value, decision: &str) -> TestResponse {
        let uri = self.review_path(&result["candidate_id"], &result["document_ids"][0]);
        let body = json!({ "decision": decision });
        call(&self.router, "POST", &uri, &self.owner, Some(body)).await
    }

    async fn scalar(&self, sql: &str) -> i64 {
        let mut tx = self.app.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
            .execute(&mut *tx)
            .await
            .unwrap();
        let value = sqlx::query_scalar(sql).fetch_one(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
        value
    }

    async fn nothing_stored(&self) {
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

#[tokio::test]
async fn a_relayed_message_waits_for_review_and_a_retry_changes_nothing() {
    let f = fixture().await;
    let relay = f.key("relay", true).await;

    let first = f
        .deliver(&relay, Some(&f.job), verified("ana@example.com", "1@x"))
        .await;
    assert_eq!(first.status, 201, "{}", first.text);
    let first = first.json();
    assert_eq!(first["created"], true);
    assert_eq!(first["review_status"], "pending_review");
    assert_eq!(first["job_id"], f.job.as_str());

    let again = f
        .deliver(&relay, Some(&f.job), verified("ana@example.com", "1@x"))
        .await;
    assert_eq!(again.status, 200, "{}", again.text);
    assert_eq!(again.json(), first);

    // The same message for no job is a new delivery of the same candidate.
    let general = ok(&f
        .deliver(&relay, None, verified("ana@example.com", "1@x"))
        .await);
    assert_eq!(general["created"], false);
    assert_eq!(general["candidate_id"], first["candidate_id"]);
    assert_eq!(f.count("candidates").await, 1);
    assert_eq!(f.count("inbound_email_receipts").await, 2);
    assert_eq!(f.count("candidate_documents").await, 2);
    assert_eq!(f.count("applications").await, 0);
    assert_eq!(f.count("resume_parses").await, 0);

    let documents = f.documents(&first["candidate_id"]).await;
    assert_eq!(documents[0]["channel"], "inbound_email");
    assert_eq!(documents[0]["review_status"], "pending_review");
    assert_eq!(documents[0]["sender_authentication"]["dmarc"], "pass");
    assert_eq!(documents[0]["posted_by"]["kind"], "api_key");

    // Another message under the same ID is not taken for the retry.
    let other = message(&pass("example.com"), "ana@example.com", "1@x", "other file");
    let collision = f.deliver(&relay, Some(&f.job), other).await;
    assert_eq!(collision.status, 409, "{}", collision.text);
    assert_eq!(f.count("candidate_documents").await, 2);

    // No row of the trail holds the address, its domain or the subject.
    let leaks = f
        .scalar(
            "SELECT count(*) FROM audit_logs a
             WHERE a::text ~* 'ana@|example\\.com|SUBJECT-canary'
               AND a.action LIKE 'inbound_email.%'",
        )
        .await;
    assert_eq!(leaks, 0);
}

#[tokio::test]
async fn an_unverified_sender_stores_nothing() {
    let f = fixture().await;
    let relay = f.key("relay", true).await;
    let from = "ana@example.com";
    let good = pass("example.com");
    for headers in [
        String::new(),
        good.replace(AUTHSERV, "mx.attacker.test"),
        good.replace("dmarc=pass", "dmarc=fail"),
        pass("other.com"),
        format!("X-Hop: 1\r\n{good}"),
        format!("{good}Authentication-Results: {AUTHSERV}; none\r\n"),
        format!("{good}From: eve@example.com\r\n"),
    ] {
        let response = f
            .deliver(&relay, None, message(&headers, from, "1@x", "resume"))
            .await;
        assert_field(&response, "inbound_email.sender_unverified");
    }
    f.nothing_stored().await;
    let refused = f
        .scalar("SELECT count(*) FROM audit_logs WHERE action = 'inbound_email.refused'")
        .await;
    assert_eq!(refused, 7);
}

use support::assert_field;

#[tokio::test]
async fn a_person_or_another_key_is_never_read_as_authenticated() {
    let f = fixture().await;
    let other = f.key("integration", false).await;
    for (who, id, kind) in [
        (Who::Session(&f.owner), "1@x", "user"),
        (Who::Key(&other), "2@x", "api_key"),
    ] {
        let response = f
            .post_to(&f.unit, who, None, verified("ana@example.com", id))
            .await;
        let result = ok(&response);
        let documents = f.documents(&result["candidate_id"]).await;
        let document = documents
            .iter()
            .find(|d| d["id"] == result["document_ids"][0])
            .unwrap();
        assert_eq!(document["sender_authentication"], Value::Null);
        assert_eq!(document["posted_by"]["kind"], kind);
    }
}

#[tokio::test]
async fn a_message_with_nothing_to_import_or_too_large_is_refused() {
    let f = fixture().await;
    let relay = f.key("relay", true).await;
    let plain = format!(
        "{}From: ana@example.com\r\nMessage-ID: <1@x>\r\n\r\nHello\r\n",
        pass("example.com")
    );
    let response = f.deliver(&relay, None, plain).await;
    assert_eq!(response.status, 422, "{}", response.text);
    let large = message(
        &pass("example.com"),
        "ana@example.com",
        "2@x",
        &"a".repeat(25 * 1024 * 1024),
    );
    let response = f.deliver(&relay, None, large).await;
    assert_eq!(response.status, 413, "{}", response.text);
    f.nothing_stored().await;
}

#[tokio::test]
async fn a_job_that_cannot_take_applications_refuses_the_message() {
    let f = fixture().await;
    let relay = f.key("relay", true).await;
    let sql = format!(
        "WITH archived AS (UPDATE pipeline_stages SET archived_at = now()
             WHERE job_id = '{}' AND category = 'active' RETURNING 1) SELECT count(*) FROM archived",
        f.job
    );
    assert!(f.scalar(&sql).await > 0);
    let response = f
        .deliver(&relay, Some(&f.job), verified("ana@example.com", "1@x"))
        .await;
    assert_eq!(response.status, 409, "{}", response.text);
    assert!(
        response.text.contains("pipeline-not-ready"),
        "{}",
        response.text
    );
    f.nothing_stored().await;
}

#[tokio::test]
async fn accept_creates_the_application_and_reject_creates_nothing() {
    let f = fixture().await;
    let relay = f.key("relay", true).await;
    let accepted = ok(&f
        .deliver(&relay, Some(&f.job), verified("ana@example.com", "1@x"))
        .await);

    let response = f.review(&accepted, "accept").await;
    let document = ok(&response);
    assert_eq!(document["review_status"], "accepted");
    assert!(document["application_id"].is_string(), "{document}");
    assert_eq!(f.count("applications").await, 1);
    assert_eq!(f.count("resume_parses").await, 1);
    let sourced = f
        .scalar("SELECT count(*) FROM applications WHERE source = 'email'")
        .await;
    assert_eq!(sourced, 1);
    assert_eq!(f.review(&accepted, "accept").await.status, 409);
    assert_eq!(f.review(&accepted, "reject").await.status, 409);

    // The candidate has applied: the next message is linked to that application.
    let second = ok(&f
        .deliver(&relay, Some(&f.job), verified("ana@example.com", "2@x"))
        .await);
    let linked = ok(&f.review(&second, "accept").await);
    assert_eq!(linked["application_id"], document["application_id"]);
    assert_eq!(f.count("applications").await, 1);

    let rejected = ok(&f
        .deliver(&relay, Some(&f.job), verified("bia@example.com", "3@x"))
        .await);
    let response = f.review(&rejected, "reject").await;
    assert_eq!(response.status, 204, "{}", response.text);
    assert_eq!(f.count("applications").await, 1);
    assert_eq!(f.count("candidate_documents").await, 2);
    assert_eq!(f.count("object_deletions").await, 1);
}

#[tokio::test]
async fn a_closed_job_keeps_the_document_waiting_until_it_is_rejected() {
    let f = fixture().await;
    let relay = f.key("relay", true).await;
    let waiting = ok(&f
        .deliver(&relay, Some(&f.job), verified("ana@example.com", "1@x"))
        .await);
    let close = format!("{}/jobs/{}/close", f.unit_path(), f.job);
    ok(&call(&f.router, "POST", &close, &f.owner, None).await);
    let response = f.review(&waiting, "accept").await;
    assert_eq!(response.status, 409, "{}", response.text);
    let documents = f.documents(&waiting["candidate_id"]).await;
    assert_eq!(documents[0]["review_status"], "pending_review");
    assert_eq!(f.count("applications").await, 0);
    assert_eq!(f.review(&waiting, "reject").await.status, 204);
}

#[tokio::test]
async fn a_key_reviews_nothing_and_the_relay_key_does_nothing_else() {
    let f = fixture().await;
    let relay = f.key("relay", true).await;
    let other = f.key("integration", false).await;
    let waiting = ok(&f
        .deliver(&relay, None, verified("ana@example.com", "1@x"))
        .await);
    let uri = f.review_path(&waiting["candidate_id"], &waiting["document_ids"][0]);
    let candidates = format!("{}/candidates", f.unit_path());
    for key in [&relay, &other] {
        for decision in ["accept", "reject"] {
            let builder = Request::builder()
                .method("POST")
                .uri(&uri)
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {key}"));
            let body = Body::from(json!({ "decision": decision }).to_string());
            let response = send(&f.router, from_peer(builder.body(body).unwrap(), PEER)).await;
            assert_eq!(response.status, 403, "{}", response.text);
        }
    }
    for path in [candidates.as_str(), "/v1/organization", "/v1/me"] {
        let builder = Request::builder()
            .uri(path)
            .header("authorization", format!("Bearer {relay}"));
        let response = send(
            &f.router,
            from_peer(builder.body(Body::empty()).unwrap(), PEER),
        )
        .await;
        assert_eq!(response.status, 403, "{path}: {}", response.text);
    }
    assert_eq!(f.count("candidate_documents").await, 1);

    // One relay key that is not revoked in each unit.
    let second = f.new_key("second relay", true).await;
    assert_eq!(second.status, 409, "{}", second.text);
}

#[tokio::test]
async fn the_database_refuses_a_relay_flag_outside_a_units_organization_key() {
    let f = fixture().await;
    ok(&f.new_key("integration", false).await);
    for change in [
        "business_unit_id = NULL, grant_role = 'admin'",
        "kind = 'mcp', user_id = created_by, business_unit_id = NULL, grant_role = 'admin'",
    ] {
        let mut tx = f.app.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
            .execute(&mut *tx)
            .await
            .unwrap();
        let sql = format!("UPDATE api_keys SET inbound_email_relay = true, {change}");
        let error = sqlx::query(&sql).execute(&mut *tx).await.unwrap_err();
        assert!(error.to_string().contains("api_keys_"), "{error}");
    }
}

#[tokio::test]
async fn another_units_relay_key_finds_nothing_here() {
    let f = fixture().await;
    let other = open_job(&f.app, "globex").await;
    let relay = f.key("relay", true).await;
    let elsewhere = other.unit.to_string();
    let response = f
        .post_to(
            &elsewhere,
            Who::Key(&relay),
            None,
            verified("ana@example.com", "1@x"),
        )
        .await;
    assert_eq!(response.status, 404, "{}", response.text);
    f.nothing_stored().await;
}

#[tokio::test]
async fn the_hourly_limit_counts_new_candidates_only() {
    let f = fixture_with_limit(1).await;
    let relay = f.key("relay", true).await;
    ok(&f
        .deliver(&relay, None, verified("ana@example.com", "1@x"))
        .await);
    let limited = f
        .deliver(&relay, None, verified("bia@example.com", "2@x"))
        .await;
    assert_eq!(limited.status, 429, "{}", limited.text);
    assert_eq!(f.count("candidates").await, 1);
    assert_eq!(f.count("inbound_email_receipts").await, 1);
    ok(&f
        .deliver(&relay, None, verified("ana@example.com", "3@x"))
        .await);
}

#[tokio::test]
async fn two_deliveries_for_the_last_place_create_one_candidate() {
    let f = fixture_with_limit(1).await;
    let relay = f.key("relay", true).await;
    let (first, second) = tokio::join!(
        f.deliver(&relay, None, verified("ana@example.com", "1@x")),
        f.deliver(&relay, None, verified("bia@example.com", "2@x")),
    );
    let mut statuses = [first.status.as_u16(), second.status.as_u16()];
    statuses.sort_unstable();
    // The upload admission of one organization may refuse the second before it is read.
    assert!(
        statuses == [201, 429] || statuses == [201, 503],
        "{statuses:?}"
    );
    assert_eq!(f.count("candidates").await, 1);
}

#[tokio::test]
async fn a_mailed_file_leaves_the_export_with_its_address() {
    let f = fixture().await;
    let relay = f.key("relay", true).await;
    let received = ok(&f
        .deliver(&relay, None, verified("ana@example.com", "1@x"))
        .await);
    let candidate = received["candidate_id"].as_str().unwrap();
    let base = format!("{}/candidates/{candidate}", f.unit_path());
    let export = format!("{base}/export");

    let before = ok(&call(&f.router, "POST", &export, &f.owner, None).await);
    assert_eq!(before["files"].as_array().unwrap().len(), 1, "{before}");
    assert_eq!(before["status"], "complete");
    assert_eq!(
        before["inbound_email_receipts"].as_array().unwrap().len(),
        1
    );
    assert_eq!(
        before["inbound_email_receipts"][0]["sender_authentication"]["header_from_domain"],
        "example.com"
    );

    let correct = json!({ "email": "ana@new.example.org" });
    ok(&call(&f.router, "PATCH", &base, &f.owner, Some(correct)).await);
    let after = ok(&call(&f.router, "POST", &export, &f.owner, None).await);
    assert_eq!(after["files"], json!([]), "{after}");
    assert_eq!(after["status"], "partial");
    assert_eq!(
        after["omitted"],
        json!([{ "section": "candidate_documents", "count": 1,
                 "reason": "confirmed_under_previous_address" }])
    );

    let back = json!({ "email": "ana@example.com" });
    ok(&call(&f.router, "PATCH", &base, &f.owner, Some(back)).await);
    let restored = ok(&call(&f.router, "POST", &export, &f.owner, None).await);
    assert_eq!(restored["files"].as_array().unwrap().len(), 1, "{restored}");
    assert_eq!(restored["omitted"], json!([]));
}
