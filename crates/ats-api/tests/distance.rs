//! Postal codes of candidates and jobs, and the distance on an application (resume matching spec
//! §§5.2, 6.5, 7.3, and 9 S2 item 4).

mod common;

use std::sync::Arc;

use ats_core::ai::Clock;
use ats_core::candidates::identity::ProofKind;
use ats_core::country_packs::{CountryCode, Purpose};
use ats_core::extensions::pii::{FieldView, PiiField, PiiMasker, Viewer};
use ats_core::ids::{BusinessUnitId, CandidateId};
use ats_core::privacy::consents::ConsentAction;
use ats_core::privacy::notice_minimums::install_notice_minimums;
use ats_core::testing::{self, ai_feature::append_consent};
use serde_json::{Value, json};
use uuid::Uuid;

use common::team::{Org, org};
use common::{AuthApp, call};

/// Sends a request as the owner and returns the body of the expected status.
async fn send(
    app: &AuthApp,
    org: &Org,
    method: &str,
    path: &str,
    body: Option<Value>,
    status: u16,
) -> Value {
    let uri = format!("/v1/business-units/{}{path}", org.unit);
    let response = call(&app.router, method, &uri, &org.owner_token, body).await;
    assert_eq!(
        response.status, status,
        "{method} {path}: {}",
        response.text
    );
    response.json()
}

struct Applied {
    candidate: String,
    application: String,
}

/// An application of a new candidate to a new open job, both without a postal code unless given.
async fn applied(app: &AuthApp, org: &Org, job: Value, candidate: Value) -> Applied {
    let candidate = send(app, org, "POST", "/candidates", Some(candidate), 201).await;
    let candidate = candidate["id"].as_str().unwrap().to_owned();
    let job = send(app, org, "POST", "/jobs", Some(job), 201).await;
    let job = job["id"].as_str().unwrap().to_owned();
    ats_core::jobs::testing::set_job_status(
        &app.pool,
        ats_core::ids::JobId::from_uuid(job.parse().unwrap()),
        ats_core::jobs::JobStatus::Open,
        app.clock.now(),
    )
    .await;
    let created = send(
        app,
        org,
        "POST",
        &format!("/jobs/{job}/applications"),
        Some(json!({ "candidate_id": candidate })),
        201,
    )
    .await;
    Applied {
        candidate,
        application: created["id"].as_str().unwrap().to_owned(),
    }
}

async fn distance_of(app: &AuthApp, org: &Org, applied: &Applied) -> Value {
    let path = format!("/applications/{}", applied.application);
    let body = send(app, org, "GET", &path, None, 200).await;
    assert_eq!(body["masked_fields"], json!([]));
    body["distance"].clone()
}

fn new_york_job() -> Value {
    json!({ "title": "Engineer", "location_country_code": "US", "location_postal_code": "10001" })
}

fn us_candidate(postal_code: Option<&str>) -> Value {
    json!({
        "full_name": "Ana Souza", "email": "ana@example.com", "country_code": "US",
        "postal_code": postal_code,
    })
}

#[tokio::test]
async fn a_candidate_postal_code_is_normalized_kept_exported_and_erased() {
    let app = AuthApp::new().await;
    let org = org(&app, "acme").await;
    let created = send(
        &app,
        &org,
        "POST",
        "/candidates",
        Some(us_candidate(Some("94103-1234"))),
        201,
    )
    .await;
    assert_eq!(created["postal_code"], "94103");
    let path = format!("/candidates/{}", created["id"].as_str().unwrap());

    let invalid = send(
        &app,
        &org,
        "PATCH",
        &path,
        Some(json!({ "postal_code": "9410" })),
        422,
    )
    .await;
    assert_eq!(invalid["errors"][0]["code"], "postal_code.invalid");

    // A change elsewhere keeps the code.
    let renamed = send(
        &app,
        &org,
        "PATCH",
        &path,
        Some(json!({ "full_name": "Ana S. Souza", "country_code": "US" })),
        200,
    )
    .await;
    assert_eq!(renamed["postal_code"], "94103");

    let exported = send(&app, &org, "POST", &format!("{path}/export"), None, 200).await;
    assert_eq!(exported["candidate"]["postal_code"], "94103");

    // The same digits name another place in another country, so the change ends the code.
    let moved = send(
        &app,
        &org,
        "PATCH",
        &path,
        Some(json!({ "country_code": "BR" })),
        200,
    )
    .await;
    assert_eq!(moved["postal_code"], Value::Null);

    let replaced = send(
        &app,
        &org,
        "PATCH",
        &path,
        Some(json!({ "postal_code": "01310100" })),
        200,
    )
    .await;
    assert_eq!(replaced["postal_code"], "01310-100");
    let cleared = send(
        &app,
        &org,
        "PATCH",
        &path,
        Some(json!({ "postal_code": null })),
        200,
    )
    .await;
    assert_eq!(cleared["postal_code"], Value::Null);

    send(
        &app,
        &org,
        "PATCH",
        &path,
        Some(json!({ "postal_code": "01310-100" })),
        200,
    )
    .await;
    send(
        &app,
        &org,
        "POST",
        &format!("{path}/erasure"),
        Some(json!({ "confirm": true })),
        200,
    )
    .await;
    let erased = send(&app, &org, "GET", &path, None, 200).await;
    assert_eq!(erased["postal_code"], Value::Null);
}

