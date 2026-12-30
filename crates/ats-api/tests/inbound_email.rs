//! Mailed-in resumes and their review over HTTP (resume matching spec §§7.1, 7.4; slice S2 items
//! 2, 3 and 5; ADR 0016 A7).

mod common;
#[path = "common/inbound_email.rs"]
mod mail;
#[path = "common/staff_admission.rs"]
mod staff_admission;
#[path = "common/fast_apply.rs"]
mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use ats_api::app::InboundEmailSettings;
use ats_core::ai::Clock as _;
use ats_core::auth::sessions::{self, SessionToken};
use ats_core::extensions::pii::{FieldView, PiiField, PiiMasker, Viewer};
use ats_core::ids::{BusinessUnitId, CandidateId, JobId};
use ats_core::jobs::testing as jobs_testing;
use ats_core::privacy::ExportAudience;
use ats_core::privacy::audit::Actor;
use ats_core::privacy::export;
use ats_core::privacy::registry::{self, CandidateRef};
use ats_core::storage::{
    ContentKind, DEFAULT_MAX_OBJECT_BYTES, ErasureReceipt, LocalFsObjectStore, ObjectContent,
    ObjectKey, ObjectStore, SignedUrl, StorageError, StoredObject,
};
use ats_core::{portal, testing};
use axum::body::Body;
use axum::http::Request;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use futures_util::future::BoxFuture;
use serde_json::{Value, json};

use common::{PEER, call, from_peer, send};
use mail::{
    AUTHSERV, Who, fixture, fixture_with_limit, fixture_with_outbox, message, ok, pass, verified,
};
use support::{Fixture, assert_field, fixture_built};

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
    // The message for no job asked for none.
    let asked: Vec<&Value> = documents.iter().map(|d| &d["requested_job"]).collect();
    assert_eq!(asked.iter().filter(|job| job.is_null()).count(), 1);
    assert!(
        asked
            .iter()
            .any(|job| job["id"] == f.job.as_str() && job["title"].is_string())
    );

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

