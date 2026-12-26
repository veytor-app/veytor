//! Resume matching spec §9 S3 item 4: a resume whose `ToUnicode` map disagrees with its glyphs
//! is scored byte for byte as its visible twin.

use std::sync::Arc;
use std::time::Duration;

use ats_core::ai::{
    EndpointSource, FakeProvider, GatewaySettings, InMemoryUsageStore, LlmGateway, ManualClock,
    ProviderConfig, ProviderKind, StaticCredentialResolver,
};
use ats_core::auth::OrgRole;
use ats_core::country_packs::Purpose;
use ats_core::db;
use ats_core::fit::job::FitJobs;
use ats_core::ids::OrganizationId;
use ats_core::privacy::consents::ConsentAction;
use ats_core::queue::EvaluateFitInput;
use ats_core::secret::Secret;
use ats_core::testing::ai_feature::append_consent;
use ats_core::testing::pipeline::insert_application;
use ats_core::testing::resumes::RecordingResumeQueue;
use ats_core::testing::{self, TestDatabase};
use ats_workers::extraction::pdf;
use jiff::Timestamp;
use lopdf::{Document, Object, Stream, dictionary};
use serde_json::json;
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

/// One page with `content`. `/F1` is Helvetica; `/Lying` is Helvetica whose map reads `Cold` as
/// `Rust`.
fn resume(content: &str) -> Vec<u8> {
    let mut document = Document::with_version("1.7");
    let pages = document.new_object_id();
    let helvetica = dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    };
    let honest = document.add_object(helvetica.clone());
    let map = document.add_object(Stream::new(
        dictionary! {},
        b"4 beginbfchar <43> <0052> <6F> <0075> <6C> <0073> <64> <0074> endbfchar".to_vec(),
    ));
    let mut lying = helvetica;
    lying.set("ToUnicode", map);
    let lying = document.add_object(lying);
    let content = document.add_object(Stream::new(dictionary! {}, content.as_bytes().to_vec()));
    let page = document.add_object(dictionary! {
        "Type" => "Page", "Parent" => pages, "Contents" => content,
    });
    document.objects.insert(
        pages,
        dictionary! {
            "Type" => "Pages", "Kids" => vec![Object::from(page)], "Count" => 1,
            "Resources" => dictionary! {
                "Font" => dictionary! { "F1" => honest, "Lying" => lying },
            },
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        }
        .into(),
    );
    let catalog = document.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
    document.trailer.set("Root", catalog);
    let mut bytes = Vec::new();
    document.save_to(&mut bytes).unwrap();
    bytes
}

/// A transaction scoped to one organization.
async fn scoped(pool: &PgPool, org: OrganizationId) -> Transaction<'_, Postgres> {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(org.as_uuid().to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    tx
}