#[tokio::test]
async fn a_job_postal_code_is_read_in_the_pack_of_the_job_country() {
    let app = AuthApp::new().await;
    let org = org(&app, "acme").await;
    let job = send(&app, &org, "POST", "/jobs", Some(new_york_job()), 201).await;
    assert_eq!(job["location"]["postal_code"], "10001");
    let path = format!("/jobs/{}", job["id"].as_str().unwrap());

    let invalid = send(
        &app,
        &org,
        "PATCH",
        &path,
        Some(json!({ "location_country_code": "BR" })),
        422,
    )
    .await;
    assert_eq!(invalid["errors"][0]["code"], "postal_code.invalid");
    assert_eq!(invalid["errors"][0]["pointer"], "/location_postal_code");

    let moved = send(
        &app,
        &org,
        "PATCH",
        &path,
        Some(json!({ "location_country_code": "BR", "location_postal_code": "01310100" })),
        200,
    )
    .await;
    assert_eq!(moved["location"]["postal_code"], "01310-100");
    let cleared = send(
        &app,
        &org,
        "PATCH",
        &path,
        Some(json!({ "location_postal_code": null })),
        200,
    )
    .await;
    assert_eq!(cleared["location"]["postal_code"], Value::Null);
}

#[tokio::test]
async fn an_application_shows_the_distance_in_the_unit_of_its_business_unit() {
    let app = AuthApp::new().await;
    let org = org(&app, "acme").await;
    let applied = applied(&app, &org, new_york_job(), us_candidate(Some("94103"))).await;
    let unit_uri = format!("/v1/business-units/{}", org.unit);

    for (unit, kilometres) in [("km", 1.0), ("mi", 1.609_344)] {
        let changed = call(
            &app.router,
            "PATCH",
            &unit_uri,
            &org.owner_token,
            Some(json!({ "distance_unit": unit })),
        )
        .await;
        assert_eq!(changed.status, 200, "{}", changed.text);
        let distance = distance_of(&app, &org, &applied).await;
        assert_eq!(distance["unit"], unit);
        assert_eq!(distance["source"], "candidate");
        let value = distance["value"].as_f64().unwrap();
        assert!(
            (4100.0..4150.0).contains(&(value * kilometres)),
            "{value} {unit}"
        );
        assert_eq!((value * 10.0).round() / 10.0, value, "one decimal");
    }
}

#[tokio::test]
async fn a_remote_job_and_an_unknown_code_have_no_distance() {
    let app = AuthApp::new().await;
    let org = org(&app, "acme").await;
    let mut remote = new_york_job();
    remote["workplace_type"] = json!("remote");
    let remote = applied(&app, &org, remote, us_candidate(Some("94103"))).await;
    assert_eq!(distance_of(&app, &org, &remote).await, Value::Null);

    let mut unknown = us_candidate(Some("99999"));
    unknown["email"] = json!("bo@example.com");
    let unknown = applied(&app, &org, new_york_job(), unknown).await;
    assert_eq!(distance_of(&app, &org, &unknown).await, Value::Null);
}