// The ranked list reads this answer, and leaves out a document that has none (ADR 0016 A11).
#[tokio::test]
async fn a_mailed_document_is_stored_as_under_the_current_address() {
    let f = fixture().await;
    let relay = f.key("relay", true).await;

    for id in ["1@x", "2@x"] {
        ok(&f
            .deliver(&relay, Some(&f.job), verified("ana@example.com", id))
            .await);
    }

    let current = f
        .scalar("SELECT count(*) FROM candidate_documents WHERE under_previous_address IS FALSE")
        .await;
    assert_eq!(current, 2);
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
    assert_eq!(document["requested_job"]["id"], f.job.as_str());
    // No submission, so the source and the resume in effect are the only record of the message.
    let uri = format!(
        "{}/applications/{}",
        f.unit_path(),
        document["application_id"].as_str().unwrap()
    );
    let application = ok(&call(&f.router, "GET", &uri, &f.owner, None).await);
    assert_eq!(application["source"], "email");
    assert_eq!(application["intake"], Value::Null);
    assert_eq!(application["resume_document_id"], document["id"]);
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
async fn an_accepted_mailed_photo_is_queued_for_reading() {
    let f = fixture().await;
    let relay = f.key("relay", true).await;
    // The JPEG signature travels as base64.
    let photo = verified("ana@example.com", "1@x")
        .replace("application/pdf", "image/jpeg")
        .replace("cv.pdf\"", "cv.jpg\"\r\nContent-Transfer-Encoding: base64")
        .replace("%PDF-1.7\n% resume\n", "/9j/4A==");
    let received = ok(&f.deliver(&relay, Some(&f.job), photo).await);

    ok(&f.review(&received, "accept").await);
    let queued = f
        .scalar("SELECT count(*) FROM resume_parses WHERE extractor = 'vision_ocr'")
        .await;
    assert_eq!(queued, 1);
}

#[tokio::test]
async fn an_application_from_email_stays_readable_after_a_confirmed_resubmission() {
    let f = fixture().await;
    let relay = f.key("relay", true).await;
    let mailed = ok(&f
        .deliver(&relay, Some(&f.job), verified("ana@example.com", "1@x"))
        .await);
    let accepted = ok(&f.review(&mailed, "accept").await);
    let application = accepted["application_id"].as_str().unwrap().to_owned();

    let mut input = f.input().await;
    input["email"] = json!("ana@example.com");
    input["full_name"] = json!("Ana Souza");
    assert_eq!(f.apply(&input).await.status, 202);
    confirm_application(&f).await;
    assert_eq!(f.count("applications").await, 1);

    let uri = format!("{}/applications/{application}", f.unit_path());
    let read = ok(&call(&f.router, "GET", &uri, &f.owner, None).await);
    assert_eq!(read["intake"]["source"], "email", "{read}");
}

#[tokio::test]
async fn a_viewer_without_contact_details_does_not_see_the_senders_domain() {
    let f = fixture().await;
    let relay = f.key("relay", true).await;
    let received = ok(&f
        .deliver(&relay, Some(&f.job), verified("ana@example.com", "1@x"))
        .await);
    let masked = f.app.router_with_masker(Arc::new(HidesContact));
    let uri = format!(
        "{}/candidates/{}/documents",
        f.unit_path(),
        received["candidate_id"].as_str().unwrap()
    );

    let response = call(&masked, "GET", &uri, &f.owner, None).await;

    assert_eq!(response.status, 200, "{}", response.text);
    assert!(!response.text.contains("example.com"), "{}", response.text);
    let sender = &response.json()["items"][0]["sender_authentication"];
    assert_eq!(sender["header_from_domain"], Value::Null);
    assert_eq!(sender["authserv_id"], AUTHSERV);
    assert_eq!(sender["dmarc"], "pass");
    let revealed = f.documents(&received["candidate_id"]).await;
    assert_eq!(
        revealed[0]["sender_authentication"]["header_from_domain"],
        "example.com"
    );
}

/// Opens the queued confirmation link and confirms its submission, as the applicant does.
async fn confirm_application(f: &Fixture) {
    let mut tx = f.app.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    let (link, nonce): (uuid::Uuid, Vec<u8>) =
        sqlx::query_as("SELECT portal_link_id, token_nonce FROM confirmation_email_outbox")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    tx.commit().await.unwrap();
    let keys = testing::digest_keys();
    let token = keys.confirmation_token(f.organization, link, &nonce);

    let opened = portal(
        f,
        "/v1/portal/application-confirmations",
        None,
        Some(json!({ "token": token.expose() })),
    )
    .await;
    let set = opened.headers["set-cookie"].to_str().unwrap();
    let cookie = set.split(';').next().unwrap().to_owned();
    let listed = Request::builder()
        .uri("/v1/portal/application-submissions")
        .header("cookie", &cookie)
        .header("origin", common::ORIGIN)
        .body(Body::empty())
        .unwrap();
    let listed = ok(&send(&f.router, from_peer(listed, PEER)).await);
    let submission = listed["linked_submission_id"].as_str().unwrap().to_owned();
    let uri = format!("/v1/portal/application-submissions/{submission}/confirmation");
    ok(&portal(f, &uri, Some(&cookie), None).await);
}

async fn portal(
    f: &Fixture,
    uri: &str,
    cookie: Option<&str>,
    body: Option<Value>,
) -> common::TestResponse {
    let mut request = Request::builder()
        .method("POST")
        .uri(uri)
        .header("origin", common::ORIGIN);
    if let Some(cookie) = cookie {
        request = request.header("cookie", cookie);
    }
    let request = match body {
        Some(body) => request
            .header("content-type", "application/json")
            .body(Body::from(body.to_string())),
        None => request.body(Body::empty()),
    };
    send(&f.router, from_peer(request.unwrap(), PEER)).await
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
async fn another_organizations_unit_is_not_found_whatever_the_message_says() {
    let f = fixture().await;
    let (other, _) = testing::create_organization(&f.app.pool, "globex").await;
    let theirs = testing::create_business_unit(&f.app.pool, other, "theirs")
        .await
        .to_string();
    for body in [verified("ana@example.com", "1@x"), "{}".to_owned()] {
        let response = f.post_to(&theirs, Who::Session(&f.owner), None, body).await;
        assert_eq!(response.status, 404, "{}", response.text);
    }
    // Their job under our own unit is not there either.
    let unit = testing::create_business_unit(&f.app.pool, other, "jobs").await;
    let job = testing::pipeline::insert_job(&f.app.pool, other, unit)
        .await
        .to_string();
    let message = verified("ana@example.com", "2@x");
    let response = f
        .post_to(&f.unit, Who::Session(&f.owner), Some(&job), message)
        .await;
    assert_eq!(response.status, 404, "{}", response.text);
    f.nothing_stored().await;
}

#[tokio::test]
async fn another_units_relay_key_finds_nothing_here() {
    let f = fixture().await;
    // The same organization, so that row-level security alone would let the key through.
    let second = testing::create_business_unit(&f.app.pool, f.organization, "second")
        .await
        .to_string();
    let first_key = f.key("relay", true).await;
    let second_key = ok(&f.new_key_in(&second, "second relay", true).await)["key"]
        .as_str()
        .unwrap()
        .to_owned();
    for (unit, key) in [(&second, &first_key), (&f.unit, &second_key)] {
        let message = verified("ana@example.com", "1@x");
        let response = f.post_to(unit, Who::Key(key), None, message).await;
        assert_eq!(response.status, 404, "{}", response.text);
    }
    f.nothing_stored().await;
}

#[tokio::test]
async fn an_archived_units_key_finds_nothing_and_stores_nothing() {
    let f = fixture().await;
    let relay = f.key("relay", true).await;
    let unit = ats_core::ids::BusinessUnitId::from_uuid(f.unit.parse().unwrap());
    testing::set_business_unit_state(&f.app.pool, unit, true, false).await;

    let message = verified("ana@example.com", "1@x");
    let response = f.deliver(&relay, Some(&f.job), message).await;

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
    let (f, outbox) = fixture_with_outbox(1).await;
    // Sessions, so that only the unit's own lock can make the two take turns.
    let (first, second) = in_order(
        &f,
        HOLD_DELIVERY,
        f.post_to(
            &f.unit,
            Who::Session(&f.owner),
            None,
            verified("ana@example.com", "1@x"),
        ),
        f.post_to(
            &f.unit,
            Who::Session(&f.owner),
            None,
            verified("bia@example.com", "2@x"),
        ),
    )
    .await;
    assert_eq!(
        [first.status.as_u16(), second.status.as_u16()],
        [201, 429],
        "{} {}",
        first.text,
        second.text
    );
    assert_eq!(f.count("candidates").await, 1);
    f.app.background.idle().await;
    assert_eq!(outbox.subjects().len(), 1);
}

/// Puts an email to the candidate and a team notification on the job's first stage.
async fn automate_first_stage(f: &Fixture) {
    let stages = format!("{}/jobs/{}/stages", f.unit_path(), f.job);
    let list = ok(&call(&f.router, "GET", &stages, &f.owner, None).await);
    let stage = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|stage| stage["category"] == "active")
        .expect("an active stage");
    let owner = ok(&call(&f.router, "GET", "/v1/me", &f.owner, None).await);
    let body = json!({
        "entry_automations": [
            { "type": "send_candidate_email", "subject": "STAGE-mail", "body": "Message" },
            { "type": "notify_users", "user_ids": [owner["user"]["id"]] },
        ],
        "expected_entry_automations": stage["entry_automations"],
    });
    let uri = format!("{stages}/{}", stage["id"].as_str().unwrap());
    ok(&call(&f.router, "PATCH", &uri, &f.owner, Some(body)).await);
}

async fn assert_no_automation(f: &Fixture) {
    assert_eq!(f.count("applications").await, 0);
    assert_eq!(f.count("stage_automation_runs").await, 0);
    assert_eq!(
        testing::pipeline::queued_stage_entry_jobs(&f.app.pool).await,
        Vec::<uuid::Uuid>::new()
    );
}

#[tokio::test]
async fn nothing_is_sent_about_a_known_candidate_before_the_review() {
    for decision in ["accept", "reject"] {
        let (f, outbox) = fixture_with_outbox(100).await;
        automate_first_stage(&f).await;
        let create = json!({ "full_name": "Ana Souza", "email": "ana@example.com" });
        let uri = format!("{}/candidates", f.unit_path());
        ok(&call(&f.router, "POST", &uri, &f.owner, Some(create)).await);
        f.app.background.idle().await;
        let before = outbox.subjects();
        let relay = f.key("relay", true).await;

        let received = ok(&f
            .deliver(&relay, Some(&f.job), verified("ana@example.com", "1@x"))
            .await);
        assert_eq!(received["created"], false);
        f.app.background.idle().await;
        assert_eq!(outbox.subjects(), before);
        assert_no_automation(&f).await;

        assert!(f.review(&received, decision).await.status.is_success());
        f.app.background.idle().await;
        if decision == "accept" {
            assert_eq!(f.count("stage_automation_runs").await, 2);
        } else {
            assert_eq!(outbox.subjects(), before);
            assert_no_automation(&f).await;
        }
    }
}

#[tokio::test]
async fn a_new_candidate_is_sent_the_privacy_notice_and_nothing_else() {
    let (f, outbox) = fixture_with_outbox(100).await;
    automate_first_stage(&f).await;
    let relay = f.key("relay", true).await;
    let received = ok(&f
        .deliver(&relay, Some(&f.job), verified("ana@example.com", "1@x"))
        .await);
    assert_eq!(received["created"], true);
    f.app.background.idle().await;
    assert_eq!(outbox.subjects().len(), 1, "{:?}", outbox.subjects());
    assert_ne!(outbox.subjects()[0], "STAGE-mail");
    assert_no_automation(&f).await;
}

#[tokio::test]
async fn a_message_that_is_not_taken_sends_no_notice() {
    let (f, outbox) = fixture_with_outbox(1).await;
    let relay = f.key("relay", true).await;
    let unverified = message("", "ana@example.com", "1@x", "resume");
    let refused = f.deliver(&relay, None, unverified).await;
    assert_eq!(refused.status, 422, "{}", refused.text);
    f.app.background.idle().await;
    assert_eq!(outbox.subjects(), Vec::<String>::new());

    ok(&f
        .deliver(&relay, None, verified("ana@example.com", "2@x"))
        .await);
    let limited = f
        .deliver(&relay, None, verified("bia@example.com", "3@x"))
        .await;
    assert_eq!(limited.status, 429, "{}", limited.text);
    f.scalar(
        "WITH archived AS (UPDATE pipeline_stages SET archived_at = now()
             WHERE category = 'active' RETURNING 1) SELECT count(*) FROM archived",
    )
    .await;
    let unready = f
        .deliver(&relay, Some(&f.job), verified("ana@example.com", "4@x"))
        .await;
    assert_eq!(unready.status, 409, "{}", unready.text);
    f.app.background.idle().await;
    // The one notice of the one candidate that was stored.
    assert_eq!(outbox.subjects().len(), 1, "{:?}", outbox.subjects());
}