#[tokio::test]
async fn a_resume_with_a_lying_text_map_is_scored_as_its_visible_twin() {
    // The job asks for Rust: a reader that believes the map finds it where the page shows Cold.
    let page = |font| {
        format!("BT /F1 12 Tf 72 700 Td (Go) Tj ET\nBT /{font} 12 Tf 72 600 Td (Cold) Tj ET")
    };
    let (lying, visible) = (page("Lying"), page("F1"));
    let database = TestDatabase::create().await;
    let pool = db::connect(&database.settings()).await.expect("connect");
    db::migrate(&pool).await.expect("migrate");
    let now: Timestamp = "2026-12-07T09:00:00Z".parse().unwrap();
    let (org, unit) = testing::create_organization(&pool, "acme").await;
    let owner = testing::insert_user(&pool, org, "owner@acme.test", OrgRole::Owner, None).await;
    let first =
        testing::insert_candidate(&pool, org, unit, owner, "Ana", "ana@acme.test", now).await;
    let second =
        testing::insert_candidate(&pool, org, unit, owner, "Bea", "bea@acme.test", now).await;
    let application = insert_application(&pool, org, unit, first, owner, now).await;
    let job = application.job_id;

    let mut tx = scoped(&pool, org).await;
    sqlx::query(
        "UPDATE jobs SET status = 'open', opened_at = now(), requirements_json =
             jsonb_set(requirements_json, '{criteria}', $2) WHERE id = $1",
    )
    .bind(job)
    .bind(json!([{ "id": Uuid::from_u128(1), "name": "Rust", "weight": 100 }]))
    .execute(&mut *tx)
    .await
    .unwrap();
    let other: Uuid = sqlx::query_scalar(
        "INSERT INTO applications
         SELECT (jsonb_populate_record(a,
             jsonb_build_object('id', gen_random_uuid(), 'candidate_id', $2::uuid))).*
         FROM applications a WHERE a.id = $1
         RETURNING id",
    )
    .bind(application.application_id)
    .bind(second.as_uuid())
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let clock = Arc::new(ManualClock::new(now).holding(Duration::from_secs(60)));
    let resolver = StaticCredentialResolver::new(ProviderConfig {
        provider: ProviderKind::Fake,
        base_url: None,
        endpoint_source: EndpointSource::Operator,
        model: "fake-model".to_owned(),
        api_key: Secret::default(),
        embedding_model: Some("fake-embed".to_owned()),
        account_generation: None,
    });
    let jobs = FitJobs {
        pool: pool.clone(),
        keys: testing::digest_keys(),
        gateway: LlmGateway::new(
            GatewaySettings::default(),
            Arc::new(resolver),
            Arc::new(InMemoryUsageStore::new()),
            clock.clone(),
        )
        .with_provider(Arc::new(FakeProvider::new()))
        .with_authorization_pool(pool.clone()),
        queue: Arc::new(RecordingResumeQueue::default()),
        clock,
        lock_timeout: Duration::from_secs(10),
    };

    let mut scores = Vec::new();
    for (candidate, application, content) in [
        (first, application.application_id, &lying),
        (second, other, &visible),
    ] {
        let grant = append_consent(
            &pool,
            org,
            unit,
            candidate,
            Purpose::AiScoring,
            ConsentAction::Granted,
            1,
            None,
            now,
        )
        .await
        .id
        .as_uuid();
        let text = pdf::extract(&resume(content)).unwrap().source_text;
        // Every line that was read is a skill, so a line read wrongly would change the score.
        let skills: Vec<_> = text
            .lines()
            .map(|name| json!({ "name": name, "windows": [{ "start": "2020-01" }] }))
            .collect();
        let profile = json!({ "version": 1, "positions": [], "skills": skills, "languages": [] });
        let document = Uuid::new_v4();
        let mut tx = scoped(&pool, org).await;
        sqlx::query(
            "INSERT INTO candidate_documents (id, organization_id, business_unit_id,
                 candidate_id, application_id, kind, object_key, content_kind, size_bytes,
                 sha256, created_at, channel)
             VALUES ($1, $2, $3, $4, $5, 'resume', 'key/' || $1, 'pdf', 10, repeat('a', 64),
                 now(), 'staff_upload')",
        )
        .bind(document)
        .bind(org.as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(application)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO resume_parses (id, organization_id, business_unit_id, candidate_id,
                 document_id, status, extractor, parser_version, source_text,
                 source_text_sha256, parsed_profile_json, consent_grant_id, received_on,
                 created_at, completed_at)
             VALUES (gen_random_uuid(), $1, $2, $3, $4, 'succeeded', 'pdf_text', 'rp1', $5,
                 sha256(convert_to($5, 'UTF8')), $6, $7, '2026-12-01', now(), now())",
        )
        .bind(org.as_uuid())
        .bind(unit.as_uuid())
        .bind(candidate.as_uuid())
        .bind(document)
        .bind(&text)
        .bind(&profile)
        .bind(grant)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();

        jobs.evaluate(EvaluateFitInput {
            organization_id: org.as_uuid(),
            business_unit_id: unit.as_uuid(),
            application_id: application,
            in_bulk: false,
        })
        .await
        .expect("the job");
        let mut tx = scoped(&pool, org).await;
        let score: String = sqlx::query_scalar(
            "SELECT concat_ws('|', overall_skill_sim, recent_skill_sim, seniority_fit, fit_raw,
                 score_halves, score_100, tier, criteria_details::text)
             FROM application_fit_evaluations WHERE application_id = $1",
        )
        .bind(application)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        scores.push((text, score));
    }
    let [(lying_text, lying_score), (visible_text, visible_score)] = &scores[..] else {
        panic!("two scores");
    };
    // What the map disagrees about is removed (§6.2), and nothing is read in its place.
    assert_eq!(visible_text.lines().collect::<Vec<_>>(), ["Go", "Cold"]);
    assert_eq!(lying_text.trim_end(), "Go");
    assert_eq!(lying_score, visible_score);
}
