//! Staff resume upload, parse routes, the resume document of an application, and the resume
//! summary and warnings (resume matching spec §§5.1a, 7.1; slice S1 items 5, 6, 8, 9, 10).

mod common;
#[path = "common/staff_admission.rs"]
mod staff_admission;
#[path = "common/fast_apply.rs"]
mod support;

use std::sync::Arc;
use std::time::Duration;

use ats_core::auth::api_keys::ApiKeyToken;
use ats_core::country_packs::Purpose;
use ats_core::extensions::pii::{FieldView, PiiField, PiiMasker, Viewer};
use ats_core::ids::{BusinessUnitId, CandidateId};
use ats_core::privacy::consents::ConsentAction;
use ats_core::testing::ai_feature::append_consent;
use axum::Router;
use axum::body::Body;
use axum::http::Request;
use serde_json::{Value, json};
use uuid::Uuid;

use common::{ORIGIN, PEER, TestResponse, call, from_peer, send};
use support::{BOUNDARY, Fixture, PDF, assert_field, fixture, fixture_built, open_job};

/// Hides contact details, so the viewer does not open documents.
#[derive(Debug)]
struct HidesContact;

impl PiiMasker for HidesContact {
    fn mask(&self, _: Viewer<'_>, _: BusinessUnitId, field: PiiField, value: &str) -> FieldView {
        match field {
            PiiField::Email | PiiField::Phone => FieldView::Masked,
            _ => FieldView::Visible(value.to_owned()),
        }
    }
}