#[tokio::test]
async fn the_relay_of_an_imported_message_is_answered_with_the_import() {
    let f = fixture().await;
    let relay = f.key("relay", true).await;
    let message = verified("ana@example.com", "1@x");
    let imported = f
        .post_to(
            &f.unit,
            Who::Session(&f.owner),
            Some(&f.job),
            message.clone(),
        )
        .await;
    assert_eq!(imported.status, 201, "{}", imported.text);
    let relayed = f.deliver(&relay, Some(&f.job), message).await;
    assert_eq!(relayed.status, 200, "{}", relayed.text);
    assert_eq!(relayed.json(), imported.json());
    let documents = f.documents(&imported.json()["candidate_id"]).await;
    assert_eq!(documents.len(), 1);
    assert_eq!(documents[0]["sender_authentication"], Value::Null);
    assert_eq!(documents[0]["posted_by"]["kind"], "user");
    assert_eq!(f.count("inbound_email_receipts").await, 1);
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
    assert!(before["inbound_email_receipts"][0]["content_digest"].is_null());
    assert!(!before.to_string().contains("content_digest"), "{before}");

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

#[tokio::test]
async fn erasure_removes_the_receipts_and_no_trail_row_names_the_sender() {
    let f = fixture().await;
    let relay = f.key("relay", true).await;
    let received = ok(&f
        .deliver(
            &relay,
            Some(&f.job),
            verified("ana@domain-canary.test", "1@x"),
        )
        .await);
    ok(&f.review(&received, "accept").await);
    let candidate = received["candidate_id"].as_str().unwrap();
    let erase = format!("{}/candidates/{candidate}/erasure", f.unit_path());
    // Outside the United States no record hold delays the erasure.
    f.scalar(
        "WITH moved AS (UPDATE business_units SET country_code = 'BR' RETURNING 1)
         SELECT count(*) FROM moved",
    )
    .await;
    let body = json!({ "confirm": true });
    let receipt = ok(&call(&f.router, "POST", &erase, &f.owner, Some(body)).await);
    assert_eq!(receipt["status"], "completed", "{receipt}");

    assert_eq!(f.count("inbound_email_receipts").await, 0);
    assert_eq!(f.count("candidate_documents").await, 0);
    assert!(
        f.scalar("SELECT count(*) FROM audit_logs WHERE action = 'inbound_email.received'")
            .await
            > 0
    );
    let leaks = f
        .scalar(
            "SELECT (SELECT count(*) FROM audit_logs a WHERE a::text ~* 'domain-canary')
                  + (SELECT count(*) FROM ai_scoring_audit_logs a WHERE a::text ~* 'domain-canary')",
        )
        .await;
    assert_eq!(leaks, 0);
}

/// A message from `from` under one `Message-ID`, with one PDF for each marker.
fn with_files(from: &str, markers: &[&str]) -> String {
    let parts: String = markers
        .iter()
        .map(|marker| {
            format!(
                "--b\r\nContent-Type: application/pdf\r\n\
                 Content-Disposition: attachment; filename=\"{marker}.pdf\"\r\n\r\n\
                 %PDF-1.7\n% {marker}\n\r\n"
            )
        })
        .collect();
    format!(
        "{}From: <{from}>\r\nMessage-ID: <1@x>\r\nMIME-Version: 1.0\r\n\
         Content-Type: multipart/mixed; boundary=b\r\n\r\n{parts}--b--\r\n",
        pass("example.com")
    )
}

async fn reject(f: &Fixture, received: &Value, index: usize) {
    let uri = f.review_path(&received["candidate_id"], &received["document_ids"][index]);
    let body = json!({ "decision": "reject" });
    let response = call(&f.router, "POST", &uri, &f.owner, Some(body)).await;
    assert!(response.status.is_success(), "{}", response.text);
}

/// Delivers each of `others` and expects a collision that stores nothing, then `same` again and
/// expects `first`.
async fn assert_only_the_same_is_a_retry(
    f: &Fixture,
    relay: &str,
    first: &Value,
    same: String,
    others: [String; 2],
) {
    let documents = f.count("candidate_documents").await;
    for other in others {
        let response = f.deliver(relay, None, other).await;
        assert_eq!(response.status, 409, "{}", response.text);
    }
    let again = f.deliver(relay, None, same).await;
    assert_eq!(again.status, 200, "{}", again.text);
    assert_eq!(again.json()["candidate_id"], first["candidate_id"]);
    assert_eq!(again.json()["document_ids"], first["document_ids"]);
    assert_eq!(f.count("candidate_documents").await, documents);
}

#[tokio::test]
async fn a_message_whose_documents_were_all_rejected_is_still_told_from_another() {
    let f = fixture().await;
    let relay = f.key("relay", true).await;
    let same = || with_files("ana@example.com", &["one"]);
    let first = ok(&f.deliver(&relay, None, same()).await);
    reject(&f, &first, 0).await;

    let others = [
        with_files("ana@example.com", &["two"]),
        with_files("bia@example.com", &["one"]),
    ];
    assert_only_the_same_is_a_retry(&f, &relay, &first, same(), others).await;
}

#[tokio::test]
async fn an_extra_file_is_not_ignored_after_a_document_was_rejected() {
    let f = fixture().await;
    let relay = f.key("relay", true).await;
    let same = || with_files("ana@example.com", &["one", "two"]);
    let first = ok(&f.deliver(&relay, None, same()).await);
    reject(&f, &first, 0).await;

    let others = [
        with_files("ana@example.com", &["one", "two", "three"]),
        with_files("ana@example.com", &["two"]),
    ];
    assert_only_the_same_is_a_retry(&f, &relay, &first, same(), others).await;
}

#[tokio::test]
async fn a_receipt_without_a_content_digest_compares_the_stored_documents() {
    let f = fixture().await;
    let relay = f.key("relay", true).await;
    let first = ok(&f
        .deliver(&relay, None, with_files("ana@example.com", &["one"]))
        .await);
    f.scalar(
        "WITH old AS (UPDATE inbound_email_receipts SET content_digest = NULL RETURNING 1)
         SELECT count(*) FROM old",
    )
    .await;

    let other = || with_files("ana@example.com", &["two"]);
    let collision = f.deliver(&relay, None, other()).await;
    assert_eq!(collision.status, 409, "{}", collision.text);
    reject(&f, &first, 0).await;
    let nothing_to_compare = f.deliver(&relay, None, other()).await;
    assert_eq!(
        nothing_to_compare.status, 200,
        "{}",
        nothing_to_compare.text
    );
}

/// An object store that records what it is asked to sign.
#[derive(Debug)]
struct Signing {
    inner: LocalFsObjectStore,
    signed: Mutex<Vec<String>>,
}

impl ObjectStore for Signing {
    fn put<'a>(
        &'a self,
        key: &'a ObjectKey,
        bytes: &'a [u8],
        declared: ContentKind,
    ) -> BoxFuture<'a, Result<StoredObject, StorageError>> {
        self.inner.put(key, bytes, declared)
    }

    fn get<'a>(&'a self, key: &'a ObjectKey) -> BoxFuture<'a, Result<ObjectContent, StorageError>> {
        self.inner.get(key)
    }

    fn head<'a>(&'a self, key: &'a ObjectKey) -> BoxFuture<'a, Result<StoredObject, StorageError>> {
        self.inner.head(key)
    }

    fn signed_download_url<'a>(
        &'a self,
        key: &'a ObjectKey,
        ttl: Duration,
    ) -> BoxFuture<'a, Result<SignedUrl, StorageError>> {
        self.signed.lock().unwrap().push(key.as_str().to_owned());
        self.inner.signed_download_url(key, ttl)
    }

    fn delete_permanently<'a>(
        &'a self,
        key: &'a ObjectKey,
    ) -> BoxFuture<'a, Result<ErasureReceipt, StorageError>> {
        self.inner.delete_permanently(key)
    }

    fn check_ready(&self) -> BoxFuture<'_, Result<(), StorageError>> {
        self.inner.check_ready()
    }
}

