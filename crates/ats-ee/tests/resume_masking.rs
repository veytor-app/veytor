//! Resume matching spec §§7.1 and 7.12 in the Enterprise build: a `client_reviewer` of an
//! external-client unit reads no resume text, excerpt or profile, gets no file name, is told it
//! cannot download any document, and cannot.
#![cfg(feature = "enterprise")]

mod common;

use ats_core::ai::Clock;
use ats_core::auth::OrgRole;
use ats_core::auth::permissions::BusinessUnitRole;
use ats_core::testing;
use serde_json::{Value, json};
use uuid::Uuid;

use common::EnterpriseApp;

#[tokio::test]
async fn a_client_reviewer_reads_nothing_from_a_resume() {
    let app = EnterpriseApp::new().await;
    testing::set_business_unit_state(&app.pool, app.unit, false, true).await;
    let (reviewer, session) = app.user("reviewer@example.com", OrgRole::Member).await;
    testing::insert_membership(
        &app.pool,
        app.organization,
        reviewer,
        app.unit,
        BusinessUnitRole::ClientReviewer,
    )
    .await;
    let candidate = testing::insert_candidate(
        &app.pool,
        app.organization,
        app.unit,
        app.owner,
        "Casey Resume",
        "casey@example.com",
        app.clock.now(),
    )
    .await;
    let (named, unnamed, parse) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let (organization, unit) = (app.organization, app.unit);
    let mut tx = app.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
        .execute(&mut *tx)
        .await
        .unwrap();
    for (document, file_name) in [(named, "'casey.pdf'"), (unnamed, "NULL")] {
        let sql = format!(
            "INSERT INTO candidate_documents (id, organization_id, business_unit_id,
                 candidate_id, kind, object_key, content_kind, size_bytes, sha256, file_name,
                 channel, created_at)
             VALUES ('{document}', '{organization}', '{unit}', '{candidate}', 'resume', 'k',
                 'pdf', 1, repeat('a', 64), {file_name}, 'staff_upload', now())"
        );
        sqlx::query(&sql).execute(&mut *tx).await.unwrap();
    }
    let sql = format!(
        "INSERT INTO resume_parses (id, organization_id, business_unit_id, candidate_id,
             document_id, status, extractor, parser_version, source_text, source_text_sha256,
             authenticity_warnings, received_on, created_at)
         VALUES ('{parse}', '{organization}', '{unit}', '{candidate}', '{named}',
             'awaiting_consent', 'pdf_text', 'rp1', 'SECRET-text',
             sha256(convert_to('SECRET-text', 'UTF8')),
             '[{{\"code\":\"prompt_injection\",\"page\":1,\"excerpt\":\"SECRET-excerpt\"}}]',
             '2026-01-01', now())"
    );
    sqlx::query(&sql).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    let root = format!("/v1/business-units/{unit}/candidates/{candidate}");
    let get = async |path: String, session: &str| {
        let response = app.send("GET", &path, Some(session), Value::Null).await;
        assert_eq!(response.status, 200, "{}", response.text);
        response
    };

    let seen = get(format!("{root}/resume-parses/{parse}"), &app.owner_session).await;
    assert_eq!(seen.json["source_text"], "SECRET-text");
    let masked = get(format!("{root}/resume-parses/{parse}"), &session).await;
    assert!(!masked.text.contains("SECRET"), "{}", masked.text);
    assert_eq!(
        masked.json["masked_fields"],
        json!(["source_text", "authenticity.warnings.excerpt"])
    );
    let documents = get(format!("{root}/documents"), &session).await;
    for item in documents.json["items"].as_array().unwrap() {
        assert_eq!(item["file_name"], Value::Null, "{item}");
        assert_eq!(item["can_download"], false, "{item}");
    }
    for document in [named, unnamed] {
        let download = app
            .send(
                "POST",
                &format!("{root}/documents/{document}/download"),
                Some(&session),
                Value::Null,
            )
            .await;
        assert_eq!(download.status, 403, "{}", download.text);
    }
}