enum Who<'a> {
    Session(&'a str),
    Key(&'a str),
}

fn multipart(
    uri: &str,
    who: Who<'_>,
    file_name: &str,
    file: &[u8],
    application: Option<&str>,
) -> Request<Body> {
    let mut body = Vec::new();
    body.extend_from_slice(
        format!(
            "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"resume\"; \
             filename=\"{file_name}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(file);
    if let Some(application) = application {
        body.extend_from_slice(
            format!(
                "\r\n--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"document\"\r\n\r\n{}",
                json!({ "application_id": application })
            )
            .as_bytes(),
        );
    }
    body.extend_from_slice(format!("\r\n--{BOUNDARY}--\r\n").as_bytes());
    let builder = Request::builder().method("POST").uri(uri).header(
        "content-type",
        format!("multipart/form-data; boundary={BOUNDARY}"),
    );
    let builder = match who {
        Who::Session(token) => builder
            .header("cookie", format!("__Host-talvoro_session={token}"))
            .header("origin", ORIGIN),
        Who::Key(key) => builder.header("authorization", format!("Bearer {key}")),
    };
    from_peer(builder.body(Body::from(body)).unwrap(), PEER)
}

struct Person {
    id: String,
    base: String,
}

fn ok(response: TestResponse) -> Value {
    assert!(response.status.is_success(), "{}", response.text);
    response.json()
}

impl Fixture {
    fn unit_path(&self) -> String {
        format!("/v1/business-units/{}", self.unit)
    }

    async fn get(&self, uri: &str) -> Value {
        ok(call(&self.router, "GET", uri, &self.owner, None).await)
    }

    async fn person(&self, email: &str) -> Person {
        let candidates = format!("{}/candidates", self.unit_path());
        let body = json!({ "full_name": "Ana Souza", "email": email });
        let created = ok(call(&self.router, "POST", &candidates, &self.owner, Some(body)).await);
        let id = created["id"].as_str().unwrap().to_owned();
        Person {
            base: format!("{candidates}/{id}"),
            id,
        }
    }

    async fn application(&self, job: &str, person: &Person) -> String {
        let uri = format!("{}/jobs/{job}/applications", self.unit_path());
        let body = json!({ "candidate_id": person.id });
        let created = ok(call(&self.router, "POST", &uri, &self.owner, Some(body)).await);
        created["id"].as_str().unwrap().to_owned()
    }

    async fn upload(&self, person: &Person, application: Option<&str>) -> Value {
        let response = self.upload_file(person, "cv.pdf", PDF, application).await;
        assert_eq!(response.status, 201, "{}", response.text);
        response.json()
    }

    async fn upload_file(
        &self,
        person: &Person,
        file_name: &str,
        file: &[u8],
        application: Option<&str>,
    ) -> TestResponse {
        let uri = format!("{}/documents", person.base);
        let request = multipart(
            &uri,
            Who::Session(&self.owner),
            file_name,
            file,
            application,
        );
        send(&self.router, request).await
    }

    async fn api_key(&self) -> String {
        let body = json!({ "name": "integration", "grant": { "role": "admin" } });
        let created = ok(call(
            &self.router,
            "POST",
            "/v1/api-keys",
            &self.owner,
            Some(body),
        )
        .await);
        let key = created["key"].as_str().unwrap().to_owned();
        assert!(ApiKeyToken::parse(&key).is_some());
        key
    }

    async fn select(&self, application: &str, document: &Value) -> TestResponse {
        let uri = format!(
            "{}/applications/{application}/resume-document",
            self.unit_path()
        );
        let body = json!({ "document_id": document });
        call(&self.router, "PUT", &uri, &self.owner, Some(body)).await
    }

    async fn reparse(&self, person: &Person, document: &Value) -> TestResponse {
        let uri = format!("{}/resume-parses", person.base);
        let body = json!({ "document_id": document });
        call(&self.router, "POST", &uri, &self.owner, Some(body)).await
    }

    async fn execute(&self, sql: &str) {
        let mut tx = self.app.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(sql).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    }

    async fn scalar(&self, sql: &str) -> String {
        let mut tx = self.app.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
            .execute(&mut *tx)
            .await
            .unwrap();
        let value = sqlx::query_scalar(sql).fetch_one(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
        value
    }

    /// Grants `ai_scoring` and returns the grant's ID.
    async fn grant(&self, person: &Person) -> Uuid {
        append_consent(
            &self.app.pool,
            self.organization,
            BusinessUnitId::from_uuid(self.unit.parse().unwrap()),
            CandidateId::from_uuid(person.id.parse().unwrap()),
            Purpose::AiScoring,
            ConsentAction::Granted,
            1,
            None,
            common::start_time(),
        )
        .await
        .id
        .as_uuid()
    }

    /// Makes the parse of `document` succeeded under `grant`, with a text, a warning and a
    /// profile.
    async fn succeed(&self, document: &Value, extractor: &str, grant: Uuid) {
        let warnings = r#"[{"code":"prompt_injection","page":1,"start":0,"end":4,"excerpt":"EXCERPT-ignore","limits":[]}]"#;
        let profile = r#"{"version":1,"skills":[{"name":"PROFILE-Rust","windows":[]}]}"#;
        self.execute(&format!(
            "UPDATE resume_parses SET status = 'succeeded', extractor = '{extractor}',
                 source_text = 'TEXT-resume',
                 source_text_sha256 = sha256(convert_to('TEXT-resume', 'UTF8')),
                 authenticity_warnings = '{warnings}', parsed_profile_json = '{profile}',
                 consent_grant_id = '{grant}', completed_at = created_at
             WHERE document_id = '{}'",
            document.as_str().unwrap()
        ))
        .await;
    }

    async fn parse_of(&self, person: &Person, document: &Value) -> Value {
        let list = self.get(&format!("{}/resume-parses", person.base)).await;
        let item = list["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["document_id"] == *document)
            .expect("a parse of the document")
            .clone();
        self.get(&format!(
            "{}/resume-parses/{}",
            person.base,
            item["id"].as_str().unwrap()
        ))
        .await
    }

    async fn card_events(&self) -> String {
        self.scalar("SELECT count(*)::text FROM pipeline_events WHERE kind = 'candidates_changed'")
            .await
    }

    async fn warned(&self, application: &str) -> bool {
        let uri = format!("{}/applications/{application}", self.unit_path());
        self.get(&uri).await["authenticity_warning"]
            .as_bool()
            .unwrap()
    }
}

#[tokio::test]
async fn a_staff_upload_is_accepted_parsed_and_listed() {
    let f = fixture().await;
    let person = f.person("ana@example.com").await;

    let document = f.upload(&person, None).await;

    assert_eq!(document["channel"], "staff_upload");
    assert_eq!(document["review_status"], "accepted");
    assert_eq!(document["file_name"], "cv.pdf");
    assert_eq!(document["can_download"], true);
    assert_eq!(document["submission_id"], Value::Null);
    assert_eq!(document["sender_authentication"], Value::Null);
    let listed = f.get(&format!("{}/documents", person.base)).await;
    assert_eq!(listed["items"], json!([document]));
    let parses = f.get(&format!("{}/resume-parses", person.base)).await;
    assert_eq!(parses["items"][0]["status"], "pending");
    assert_eq!(parses["items"][0]["document_id"], document["id"]);
    assert_eq!(parses["latest_parse_id"], Value::Null);
    let candidate = f.get(&person.base).await;
    assert_eq!(
        candidate["resume"],
        json!({
            "latest_parse_id": null,
            "status": "pending",
            "authenticity_warning": false,
            "pending_review_count": 0,
        })
    );
    assert_eq!(f.count("upload_orphans").await, 0);
    assert_eq!(
        f.scalar(
            "SELECT count(*)::text FROM audit_logs WHERE action = 'candidate_document.uploaded'"
        )
        .await,
        "1"
    );
}

#[tokio::test]
async fn an_upload_tells_open_boards_only_when_it_becomes_the_resume_of_an_application() {
    let f = fixture().await;
    let person = f.person("ana@example.com").await;
    let application = f.application(&f.job, &person).await;

    f.upload(&person, None).await;
    let key = f.api_key().await;
    let uri = format!("{}/documents", person.base);
    let request = multipart(&uri, Who::Key(&key), "cv.pdf", PDF, Some(&application));
    let pending = send(&f.router, request).await;
    assert_eq!(pending.status, 201, "{}", pending.text);
    assert_eq!(f.card_events().await, "0");

    f.upload(&person, Some(&application)).await;
    assert_eq!(f.card_events().await, "1");
}

#[tokio::test]
async fn a_document_without_a_name_can_still_be_downloaded() {
    let f = fixture().await;
    let person = f.person("ana@example.com").await;

    let response = f.upload_file(&person, "\u{200B}", PDF, None).await;

    assert_eq!(response.status, 201, "{}", response.text);
    let document = response.json();
    assert_eq!(document["file_name"], Value::Null);
    assert_eq!(document["can_download"], true);
    let download = format!(
        "{}/documents/{}/download",
        person.base,
        document["id"].as_str().unwrap()
    );
    ok(call(&f.router, "POST", &download, &f.owner, None).await);
}

#[tokio::test]
async fn an_unsupported_or_oversized_file_stores_nothing() {
    let f = fixture().await;
    let person = f.person("ana@example.com").await;

    let text = f.upload_file(&person, "cv.pdf", b"plain text", None).await;
    assert_eq!(text.status, 422, "{}", text.text);
    assert!(text.text.contains("unsupported-file"), "{}", text.text);
    let mut big = PDF.to_vec();
    big.resize(10 * 1024 * 1024 + 1, b' ');
    let big = f.upload_file(&person, "cv.pdf", &big, None).await;
    assert_eq!(big.status, 422, "{}", big.text);

    assert_eq!(f.count("candidate_documents").await, 0);
}

#[tokio::test]
async fn an_api_key_upload_waits_for_review_and_a_key_selects_nothing() {
    let f = fixture().await;
    let person = f.person("ana@example.com").await;
    let application = f.application(&f.job, &person).await;
    let key = f.api_key().await;

    let uri = format!("{}/documents", person.base);
    let request = multipart(&uri, Who::Key(&key), "cv.pdf", PDF, Some(&application));
    let response = send(&f.router, request).await;

    assert_eq!(response.status, 201, "{}", response.text);
    let document = response.json();
    assert_eq!(document["channel"], "api_upload");
    assert_eq!(document["review_status"], "pending_review");
    assert_eq!(document["application_id"], application.as_str());
    assert_eq!(f.count("resume_parses").await, 0);
    let read = format!("{}/applications/{application}", f.unit_path());
    assert_eq!(f.get(&read).await["resume_document_id"], Value::Null);
    let candidate = f.get(&person.base).await;
    assert_eq!(candidate["resume"]["pending_review_count"], 1);

    let put = format!(
        "{}/applications/{application}/resume-document",
        f.unit_path()
    );
    let mut request = common::session_request(
        "PUT",
        &put,
        None,
        Some(&json!({ "document_id": document["id"] })),
    );
    request
        .headers_mut()
        .insert("authorization", format!("Bearer {key}").parse().unwrap());
    let refused = send(&f.router, request).await;
    assert_eq!(refused.status, 403, "{}", refused.text);
    assert_eq!(
        f.scalar("SELECT count(resume_document_id)::text FROM applications")
            .await,
        "0"
    );
    assert_field(
        &f.select(&application, &document["id"]).await,
        "document_id.not_eligible",
    );
    assert_field(
        &f.reparse(&person, &document["id"]).await,
        "document_id.not_eligible",
    );
}

#[tokio::test]
async fn an_accepted_api_upload_is_the_resume_of_its_application() {
    let f = fixture().await;
    let person = f.person("ana@example.com").await;
    let application = f.application(&f.job, &person).await;
    let key = f.api_key().await;
    let uri = format!("{}/documents", person.base);
    let request = multipart(&uri, Who::Key(&key), "cv.pdf", PDF, Some(&application));
    let document = ok(send(&f.router, request).await);
    let grant = f.grant(&person).await;

    let review = format!("{uri}/{}/review", document["id"].as_str().unwrap());
    let body = json!({ "decision": "accept" });
    let accepted = ok(call(&f.router, "POST", &review, &f.owner, Some(body)).await);

    assert_eq!(accepted["review_status"], "accepted");
    assert_eq!(accepted["application_id"], application.as_str());
    // The application reads its resume's warnings, so it is this document.
    f.succeed(&document["id"], "pdf_text", grant).await;
    assert!(f.warned(&application).await);
}

#[tokio::test]
async fn only_staff_selection_changes_which_resume_an_application_has() {
    let f = fixture().await;
    let person = f.person("ana@example.com").await;
    let other = f.person("bea@example.com").await;
    let second_job = support::publish_job(
        &f.app,
        BusinessUnitId::from_uuid(f.unit.parse().unwrap()),
        &f.owner,
    )
    .await;
    let a = f.application(&f.job, &person).await;
    let b = f.application(&second_job, &person).await;
    let of = |application: &str| format!("{}/applications/{application}", f.unit_path());
    let none = f.get(&of(&a)).await;
    assert_eq!(none["resume_document_id"], Value::Null);
    assert_eq!(none["source"], "staff");
    f.upload(&person, Some(&a)).await;
    let second = f.upload(&person, Some(&b)).await;
    let grant = f.grant(&person).await;
    f.succeed(&second["id"], "pdf_text", grant).await;

    // Neither a newer upload for B nor one for no application changes A's resume document.
    let loose = f.upload(&person, None).await;
    f.succeed(&loose["id"], "pdf_text", grant).await;
    assert!(!f.warned(&a).await);
    assert!(f.warned(&b).await);

    let events = "SELECT count(*)::text FROM pipeline_events WHERE kind = 'candidates_changed'";
    let before: u32 = f.scalar(events).await.parse().unwrap();
    let evaluations = format!(
        "SELECT count(*)::text FROM underway.task
         WHERE task_queue_name = 'fit.evaluate_application'
           AND convert_from(input::text::bytea, 'UTF8') LIKE '%{a}%'"
    );
    let queued: u32 = f.scalar(&evaluations).await.parse().unwrap();
    let selected = f.select(&a, &second["id"]).await;
    assert_eq!(selected.status, 200, "{}", selected.text);
    assert_eq!(selected.json()["authenticity_warning"], true);
    assert_eq!(selected.json()["resume_document_id"], second["id"]);
    // The score is of the chosen document, so it is computed again.
    assert_eq!(f.scalar(&evaluations).await, (queued + 1).to_string());
    // One per job of the candidate, so open boards refetch.
    assert_eq!(f.scalar(events).await, (before + 2).to_string());
    let cards = f.get(&format!("{}/applications", person.base)).await;
    assert!(
        cards["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|card| card["authenticity_warning"] == true),
        "{cards}"
    );
    let board = f
        .get(&format!("{}/jobs/{}/pipeline", f.unit_path(), f.job))
        .await;
    assert_eq!(board["stages"][0]["items"][0]["authenticity_warning"], true);
    assert_eq!(
        f.scalar(
            "SELECT count(*)::text FROM audit_logs
             WHERE action = 'application.resume_document_selected'"
        )
        .await,
        "1"
    );

    let theirs = f.upload(&other, None).await;
    assert_field(
        &f.select(&a, &theirs["id"]).await,
        "document_id.not_eligible",
    );
    let crossed = f.upload_file(&other, "cv.pdf", PDF, Some(&a)).await;
    assert_field(&crossed, "application_id.not_of_candidate");
}

#[tokio::test]
async fn an_unconfirmed_or_previous_address_document_is_not_eligible() {
    let f = fixture().await;
    let person = f.person("ana@example.com").await;
    let application = f.application(&f.job, &person).await;
    for (channel, sender) in [
        ("fast_apply", "NULL"),
        ("inbound_email", "sha256('old@example.com')"),
    ] {
        let id = Uuid::new_v4();
        f.execute(&format!(
            "INSERT INTO candidate_documents (id, organization_id, business_unit_id,
                 candidate_id, application_id, kind, object_key, content_kind, size_bytes,
                 sha256, channel, sender_key_digest, created_at)
             VALUES ('{id}', '{}', '{}', '{}', '{application}', 'resume', 'k', 'pdf', 1,
                 repeat('a', 64), '{channel}', {sender}, now())",
            f.organization, f.unit, person.id
        ))
        .await;
        let document = json!(id);
        assert_field(
            &f.select(&application, &document).await,
            "document_id.not_eligible",
        );
        assert_field(
            &f.reparse(&person, &document).await,
            "document_id.not_eligible",
        );
    }
    let read = format!("{}/applications/{application}", f.unit_path());
    assert_eq!(f.get(&read).await["resume_document_id"], Value::Null);
}

#[tokio::test]
async fn a_reparse_waits_for_the_pending_one() {
    let f = fixture().await;
    let person = f.person("ana@example.com").await;
    let document = f.upload(&person, None).await;

    let pending = f.reparse(&person, &document["id"]).await;
    assert_eq!(pending.status, 409, "{}", pending.text);
    let grant = f.grant(&person).await;
    f.succeed(&document["id"], "pdf_text", grant).await;
    let first = f.get(&format!("{}/resume-parses", person.base)).await;
    // Parses of one instant order by id, which is random.
    f.app.clock.advance(Duration::from_secs(1));

    let again = f.reparse(&person, &document["id"]).await;

    assert_eq!(again.status, 202, "{}", again.text);
    assert_eq!(again.json()["status"], "pending");
    let list = f.get(&format!("{}/resume-parses", person.base)).await;
    assert_eq!(list["items"].as_array().unwrap().len(), 2);
    assert_eq!(list["items"][0]["id"], again.json()["id"]);
    assert_eq!(list["latest_parse_id"], first["items"][0]["id"]);
    let summary = f.get(&person.base).await["resume"].clone();
    assert_eq!(summary["status"], "pending");
    assert_eq!(summary["authenticity_warning"], true);
}

#[tokio::test]
async fn what_a_grant_made_shows_only_under_the_active_one() {
    let f = fixture().await;
    let person = f.person("ana@example.com").await;
    let application = f.application(&f.job, &person).await;
    let document = f.upload(&person, Some(&application)).await;
    let old = Uuid::new_v4();
    f.succeed(&document["id"], "pdf_text", old).await;

    let stale = f.parse_of(&person, &document["id"]).await;
    assert_eq!(stale["profile"], Value::Null);
    assert_eq!(stale["source_text"], "TEXT-resume");
    assert_eq!(stale["masked_fields"], json!([]));

    f.succeed(&document["id"], "vision_ocr", old).await;
    let photo = f.parse_of(&person, &document["id"]).await;
    assert_eq!(photo["source_text"], Value::Null);
    assert_eq!(photo["authenticity"]["warnings"], json!([]));
    assert_eq!(photo["warning_codes"], json!([]));
    assert!(!f.warned(&application).await);
    assert_eq!(
        f.get(&person.base).await["resume"]["authenticity_warning"],
        false
    );

    let grant = f.grant(&person).await;
    f.succeed(&document["id"], "vision_ocr", grant).await;
    let shown = f.parse_of(&person, &document["id"]).await;
    assert_eq!(shown["profile"]["skills"][0]["name"], "PROFILE-Rust");
    assert_eq!(shown["source_text"], "TEXT-resume");
    assert_eq!(shown["warning_codes"], json!(["prompt_injection"]));
    assert!(f.warned(&application).await);
}

#[tokio::test]
async fn a_masked_viewer_reads_no_resume_text_and_opens_no_document() {
    let f = fixture().await;
    let person = f.person("ana@example.com").await;
    let document = f.upload(&person, None).await;
    let grant = f.grant(&person).await;
    f.succeed(&document["id"], "pdf_text", grant).await;
    let parse = f.parse_of(&person, &document["id"]).await;
    let masked: Router = f.app.router_with_masker(Arc::new(HidesContact));
    let read = |uri: String| {
        let masked = masked.clone();
        let owner = f.owner.clone();
        async move { call(&masked, "GET", &uri, &owner, None).await }
    };

    let response = read(format!(
        "{}/resume-parses/{}",
        person.base,
        parse["id"].as_str().unwrap()
    ))
    .await;

    assert_eq!(response.status, 200, "{}", response.text);
    for secret in ["TEXT-resume", "EXCERPT-ignore", "PROFILE-Rust"] {
        assert!(!response.text.contains(secret), "{}", response.text);
    }
    assert_eq!(
        response.json()["masked_fields"],
        json!(["source_text", "authenticity.warnings.excerpt", "profile"])
    );
    let documents = read(format!("{}/documents", person.base)).await.json();
    assert_eq!(documents["items"][0]["file_name"], Value::Null);
    assert_eq!(documents["items"][0]["can_download"], false);
}

#[tokio::test]
async fn another_organization_finds_none_of_the_operations() {
    let f = fixture().await;
    let person = f.person("ana@example.com").await;
    let application = f.application(&f.job, &person).await;
    let document = f.upload(&person, Some(&application)).await;
    let parse = f.parse_of(&person, &document["id"]).await;
    let other = open_job(&f.app, "globex").await;

    let body = json!({ "document_id": document["id"] });
    for (method, uri, body) in [
        ("GET", format!("{}/resume-parses", person.base), None),
        (
            "GET",
            format!(
                "{}/resume-parses/{}",
                person.base,
                parse["id"].as_str().unwrap()
            ),
            None,
        ),
        (
            "POST",
            format!("{}/resume-parses", person.base),
            Some(body.clone()),
        ),
        (
            "PUT",
            format!(
                "{}/applications/{application}/resume-document",
                f.unit_path()
            ),
            Some(body.clone()),
        ),
    ] {
        let response = call(&f.router, method, &uri, &other.owner, body).await;
        assert_eq!(response.status, 404, "{method} {uri}: {}", response.text);
    }
    let uri = format!("{}/documents", person.base);
    let request = multipart(&uri, Who::Session(&other.owner), "cv.pdf", PDF, None);
    assert_eq!(send(&f.router, request).await.status, 404);
    assert_eq!(f.count("resume_parses").await, 1);
}

#[tokio::test]
async fn an_upload_leaves_no_trace_of_the_file_name_or_text_in_logs_or_records() {
    let f = fixture().await;
    let person = f.person("ana@example.com").await;
    let logs = common::CapturedLogs::default();
    let guard = logs.install();
    let mut file = PDF.to_vec();
    file.extend_from_slice(b"CANARY-text-7f3a");

    let response = f
        .upload_file(&person, "CANARY-name-7f3a.pdf", &file, None)
        .await;
    drop(guard);

    assert_eq!(response.status, 201, "{}", response.text);
    assert!(!logs.contents().contains("CANARY"), "{}", logs.contents());
    for sql in [
        "SELECT coalesce(string_agg(row_to_json(a)::text, ''), '') FROM audit_logs a",
        "SELECT coalesce(string_agg(object_key, ''), '') FROM candidate_documents",
        "SELECT coalesce(string_agg(convert_from(input::text::bytea, 'UTF8'), ''), '')
         FROM underway.task",
    ] {
        assert!(!f.scalar(sql).await.contains("CANARY"), "{sql}");
    }
}

#[tokio::test]
async fn an_export_holds_the_file_staff_uploaded() {
    let f = fixture().await;
    let person = f.person("ana@example.com").await;
    f.upload(&person, None).await;

    let uri = format!("{}/export", person.base);
    let export = ok(call(&f.router, "POST", &uri, &f.owner, None).await);

    let files = export["files"].as_array().unwrap();
    assert_eq!(files.len(), 1, "{export}");
    assert_eq!(files[0]["submission_confirmed_at"], Value::Null);
    // The portal refuses a document with a section the contract does not declare.
    let contract: Value = serde_json::from_str(&ats_api::openapi::to_json()).unwrap();
    let declared = &contract["components"]["schemas"]["CandidateExport"]["properties"];
    for section in export.as_object().unwrap().keys() {
        assert!(!declared[section].is_null(), "undeclared section {section}");
    }
}

/// The parse an answer to "Parse again" names, and what the audit log says of it.
const REQUESTED: &str = "SELECT coalesce(string_agg(DISTINCT details->>'parse_id', ','), '')
    FROM audit_logs WHERE action = 'resume_parse.requested'";

const REQUESTS: &str =
    "SELECT count(*)::text FROM audit_logs WHERE action = 'resume_parse.requested'";

#[tokio::test]
async fn parse_again_on_a_waiting_parse_returns_it_and_is_audited_each_time() {
    let f = fixture().await;
    let person = f.person("ana@example.com").await;
    let document = f.upload(&person, None).await;
    // Refused requests write nothing.
    assert_eq!(f.reparse(&person, &document["id"]).await.status, 409);
    assert_field(
        &f.reparse(&person, &json!(Uuid::new_v4())).await,
        "document_id.not_eligible",
    );
    assert_eq!(f.scalar(REQUESTS).await, "0");
    f.execute("UPDATE resume_parses SET status = 'awaiting_consent'")
        .await;
    let waiting = f.parse_of(&person, &document["id"]).await["id"].clone();

    for _ in 0..3 {
        let again = f.reparse(&person, &document["id"]).await;
        assert_eq!(again.status, 202, "{}", again.text);
        assert_eq!(again.json()["id"], waiting);
    }

    assert_eq!(
        f.scalar("SELECT count(*)::text FROM resume_parses").await,
        "1"
    );
    assert_eq!(f.scalar(REQUESTS).await, "3");
    assert_eq!(f.scalar(REQUESTED).await, waiting.as_str().unwrap());
    let details = f
        .scalar(
            "SELECT string_agg(DISTINCT details::text, ',') FROM audit_logs
             WHERE action = 'resume_parse.requested'",
        )
        .await;
    assert_eq!(
        serde_json::from_str::<Value>(&details).unwrap(),
        json!({ "document_id": document["id"], "parse_id": waiting })
    );
}

#[tokio::test]
async fn two_concurrent_requests_to_parse_again_insert_one_parse() {
    let f = fixture().await;
    let person = f.person("ana@example.com").await;
    let document = f.upload(&person, None).await;
    let grant = f.grant(&person).await;
    f.succeed(&document["id"], "pdf_text", grant).await;

    let (first, second) = tokio::join!(
        f.reparse(&person, &document["id"]),
        f.reparse(&person, &document["id"])
    );

    let mut statuses = [first.status.as_u16(), second.status.as_u16()];
    statuses.sort_unstable();
    assert_eq!(statuses, [202, 409]);
    assert_eq!(
        f.scalar("SELECT count(*)::text FROM resume_parses").await,
        "2"
    );
    assert_eq!(f.scalar(REQUESTS).await, "1");
}

#[tokio::test]
async fn a_staff_upload_takes_its_turn_behind_public_applications() {
    let mut admission = None;
    let f = fixture_built(ats_core::extensions::Extensions::community(), |state| {
        admission = Some(state.upload_admission());
        state
    })
    .await;
    let ana = f.person("ana@example.com").await;
    let uri = format!("{}/documents", ana.base);
    let request = || multipart(&uri, Who::Session(&f.owner), "cv.pdf", PDF, None);

    staff_admission::assert_takes_its_turn(&f, &admission.unwrap(), request, 201).await;
}