/// The staff export and the portal export of `candidate`, whose email is `email`, as one text
/// each, and the object keys they signed. A candidate with no email has no portal session.
async fn exports(f: &Fixture, candidate: &str, email: Option<&str>) -> (Vec<String>, Vec<String>) {
    let store = Signing {
        inner: LocalFsObjectStore::new(
            f._files.path().to_path_buf(),
            b"0123456789abcdef0123456789abcdef".to_vec().into(),
            DEFAULT_MAX_OBJECT_BYTES,
            f.app.clock.clone(),
        ),
        signed: Mutex::default(),
    };
    let keys = testing::digest_keys();
    let id = CandidateId::from_uuid(candidate.parse().unwrap());
    let unit = BusinessUnitId::from_uuid(f.unit.parse().unwrap());
    let token = SessionToken::from_cookie_value(&f.owner).unwrap();
    let staff = sessions::resolve(&f.app.pool, &token, f.app.clock.now())
        .await
        .unwrap()
        .unwrap()
        .1
        .unwrap();
    let user = staff.user_id();
    let mut audiences = vec![(ExportAudience::Staff(staff), Actor::User(user))];
    if let Some(email) = email {
        let (_, token) = ats_core::testing::insert_portal_session(
            &f.app.pool,
            f.organization,
            unit,
            id,
            email,
            f.app.clock.now(),
        )
        .await;
        let principal =
            portal::sessions::authenticate(&f.app.pool, &keys, &token, f.app.clock.as_ref())
                .await
                .unwrap()
                .expect("a portal session");
        audiences.push((ExportAudience::Candidate(principal), Actor::Candidate(id)));
    }
    let mut texts = Vec::new();
    for (audience, actor) in audiences {
        let mut tx = testing::tenant_tx(&f.app.pool, f.organization).await;
        let exported = testing::export_document(
            &mut tx,
            &CandidateRef {
                business_unit_id: unit,
                candidate_id: id,
                at: f.app.clock.now(),
            },
            &export::Caller {
                audience: &audience,
                actor,
                trace_id: None,
            },
            export::ExportFor::NewRequest,
            &registry::ExportContext {
                screening_hash_key: None,
                white_label_rpo: false,
                keys: &keys,
                store: Some(&store),
                clock: f.app.clock.as_ref(),
                share_grant: None,
            },
        )
        .await
        .expect("export");
        tx.commit().await.unwrap();
        texts.push(exported.to_string());
    }
    (texts, store.signed.into_inner().unwrap())
}