/// A resume of the application and its succeeded parse, stored under `grant`, saying the
/// candidate lives at US 60601.
async fn parsed_resume(
    app: &AuthApp,
    org: &Org,
    applied: &Applied,
    grant: Uuid,
    sender_key_digest: Option<Vec<u8>>,
) {
    let document = Uuid::new_v4();
    // The tables force row-level security: the rows are written as this tenant.
    let mut tx = app.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(org.id.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    let channel = if sender_key_digest.is_some() {
        "inbound_email"
    } else {
        "staff_upload"
    };
    sqlx::query(
        "INSERT INTO candidate_documents (id, organization_id, business_unit_id, candidate_id,
             application_id, kind, object_key, content_kind, size_bytes, sha256, created_at,
             channel, sender_key_digest)
         VALUES ($1, $2, $3, $4::uuid, $5::uuid, 'resume', 'key/' || $1, 'pdf', 10,
             repeat('a', 64), now(), $6, $7)",
    )
    .bind(document)
    .bind(org.id.as_uuid())
    .bind(org.unit.as_uuid())
    .bind(&applied.candidate)
    .bind(&applied.application)
    .bind(channel)
    .bind(sender_key_digest)
    .execute(&mut *tx)
    .await
    .unwrap();
    let profile = json!({
        "version": 1,
        "location": { "country_code": "US", "postal_code": "60601", "city": null },
        "positions": [], "skills": [], "languages": [],
    });
    sqlx::query(
        "INSERT INTO resume_parses (id, organization_id, business_unit_id, candidate_id,
             document_id, status, extractor, parser_version, source_text, source_text_sha256,
             parsed_profile_json, consent_grant_id, received_on, created_at, completed_at)
         VALUES (gen_random_uuid(), $1, $2, $3::uuid, $4, 'succeeded', 'pdf_text', 'rp1', 'text',
             sha256('text'), $5::jsonb, $6, current_date, now(), now())",
    )
    .bind(org.id.as_uuid())
    .bind(org.unit.as_uuid())
    .bind(&applied.candidate)
    .bind(document)
    .bind(profile.to_string())
    .bind(grant)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
}

async fn consent(app: &AuthApp, org: &Org, applied: &Applied, action: ConsentAction) -> Uuid {
    app.clock.advance(std::time::Duration::from_secs(1));
    append_consent(
        &app.pool,
        org.id,
        org.unit,
        CandidateId::from_uuid(applied.candidate.parse().unwrap()),
        Purpose::AiScoring,
        action,
        1,
        None,
        app.clock.now(),
    )
    .await
    .id
    .as_uuid()
}

#[tokio::test]
async fn the_resume_code_counts_only_under_the_grant_it_was_stored_under() {
    let app = AuthApp::new().await;
    let org = org(&app, "acme").await;
    let applied = applied(&app, &org, new_york_job(), us_candidate(None)).await;
    let grant = consent(&app, &org, &applied, ConsentAction::Granted).await;
    parsed_resume(&app, &org, &applied, grant, None).await;

    let distance = distance_of(&app, &org, &applied).await;
    assert_eq!(distance["source"], "resume");
    assert!(distance["value"].as_f64().unwrap() > 0.0);
    // A parse never writes the candidate's own code.
    let path = format!("/candidates/{}", applied.candidate);
    let candidate = send(&app, &org, "GET", &path, None, 200).await;
    assert_eq!(candidate["postal_code"], Value::Null);

    // The code staff entered wins over the resume.
    for (code, source) in [(json!("94103"), "candidate"), (Value::Null, "resume")] {
        send(
            &app,
            &org,
            "PATCH",
            &path,
            Some(json!({ "postal_code": code })),
            200,
        )
        .await;
        assert_eq!(distance_of(&app, &org, &applied).await["source"], source);
    }

    consent(&app, &org, &applied, ConsentAction::Withdrawn).await;
    assert_eq!(distance_of(&app, &org, &applied).await, Value::Null);
    consent(&app, &org, &applied, ConsentAction::Granted).await;
    assert_eq!(distance_of(&app, &org, &applied).await, Value::Null);
}

// A process whose Country Pack is older than the stored minimum, as in a rolling upgrade.
#[tokio::test]
async fn a_grant_below_the_stored_notice_minimum_gives_no_distance_from_the_resume() {
    let app = AuthApp::new().await;
    let org = org(&app, "acme").await;
    let applied = applied(&app, &org, new_york_job(), us_candidate(None)).await;
    let grant = consent(&app, &org, &applied, ConsentAction::Granted).await;
    parsed_resume(&app, &org, &applied, grant, None).await;
    assert_eq!(distance_of(&app, &org, &applied).await["source"], "resume");

    // The minimum is the one of the unit's country, whatever the job's.
    let minimums =
        ["BR", "DE", "US"].map(|code| (CountryCode::parse(code).unwrap(), Purpose::AiScoring, 2));
    install_notice_minimums(&app.pool, &minimums).await.unwrap();
    assert_eq!(distance_of(&app, &org, &applied).await, Value::Null);
}