/// What could name the document: its ID, its object key, as a signed link carries the key, and
/// its file name. A listed document shows the first and the link.
async fn traces(f: &Fixture, document: &str) -> [String; 4] {
    let mut tx = f.app.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    let key: String =
        sqlx::query_scalar("SELECT object_key FROM candidate_documents WHERE id::text = $1")
            .bind(document)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    let linked = URL_SAFE_NO_PAD.encode(&key);
    [document.to_owned(), linked, key, "cv.pdf".to_owned()]
}

async fn assert_withheld(f: &Fixture, candidate: &str, email: Option<&str>, traces: &[String; 4]) {
    let (texts, signed) = exports(f, candidate, email).await;
    for text in &texts {
        for trace in traces {
            assert!(!text.contains(trace.as_str()), "{trace} in {text}");
        }
    }
    assert_eq!(signed, Vec::<String>::new());
}

async fn assert_listed(f: &Fixture, candidate: &str, email: &str, traces: &[String; 4]) {
    let (texts, signed) = exports(f, candidate, Some(email)).await;
    assert_eq!(texts.len(), 2);
    for text in &texts {
        for trace in &traces[..2] {
            assert!(text.contains(trace.as_str()), "{trace} not in {text}");
        }
    }
    assert_eq!(signed, [traces[2].clone(), traces[2].clone()]);
}

#[tokio::test]
async fn neither_export_names_a_document_under_a_previous_address() {
    let f = fixture().await;
    let relay = f.key("relay", true).await;
    let received = ok(&f
        .deliver(&relay, None, verified("ana@example.com", "1@x"))
        .await);
    let candidate = received["candidate_id"].as_str().unwrap();
    let traces = traces(&f, received["document_ids"][0].as_str().unwrap()).await;
    let base = format!("{}/candidates/{candidate}", f.unit_path());
    let set = |email: Value| json!({ "email": email });
    assert_listed(&f, candidate, "ana@example.com", &traces).await;

    let corrected = Some(set("ana@new.example.org".into()));
    ok(&call(&f.router, "PATCH", &base, &f.owner, corrected).await);
    assert_withheld(&f, candidate, Some("ana@new.example.org"), &traces).await;

    let cleared = json!({ "email": null, "phone": "+5511987654321" });
    ok(&call(&f.router, "PATCH", &base, &f.owner, Some(cleared)).await);
    assert_withheld(&f, candidate, None, &traces).await;

    let restored = Some(set("ana@example.com".into()));
    ok(&call(&f.router, "PATCH", &base, &f.owner, restored).await);
    assert_listed(&f, candidate, "ana@example.com", &traces).await;
}

#[tokio::test]
async fn a_candidate_from_a_phone_submission_exports_no_mailed_document() {
    let f = fixture().await;
    let relay = f.key("relay", true).await;
    let received = ok(&f
        .deliver(&relay, None, verified("ana@example.com", "1@x"))
        .await);
    let traces = traces(&f, received["document_ids"][0].as_str().unwrap()).await;
    let create = json!({ "full_name": "Bia", "phone": "+5511987654321", "country_code": "BR" });
    let uri = format!("{}/candidates", f.unit_path());
    let phone = ok(&call(&f.router, "POST", &uri, &f.owner, Some(create)).await);
    let phone = phone["id"].as_str().unwrap();
    // No message reaches a candidate without an email, so the rows are moved to this one.
    for table in ["candidate_documents", "inbound_email_receipts"] {
        f.scalar(&format!(
            "WITH moved AS (UPDATE {table} SET candidate_id = '{phone}' RETURNING 1)
             SELECT count(*) FROM moved"
        ))
        .await;
    }
    assert_withheld(&f, phone, None, &traces).await;
}