#[tokio::test]
async fn a_resume_under_a_previous_address_gives_no_distance() {
    let app = AuthApp::new().await;
    let org = org(&app, "acme").await;
    let applied = applied(&app, &org, new_york_job(), us_candidate(None)).await;
    let grant = consent(&app, &org, &applied, ConsentAction::Granted).await;
    let sent_from = testing::digest_keys()
        .proof_key_digest(org.id, ProofKind::Email, "ana@example.com")
        .as_bytes()
        .to_vec();
    parsed_resume(&app, &org, &applied, grant, Some(sent_from)).await;
    assert_eq!(distance_of(&app, &org, &applied).await["source"], "resume");

    let path = format!("/candidates/{}", applied.candidate);
    for (email, expected) in [("new@example.com", false), ("ana@example.com", true)] {
        send(
            &app,
            &org,
            "PATCH",
            &path,
            Some(json!({ "email": email })),
            200,
        )
        .await;
        let distance = distance_of(&app, &org, &applied).await;
        assert_eq!(!distance.is_null(), expected, "{email}");
    }
}

/// Runs one statement as the organization: the tables force row-level security.
async fn as_tenant(app: &AuthApp, org: &Org, sql: &str) {
    let mut tx = app.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(org.id.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    let done = sqlx::query(sql).execute(&mut *tx).await.unwrap();
    assert_eq!(done.rows_affected(), 1, "{sql}");
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn only_an_accepted_and_confirmed_document_of_the_application_gives_a_distance() {
    let app = AuthApp::new().await;
    let org = org(&app, "acme").await;
    let applied = applied(&app, &org, new_york_job(), us_candidate(None)).await;
    let grant = consent(&app, &org, &applied, ConsentAction::Granted).await;
    parsed_resume(&app, &org, &applied, grant, None).await;

    for (sql, counts) in [
        // Waiting for review.
        (
            "UPDATE candidate_documents SET review_status = 'pending_review'",
            false,
        ),
        (
            "UPDATE candidate_documents SET review_status = 'accepted'",
            true,
        ),
        // A Fast Apply document without a confirmed submission.
        (
            "UPDATE candidate_documents SET channel = 'fast_apply'",
            false,
        ),
        (
            "UPDATE candidate_documents SET channel = 'staff_upload'",
            true,
        ),
        // A document of the candidate counts for this application once staff select it.
        (
            "UPDATE candidate_documents SET application_id = NULL",
            false,
        ),
        (
            "UPDATE applications SET resume_document_id = (SELECT id FROM candidate_documents)",
            true,
        ),
    ] {
        as_tenant(&app, &org, sql).await;
        let distance = distance_of(&app, &org, &applied).await;
        assert_eq!(!distance.is_null(), counts, "{sql}");
    }
}

/// Hides where a person lives, and nothing else.
#[derive(Debug)]
struct HidesAddresses;

impl PiiMasker for HidesAddresses {
    fn mask(
        &self,
        _viewer: Viewer<'_>,
        _business_unit: BusinessUnitId,
        field: PiiField,
        value: &str,
    ) -> FieldView {
        match field {
            PiiField::PostalAddress => FieldView::Masked,
            _ => FieldView::Visible(value.to_owned()),
        }
    }
}

#[tokio::test]
async fn a_viewer_who_may_not_see_addresses_gets_neither_code_nor_distance() {
    let app = AuthApp::new().await;
    let org = org(&app, "acme").await;
    let applied = applied(&app, &org, new_york_job(), us_candidate(Some("94103"))).await;
    let router = app.router_with_masker(Arc::new(HidesAddresses));

    for (path, field) in [
        (format!("/candidates/{}", applied.candidate), "postal_code"),
        (format!("/applications/{}", applied.application), "distance"),
    ] {
        let uri = format!("/v1/business-units/{}{path}", org.unit);
        let response = call(&router, "GET", &uri, &org.owner_token, None).await;
        assert_eq!(response.status, 200, "{}", response.text);
        assert_eq!(response.json()[field], Value::Null);
        assert_eq!(response.json()["masked_fields"], json!([field]));
        // Quoted as a JSON value: bare digits can also occur inside a random UUID.
        assert!(!response.text.contains("\"94103\""), "{}", response.text);
    }
}