/// Holds the lock `hold` takes, starts `first`, then `second` behind it, and releases.
async fn in_order<A, B>(
    f: &Fixture,
    hold: &str,
    first: impl Future<Output = A>,
    second: impl Future<Output = B>,
) -> (A, B) {
    let mut holder = testing::tenant_tx(&f.app.pool, f.organization).await;
    testing::execute_plain(&mut holder, hold).await;
    let holder_pid = testing::backend_pid(&mut holder).await;
    tokio::pin!(first);
    tokio::select! {
        _ = &mut first => panic!("the first request did not wait"),
        () = testing::until_someone_waits_on(&f.app.pool, holder_pid) => {}
    }
    let first_pid: i32 = sqlx::query_scalar(
        "SELECT pid FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid)) LIMIT 1",
    )
    .bind(holder_pid)
    .fetch_one(&f.app.pool)
    .await
    .unwrap();
    tokio::pin!(second);
    tokio::select! {
        _ = &mut second => panic!("the second request did not wait"),
        () = testing::until_someone_waits_on(&f.app.pool, first_pid) => {}
    }
    holder.commit().await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(first, second)
    })
    .await
    .expect("both finish once the lock is released")
}

/// Holds a delivery inside its transaction, after it was admitted.
const HOLD_DELIVERY: &str = "LOCK TABLE inbound_email_receipts IN SHARE MODE";

#[tokio::test]
async fn a_revocation_and_a_delivery_take_turns() {
    for revocation_first in [true, false] {
        let f = fixture().await;
        let created = ok(&f.new_key("relay", true).await);
        let relay = created["key"].as_str().unwrap();
        let uri = format!(
            "/v1/api-keys/{}",
            created["api_key"]["id"].as_str().unwrap()
        );
        let revoke = call(&f.router, "DELETE", &uri, &f.owner, None);
        let delivery = f.deliver(relay, None, verified("ana@example.com", "1@x"));
        if revocation_first {
            let hold = "SELECT 1 FROM api_keys WHERE inbound_email_relay FOR SHARE";
            let (revoked, delivered) = in_order(&f, hold, revoke, delivery).await;
            assert!(revoked.status.is_success(), "{}", revoked.text);
            assert_eq!(delivered.status, 401, "{}", delivered.text);
            f.nothing_stored().await;
        } else {
            let (delivered, revoked) = in_order(&f, HOLD_DELIVERY, delivery, revoke).await;
            assert_eq!(delivered.status, 201, "{}", delivered.text);
            assert!(revoked.status.is_success(), "{}", revoked.text);
        }
    }
}

#[tokio::test]
async fn an_archival_and_a_delivery_take_turns() {
    for archival_first in [true, false] {
        let f = fixture().await;
        testing::create_business_unit(&f.app.pool, f.organization, "second").await;
        let relay = f.key("relay", true).await;
        let uri = format!("{}/archive", f.unit_path());
        let archive = call(&f.router, "POST", &uri, &f.owner, None);
        let delivery = f.deliver(&relay, None, verified("ana@example.com", "1@x"));
        if archival_first {
            let hold = "SELECT 1 FROM business_units FOR SHARE";
            let (archived, delivered) = in_order(&f, hold, archive, delivery).await;
            assert_eq!(archived.status, 200, "{}", archived.text);
            assert_eq!(delivered.status, 404, "{}", delivered.text);
            f.nothing_stored().await;
        } else {
            let (delivered, archived) = in_order(&f, HOLD_DELIVERY, delivery, archive).await;
            assert_eq!(delivered.status, 201, "{}", delivered.text);
            assert_eq!(archived.status, 200, "{}", archived.text);
        }
    }
}

#[tokio::test]
async fn a_repeat_after_a_revocation_or_an_archival_that_won_is_told_nothing() {
    for (hold, status) in [
        (
            "SELECT 1 FROM api_keys WHERE inbound_email_relay FOR SHARE",
            401,
        ),
        ("SELECT 1 FROM business_units FOR SHARE", 404),
    ] {
        let f = fixture().await;
        testing::create_business_unit(&f.app.pool, f.organization, "second").await;
        let created = ok(&f.new_key("relay", true).await);
        let relay = created["key"].as_str().unwrap();
        let received = ok(&f
            .deliver(relay, None, verified("ana@example.com", "1@x"))
            .await);
        let (method, uri) = if status == 401 {
            let id = created["api_key"]["id"].as_str().unwrap();
            ("DELETE", format!("/v1/api-keys/{id}"))
        } else {
            ("POST", format!("{}/archive", f.unit_path()))
        };
        let (won, repeated) = in_order(
            &f,
            hold,
            call(&f.router, method, &uri, &f.owner, None),
            f.deliver(relay, None, verified("ana@example.com", "1@x")),
        )
        .await;
        assert!(won.status.is_success(), "{}", won.text);
        assert_eq!(repeated.status, status, "{}", repeated.text);
        for detail in [&received["candidate_id"], &received["document_ids"][0]] {
            assert!(
                !repeated.text.contains(detail.as_str().unwrap()),
                "{}",
                repeated.text
            );
        }
    }
}

/// The backend that waits for a lock `holder` holds or is queued for.
async fn waiter_on(f: &Fixture, holder: i32) -> i32 {
    sqlx::query_scalar(
        "SELECT pid FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid)) LIMIT 1",
    )
    .bind(holder)
    .fetch_one(&f.app.pool)
    .await
    .unwrap()
}

/// A delivery for a new candidate reads the unit before the job, so that it closes no cycle
/// with a retention change, a scoring commit and a job close (ADR 0008 §3).
#[tokio::test]
async fn a_delivery_a_retention_change_a_scoring_commit_and_a_close_all_finish() {
    let f = fixture().await;
    // A person posts: the relay key's deliveries also take the organization row, which a unit
    // change holds, so they never meet one.
    let post = |job, body| f.post_to(&f.unit, Who::Session(&f.owner), job, body);
    ok(&post(None, verified("bea@example.com", "1@x")).await);
    let job = JobId::from_uuid(f.job.parse().unwrap());
    let close_uri = format!("{}/jobs/{}/close", f.unit_path(), f.job);
    let unit_uri = f.unit_path();

    // A scoring commit holds its candidate and has yet to ask for the job gate.
    let mut scoring = testing::tenant_tx(&f.app.pool, f.organization).await;
    testing::execute_plain(&mut scoring, "SELECT 1 FROM candidates FOR SHARE").await;
    let scoring_pid = testing::backend_pid(&mut scoring).await;

    let retention = call(
        &f.router,
        "PATCH",
        &unit_uri,
        &f.owner,
        Some(json!({ "retention_days": 800 })),
    );
    tokio::pin!(retention);
    tokio::select! {
        r = &mut retention => panic!("the retention change did not wait: {} {}", r.status, r.text),
        () = testing::until_someone_waits_on(&f.app.pool, scoring_pid) => {}
    }
    let retention_pid = waiter_on(&f, scoring_pid).await;

    let delivery = post(Some(f.job.as_str()), verified("ana@example.com", "2@x"));
    tokio::pin!(delivery);
    tokio::select! {
        _ = &mut delivery => panic!("the delivery did not wait"),
        () = testing::until_someone_waits_on(&f.app.pool, retention_pid) => {}
    }
    let delivery_pid = waiter_on(&f, retention_pid).await;

    // The close either finishes or queues behind the delivery's job lock.
    let close = call(&f.router, "POST", &close_uri, &f.owner, None);
    tokio::pin!(close);
    let mut closed = None;
    tokio::select! {
        response = &mut close => closed = Some(response),
        () = testing::until_someone_waits_on(&f.app.pool, delivery_pid) => {}
    }

    let commit = async {
        jobs_testing::share_job_gate_in(&mut scoring, job).await;
        scoring.commit().await.unwrap();
    };
    let close = async {
        match closed {
            Some(response) => response,
            None => close.await,
        }
    };
    let (retention, delivery, close, ()) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(retention, delivery, close, commit)
    })
    .await
    .expect("all four finish");
    assert_eq!(retention.status, 200, "{}", retention.text);
    assert_eq!(close.status, 200, "{}", close.text);
    assert_eq!(delivery.status, 409, "{}", delivery.text);
    assert_eq!(f.count("candidates").await, 1);
}

#[tokio::test]
async fn an_inbound_email_takes_its_turn_behind_public_applications() {
    let mut admission = None;
    let f = fixture_built(ats_core::extensions::Extensions::community(), |state| {
        admission = Some(state.upload_admission());
        state.with_inbound_email(InboundEmailSettings {
            authserv_id: Some(AUTHSERV.into()),
            new_candidates_per_hour: 100,
        })
    })
    .await;
    let relay = f.key("relay", true).await;
    let uri = format!("{}/inbound-email?job_id={}", f.unit_path(), f.job);
    let request = || {
        let builder = Request::builder()
            .method("POST")
            .uri(&uri)
            .header("content-type", "message/rfc822")
            .header("authorization", format!("Bearer {relay}"));
        let body = Body::from(verified("ana@example.com", "1@x"));
        from_peer(builder.body(body).unwrap(), PEER)
    };

    staff_admission::assert_takes_its_turn(&f, &admission.unwrap(), request, 201).await;
}
