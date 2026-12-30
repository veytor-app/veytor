use ats_api::openapi;
use serde_json::Value;

#[test]
fn outreach_contract_keeps_notice_fields_out_of_client_writes() {
    let doc: Value = serde_json::from_str(&openapi::to_json()).unwrap();
    let paths = &doc["paths"];
    let unit = "/v1/business-units/{business_unit_id}";
    for (path, method) in [
        ("/crm/import-profile", "post"),
        ("/candidates/{candidate_id}/sourcing-profile", "put"),
    ] {
        let operation = &paths[format!("{unit}{path}")][method];
        let schema = &operation["requestBody"]["content"]["application/json"]["schema"];
        let reference = schema["$ref"].as_str().expect("documented request body");
        let body = doc.pointer(&reference[1..]).unwrap();
        assert_eq!(body["additionalProperties"], false);
        let fields = body["properties"].as_object().unwrap();
        assert!(fields.contains_key("headline"));
        assert!(!fields.contains_key("lawful_basis"));
        assert!(fields.keys().all(|key| !key.starts_with("privacy_notice_")));
    }
}

mod common;

#[path = "common/fast_apply.rs"]
mod fast_apply;

use common::{AuthApp, call};
use fast_apply::open_job;
use serde_json::json;

fn fixture_value(table: &'static str, key: &str) -> &'static str {
    table
        .lines()
        .filter_map(|row| row.split_once('\t'))
        .find_map(|(id, value)| (id == key).then_some(value))
        .expect("localized fixture")
}

#[tokio::test]
async fn outreach_sms_limit_includes_long_portal_contact() {
    use ats_api::app::{AppState, AuthConfig, LayerConfig};
    let app = AuthApp::new().await;
    let slug = "a".repeat(63);
    let opened = open_job(&app, &slug).await;
    let origin = format!(
        "https://{}.{}.{}.{}.com",
        "a".repeat(60),
        "b".repeat(60),
        "c".repeat(60),
        "d".repeat(39)
    );
    assert_eq!(origin.len(), 234);
    let state = AppState::new(app.pool.clone(), ats_core::testing::digest_keys())
        .with_clock(app.clock.clone())
        .with_auth(AuthConfig {
            public_origin: Some(origin.clone()),
            ..Default::default()
        });
    let router = ats_api::app::router(state, LayerConfig::default());
    let path = format!(
        "/v1/business-units/{}/jobs/{}/outreach-sequences",
        opened.unit, opened.job
    );
    for (size, status) in [(531, 201), (532, 422), (583, 422)] {
        let body = json!({"name":"SMS","locale":"pt-BR","steps":[{"channel":"sms","wait_days":0,"body":"x".repeat(size)}]});
        let mut request = common::session_request("POST", &path, Some(&opened.owner), Some(&body));
        request
            .headers_mut()
            .insert("origin", origin.parse().unwrap());
        let response = common::send(&router, request).await;
        assert_eq!(response.status, status, "{size} {}", response.text);
        if status == 422 {
            assert_eq!(response.json()["errors"][0]["pointer"], "/steps/0/body");
        }
    }
}

#[tokio::test]
async fn outreach_never_crosses_tenants_with_a_valid_local_job_or_sequence() {
    let app = AuthApp::new().await;
    let own = open_job(&app, "own-outreach").await;
    let other = open_job(&app, "foreign-outreach").await;
    let mut ids = Vec::new();
    for opened in [&own, &other] {
        let root = format!("/v1/business-units/{}", opened.unit);
        let profile = call(&app.router, "POST", &format!("{root}/crm/import-profile"), &opened.owner,
            Some(json!({"job_id":opened.job,"full_name":"Ada Lovelace","email":"ada@example.com","headline":"Private headline"}))).await;
        assert_eq!(profile.status, 201, "{}", profile.text);
        let sequence = call(&app.router, "POST", &format!("{root}/jobs/{}/outreach-sequences", opened.job), &opened.owner,
            Some(json!({"name":"Introduction","locale":"en-US","steps":[{"channel":"email","subject":"Hello","body":"Hello {first_name}","wait_days":0}]}))).await;
        assert_eq!(sequence.status, 201, "{}", sequence.text);
        let profile = profile.json();
        ids.push((
            profile["candidate_id"].as_str().unwrap().to_owned(),
            profile["prospect"]["id"].as_str().unwrap().to_owned(),
            sequence.json()["id"].as_str().unwrap().to_owned(),
        ));
    }
    let root = format!("/v1/business-units/{}", own.unit);
    let (candidate, prospect, sequence) = &ids[1];
    let digest = ats_core::testing::TenantDigest::new(&app.pool).await;
    let before = digest.read(&app.pool).await;
    for (method, path, body) in [
        (
            "POST",
            format!("{root}/prospects/{prospect}/enrollments"),
            Some(json!({"sequence_id":sequence})),
        ),
        (
            "GET",
            format!("{root}/prospects/{prospect}/enrollment-check?sequence_id={sequence}"),
            None,
        ),
        (
            "GET",
            format!("{root}/candidates/{candidate}/outreach-enrollments"),
            None,
        ),
        (
            "POST",
            format!("{root}/jobs/{}/prospects", own.job),
            Some(json!({"candidate_id":candidate})),
        ),
        (
            "PUT",
            format!("{root}/candidates/{candidate}/sourcing-profile"),
            Some(json!({"headline":"Changed"})),
        ),
        ("POST", format!("{root}/prospects/{prospect}/dismiss"), None),
        (
            "PATCH",
            format!("{root}/outreach-sequences/{sequence}"),
            Some(json!({"name":"Changed"})),
        ),
        (
            "POST",
            format!("{root}/outreach-sequences/{}/preview", ids[0].2),
            Some(json!({"prospect_id":prospect})),
        ),
        (
            "POST",
            format!("{root}/outreach-sequences/{sequence}/preview"),
            Some(json!({"prospect_id":ids[0].1})),
        ),
    ] {
        let result = call(&app.router, method, &path, &own.owner, body).await;
        assert_eq!(result.status, 404, "{} {}", path, result.text);
        assert!(!result.text.contains("Private headline"));
    }
    assert_eq!(digest.read(&app.pool).await, before);
}

#[tokio::test]
async fn outreach_sms_limit_and_missing_fields_in_preview() {
    let app = AuthApp::new().await;
    let opened = open_job(&app, "sourcing-sms").await;
    let root = format!("/v1/business-units/{}", opened.unit);
    let path = format!("{root}/jobs/{}/outreach-sequences", opened.job);
    let limit = 1600 - 806 - (common::ORIGIN.len() - "https://ats.example.com".len());
    for (size, expected) in [(600, 201), (limit, 201), (limit + 1, 422)] {
        let response = call(&app.router, "POST", &path, &opened.owner, Some(json!({
            "name":"SMS","locale":"en-US","steps":[{"channel":"sms","wait_days":0,"body":"a".repeat(size)}]
        }))).await;
        assert_eq!(response.status, expected, "{}", response.text);
        if expected == 422 {
            assert_eq!(response.json()["errors"][0]["pointer"], "/steps/0/body");
        }
    }
    let sequence = call(&app.router, "POST", &path, &opened.owner, Some(json!({
        "name":"Missing","locale":"pt-BR","steps":[
            {"channel":"email","wait_days":0,"subject":"Hello {first_name}","body":"About {skill}"},
            {"channel":"sms","wait_days":1,"body":"Hello {first_name}"}
        ]
    }))).await;
    assert_eq!(sequence.status, 201, "{}", sequence.text);
    let id = sequence.json()["id"].as_str().unwrap().to_owned();
    let prospect = call(&app.router,"POST",&format!("{root}/crm/import-profile"),&opened.owner,
        Some(json!({"job_id":opened.job,"full_name":"Ada","email":"ada@example.com","source_label":"event"}))).await;
    assert_eq!(prospect.status, 201, "{}", prospect.text);
    let before = ats_core::testing::snapshot(&app.pool, "audit_logs").await;
    let response = call(
        &app.router,
        "POST",
        &format!("{root}/outreach-sequences/{id}/preview"),
        &opened.owner,
        Some(json!({"prospect_id":prospect.json()["prospect"]["id"]})),
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.text);
    let preview = response.json();
    let step = &preview["steps"][0];
    assert_eq!(step["subject"], "Hello Ada");
    assert!(step["body"].is_null());
    assert_eq!(step["missing_facts"], json!(["skill"]));
    assert_eq!(step["footer_included"], false);
    let sms = preview["steps"][1]["body"].as_str().unwrap();
    let footer = include_str!("../../ats-core/src/country_packs/us/outreach/footer_sms.pt-BR.txt");
    let label = fixture_value(
        include_str!("../../ats-core/src/country_packs/us/outreach/source_labels.pt-BR.tsv"),
        "event",
    );
    let source = footer
        .split("{job_title}")
        .nth(1)
        .unwrap()
        .split("{privacy_contact}")
        .next()
        .unwrap();
    assert!(sms.contains(&source.replace("{source_label}", label)));
    assert!(sms.contains(&format!("{}/privacy/sourcing-sms", common::ORIGIN)));
    assert_eq!(
        ats_core::testing::snapshot(&app.pool, "audit_logs").await,
        before
    );
}

#[tokio::test]
async fn outreach_pages_tied_prospects_and_dismisses_only_the_selected_row() {
    let app = AuthApp::new().await;
    let opened = open_job(&app, "sourcing-pagination").await;
    let root = format!("/v1/business-units/{}", opened.unit);
    let path = format!("{root}/jobs/{}/prospects", opened.job);
    for n in 0..51 {
        let candidate = ats_core::testing::insert_candidate(
            &app.pool,
            opened.organization,
            opened.unit,
            ats_core::ids::UserId::new(),
            "Ada Lovelace",
            &format!("ada{n}@example.com"),
            common::start_time(),
        )
        .await;
        let added = call(
            &app.router,
            "POST",
            &path,
            &opened.owner,
            Some(json!({"candidate_id":candidate})),
        )
        .await;
        assert_eq!(added.status, 201, "{}", added.text);
    }
    let page = call(&app.router, "GET", &path, &opened.owner, None)
        .await
        .json();
    let first = page["items"].as_array().unwrap();
    assert_eq!(first.len(), 50);
    let cursor = page["next_cursor"].as_str().unwrap();
    let next = call(
        &app.router,
        "GET",
        &format!("{path}?cursor={cursor}"),
        &opened.owner,
        None,
    )
    .await
    .json();
    assert_eq!(next["items"].as_array().unwrap().len(), 1);
    let last = &next["items"][0];
    assert_eq!(first[0]["created_at"], last["created_at"]);
    assert!(first.iter().all(|row| row["id"] != last["id"]));
    assert!(next["next_cursor"].is_null());
    let dismiss = format!("{root}/prospects/{}/dismiss", last["id"].as_str().unwrap());
    let dismissed = call(&app.router, "POST", &dismiss, &opened.owner, None).await;
    assert_eq!(dismissed.status, 200);
    assert_eq!(dismissed.json()["status"], "dismissed");
    let sourced = call(
        &app.router,
        "GET",
        &format!("{path}?status=sourced"),
        &opened.owner,
        None,
    )
    .await
    .json();
    assert_eq!(sourced["items"], page["items"]);
    assert!(sourced["next_cursor"].is_null());
}

#[tokio::test]
async fn outreach_guardrail_keeps_the_warning_snapshot_across_job_language_changes() {
    let app = AuthApp::new().await;
    let opened = open_job(&app, "sourcing-warning").await;
    let root = format!("/v1/business-units/{}", opened.unit);
    let uri = format!("{root}/jobs/{}/outreach-sequences", opened.job);
    let phrases = include_str!("../../ats-core/src/country_packs/generic/job_phrases.pt-BR.tsv");
    let warnings: Vec<_> = phrases
        .lines()
        .filter_map(|row| row.strip_prefix("generic.age.digital_native\t"))
        .collect();
    assert_eq!(warnings.len(), 3);
    for (language, blocked, messages) in [
        (
            "en-US",
            "men only",
            vec!["young, energetic digital natives"],
        ),
        (
            "pt-BR",
            fixture_value(phrases, "generic.sex.preference"),
            warnings,
        ),
    ] {
        let set_language = |value: &str| {
            format!(
                "UPDATE jobs SET language = '{value}' WHERE organization_id = '{}' AND id = '{}'",
                opened.organization, opened.job
            )
        };
        ats_core::testing::system_execute(&app.pool, &set_language(language)).await;
        let request = |body: &str| {
            json!({"name":"Introduction","locale":language,
            "steps":[{"channel":"email","subject":"Hello","body":body,"wait_days":0}]})
        };
        let before = ats_core::testing::snapshot(&app.pool, "outreach_sequences").await;
        let blocked = call(
            &app.router,
            "POST",
            &uri,
            &opened.owner,
            Some(request(blocked)),
        )
        .await;
        assert_eq!(blocked.status, 422, "{}", blocked.text);
        assert_eq!(blocked.json()["errors"][0]["pointer"], "/steps/0/body");
        assert_eq!(
            blocked.json()["errors"][0]["code"],
            "compliance.generic.sex.preference"
        );
        assert_eq!(
            ats_core::testing::snapshot(&app.pool, "outreach_sequences").await,
            before
        );
        for warning in messages {
            ats_core::testing::system_execute(&app.pool, &set_language(language)).await;
            let saved = call(
                &app.router,
                "POST",
                &uri,
                &opened.owner,
                Some(request(warning)),
            )
            .await;
            assert_eq!(saved.status, 201, "{}", saved.text);
            let saved = saved.json();
            assert!(
                saved["findings"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|item| item["rule_id"] == "generic.age.digital_native")
            );
            let path = format!(
                "{root}/outreach-sequences/{}",
                saved["id"].as_str().unwrap()
            );
            ats_core::testing::system_execute(
                &app.pool,
                &set_language(if language == "en-US" {
                    "pt-BR"
                } else {
                    "en-US"
                }),
            )
            .await;
            let reread = call(&app.router, "GET", &path, &opened.owner, None).await;
            assert_eq!(reread.json()["findings"], saved["findings"]);
            let active = call(
                &app.router,
                "POST",
                &format!("{path}/activate"),
                &opened.owner,
                None,
            )
            .await;
            assert_eq!(active.status, 200, "{}", active.text);
            assert_eq!(active.json()["findings"], json!([]));
            let archive = call(
                &app.router,
                "POST",
                &format!("{path}/archive"),
                &opened.owner,
                None,
            )
            .await;
            assert_eq!(archive.status, 200, "{}", archive.text);
            let edit = call(
                &app.router,
                "PATCH",
                &path,
                &opened.owner,
                Some(json!({"name":"Changed"})),
            )
            .await;
            assert_eq!(edit.status, 409);
        }
    }
}

#[tokio::test]
async fn outreach_import_reconciles_a_stored_resume_when_adding_a_phone() {
    let app = AuthApp::new().await;
    let opened = open_job(&app, "sourcing-resume").await;
    let root = format!("/v1/business-units/{}", opened.unit);
    let (_files, router) = common::router_with_stored_files(&app).await;
    let created = call(
        &router,
        "POST",
        &format!("{root}/candidates"),
        &opened.owner,
        Some(json!({"full_name":"Ada Lovelace","email":"ada@example.com"})),
    )
    .await;
    assert_eq!(created.status, 201, "{}", created.text);
    let candidate = created.json()["id"].as_str().unwrap().to_owned();
    let uri = format!("{root}/candidates/{candidate}/documents");
    let mut upload = common::session_request("POST", &uri, Some(&opened.owner), None);
    upload.headers_mut().insert(
        "content-type",
        "multipart/form-data; boundary=test".parse().unwrap(),
    );
    *upload.body_mut() = axum::body::Body::from(concat!(
        "--test\r\nContent-Disposition: form-data; name=\"resume\"; filename=\"cv.pdf\"\r\n",
        "Content-Type: application/pdf\r\n\r\n%PDF-1.4\n%%EOF\n\r\n--test--\r\n"
    ));
    let document = common::send(&router, upload).await;
    assert_eq!(document.status, 201, "{}", document.text);
    let imported = call(&router, "POST", &format!("{root}/crm/import-profile"), &opened.owner,
        Some(json!({"job_id":opened.job,"full_name":"Other name","email":"ada@example.com","phone":"+14155550123"}))).await;
    assert_eq!(imported.status, 200, "{}", imported.text);
    let imported = imported.json();
    assert_eq!(imported["candidate_id"], candidate);
    assert_eq!(imported["prospect"]["candidate"]["phone"], "+14155550123");
    assert_eq!(
        imported["prospect"]["candidate"]["full_name"],
        "Ada Lovelace"
    );
    assert_eq!(
        ats_core::testing::snapshot(&app.pool, "job_prospects")
            .await
            .len(),
        1
    );
    let parses = call(
        &router,
        "GET",
        &format!("{root}/candidates/{candidate}/resume-parses"),
        &opened.owner,
        None,
    )
    .await
    .json();
    assert_eq!(parses["items"][0]["document_id"], document.json()["id"]);
    assert_eq!(parses["items"][0]["status"], "pending");
}

#[tokio::test]
async fn outreach_rejects_nul_and_explicit_null_before_writing() {
    let app = AuthApp::new().await;
    let opened = open_job(&app, "invalid-sourcing").await;
    let root = format!("/v1/business-units/{}", opened.unit);
    let imported = call(
        &app.router,
        "POST",
        &format!("{root}/crm/import-profile"),
        &opened.owner,
        Some(json!({"job_id":opened.job,"full_name":"Ada Lovelace","email":"ada@example.com"})),
    )
    .await;
    assert_eq!(imported.status, 201);
    let profile = format!(
        "{root}/candidates/{}/sourcing-profile",
        imported.json()["candidate_id"].as_str().unwrap()
    );
    let sequence = call(&app.router, "POST", &format!("{root}/jobs/{}/outreach-sequences", opened.job), &opened.owner,
        Some(json!({"name":"Introduction","locale":"en-US","steps":[{"channel":"email","subject":"Hello","body":"Hello","wait_days":0}]}))).await;
    assert_eq!(sequence.status, 201);
    let uri = format!(
        "{root}/outreach-sequences/{}",
        sequence.json()["id"].as_str().unwrap()
    );
    let before = ats_core::testing::snapshot(&app.pool, "audit_logs").await;
    let profiles = ats_core::testing::snapshot(&app.pool, "candidate_sourcing_profiles").await;
    let sequences = ats_core::testing::snapshot(&app.pool, "outreach_sequences").await;
    for (method, path, body, pointer) in [
        ("PUT", &profile, json!({"headline":"A\u{0}B"}), "/headline"),
        ("PUT", &profile, json!({"skills":["A\u{0}B"]}), "/skills/0"),
        ("PATCH", &uri, json!({"name":null}), "/name"),
        ("PATCH", &uri, json!({"locale":null}), "/locale"),
        ("PATCH", &uri, json!({"steps":null}), "/steps"),
        ("PATCH", &uri, json!({"name":"A\u{0}B"}), "/name"),
        (
            "PATCH",
            &uri,
            json!({"steps":[{"channel":"email","subject":"Hello","body":"A\u{0}B","wait_days":0}]}),
            "/steps/0/body",
        ),
        (
            "PATCH",
            &uri,
            json!({"steps":[{"channel":"whatsapp","wait_days":0,"whatsapp_template":{"name":"A\u{0}B","language":"en","parameters":[]}}]}),
            "/steps/0/whatsapp_template/name",
        ),
    ] {
        let response = call(&app.router, method, path, &opened.owner, Some(body)).await;
        assert_eq!(response.status, 422, "{pointer} {}", response.text);
        assert_eq!(response.json()["errors"][0]["pointer"], pointer);
    }
    assert_eq!(
        ats_core::testing::snapshot(&app.pool, "audit_logs").await,
        before
    );
    assert_eq!(
        ats_core::testing::snapshot(&app.pool, "candidate_sourcing_profiles").await,
        profiles
    );
    assert_eq!(
        ats_core::testing::snapshot(&app.pool, "outreach_sequences").await,
        sequences
    );
}

#[derive(Debug)]
struct MaskEverything;

impl ats_core::extensions::pii::PiiMasker for MaskEverything {
    fn mask(
        &self,
        _: ats_core::extensions::pii::Viewer<'_>,
        _: ats_core::ids::BusinessUnitId,
        _: ats_core::extensions::pii::PiiField,
        _: &str,
    ) -> ats_core::extensions::pii::FieldView {
        ats_core::extensions::pii::FieldView::Masked
    }
}

#[tokio::test]
async fn outreach_masks_profile_and_notice_for_the_same_viewer_on_every_path() {
    let app = AuthApp::new().await;
    let opened = open_job(&app, "masked-sourcing").await;
    let root = format!("/v1/business-units/{}", opened.unit);
    let imported = call(&app.router, "POST", &format!("{root}/crm/import-profile"), &opened.owner,
        Some(json!({"job_id":opened.job,"full_name":"Ada Lovelace","email":"ada@example.com",
        "headline":"Private headline","profile_url":"https://example.com/private-profile","skills":["Rust"]}))).await;
    assert_eq!(imported.status, 201, "{}", imported.text);
    let imported = imported.json();
    let profile = format!(
        "{root}/candidates/{}/sourcing-profile",
        imported["candidate_id"].as_str().unwrap()
    );
    let masked = app.router_with_masker(std::sync::Arc::new(MaskEverything));
    for (method, body) in [
        ("GET", None),
        ("PUT", Some(json!({"current_title":"Private title"}))),
    ] {
        let result = call(&masked, method, &profile, &opened.owner, body).await;
        assert_eq!(result.status, 200, "{}", result.text);
        let value = result.json();
        for field in [
            "headline",
            "profile_url",
            "current_title",
            "lawful_basis",
            "privacy_notice_due_at",
        ] {
            assert!(value[field].is_null(), "{method} {field}");
        }
        assert_eq!(value["skills"], json!([]));
    }
    let list = call(
        &masked,
        "GET",
        &format!("{root}/jobs/{}/prospects", opened.job),
        &opened.owner,
        None,
    )
    .await;
    assert_eq!(list.status, 200);
    let list = list.json();
    let item = &list["items"][0];
    assert!(item["sourcing_profile"].is_null());
    assert!(item["candidate"]["privacy_notice"].is_null());
    let sequence = call(&app.router, "POST", &format!("{root}/jobs/{}/outreach-sequences", opened.job), &opened.owner,
        Some(json!({"name":"Introduction","locale":"en-US","steps":[{"channel":"sms","body":"Hello {first_name}","wait_days":0}]}))).await;
    assert_eq!(sequence.status, 201, "{}", sequence.text);
    let id = sequence.json()["id"].as_str().unwrap().to_owned();
    let preview = call(
        &masked,
        "POST",
        &format!("{root}/outreach-sequences/{id}/preview"),
        &opened.owner,
        Some(json!({"prospect_id":imported["prospect"]["id"]})),
    )
    .await;
    assert_eq!(preview.status, 404);
    let visible = call(&app.router, "GET", &profile, &opened.owner, None)
        .await
        .json();
    assert_eq!(visible["headline"], "Private headline");
    assert_eq!(visible["current_title"], "Private title");
}

#[tokio::test]
async fn outreach_import_preserves_the_person_and_notice_on_a_repeat() {
    let mut app = AuthApp::new().await;
    let opened = open_job(&app, "sourcing").await;
    let root = format!("/v1/business-units/{}", opened.unit);
    let uri = format!("{root}/crm/import-profile");
    let import = json!({
        "job_id": opened.job, "full_name": "Ada Lovelace", "email": "ada@example.com",
        "phone": "+14155550123", "headline": "Private headline", "skills": ["Rust", "rust"],
        "current_title": "Private title", "current_company": "Private company",
        "profile_url": "https://example.com/private-profile", "source_label": "private_source",
        "timezone": "America/New_York"
    });
    let first = call(
        &app.router,
        "POST",
        &uri,
        &opened.owner,
        Some(import.clone()),
    )
    .await;
    assert_eq!(first.status, 201, "{}", first.text);
    let first = first.json();
    let second = call(
        &app.router,
        "POST",
        &uri,
        &opened.owner,
        Some(json!({
            "job_id": opened.job, "full_name": "Different name", "email": " ADA@EXAMPLE.COM ",
            "phone": "+14155550199", "headline": null
        })),
    )
    .await;
    assert_eq!(second.status, 200, "{}", second.text);
    let second = second.json();
    assert_eq!(first["candidate_id"], second["candidate_id"]);
    assert_eq!(first["prospect"]["id"], second["prospect"]["id"]);
    let candidate = &second["prospect"]["candidate"];
    assert_eq!(candidate["full_name"], "Ada Lovelace");
    assert_eq!(candidate["phone"], "+14155550123");
    assert_eq!(candidate["privacy_notice"]["status"], "pending");
    assert_eq!(
        candidate["privacy_notice"]["due_at"],
        first["prospect"]["candidate"]["privacy_notice"]["due_at"]
    );
    assert_eq!(
        second["prospect"]["sourcing_profile"]["skills"],
        json!(["Rust"])
    );
    assert!(second["prospect"]["sourcing_profile"]["headline"].is_null());

    let profile = format!(
        "{root}/candidates/{}/sourcing-profile",
        first["candidate_id"].as_str().unwrap()
    );
    let api = call(
        &app.router,
        "POST",
        "/v1/api-keys",
        &opened.owner,
        Some(json!({"name":"Sourcing","grant":{"role":"admin"}})),
    )
    .await;
    assert_eq!(api.status, 201, "{}", api.text);
    let auth = format!("Bearer {}", api.json()["key"].as_str().unwrap());
    let before = ats_core::testing::snapshot(&app.pool, "candidate_sourcing_profiles").await;
    let prospects = ats_core::testing::snapshot(&app.pool, "job_prospects").await;
    let people = ats_core::testing::snapshot(&app.pool, "candidates").await;
    for key in [
        "lawful_basis",
        "privacy_notice_due_at",
        "privacy_notice_given_at",
        "privacy_notice_via",
        "privacy_notice_version",
        "privacy_notice_message_id",
        "privacy_notice_address_kind",
        "privacy_notice_address_hash",
        "privacy_notice_backstop",
    ] {
        let mut attempted_import = import.clone();
        attempted_import[key] = Value::Null;
        for (method, path, body) in [
            ("PUT", &profile, json!({(key): null})),
            ("POST", &uri, attempted_import),
        ] {
            let mut request = common::session_request(method, path, None, Some(&body));
            request
                .headers_mut()
                .insert("authorization", auth.parse().unwrap());
            for denied in [
                call(&app.router, method, path, &opened.owner, Some(body)).await,
                common::send(&app.router, request).await,
            ] {
                assert_eq!(denied.status, 422, "{method} {key}: {}", denied.text);
                assert_eq!(denied.json()["errors"][0]["pointer"], format!("/{key}"));
            }
        }
    }
    assert_eq!(
        ats_core::testing::snapshot(&app.pool, "candidate_sourcing_profiles").await,
        before
    );
    assert_eq!(
        ats_core::testing::snapshot(&app.pool, "job_prospects").await,
        prospects
    );
    assert_eq!(
        ats_core::testing::snapshot(&app.pool, "candidates").await,
        people
    );
    let got = call(&app.router, "GET", &profile, &opened.owner, None).await;
    assert_eq!(got.status, 200, "{}", got.text);
    assert_eq!(
        got.json()["privacy_notice_due_at"],
        candidate["privacy_notice"]["due_at"]
    );

    app.configure_scheduling(|state| state);
    let empty = call(
        &app.router,
        "GET",
        &format!(
            "{root}/candidates/{}/outreach-enrollments",
            first["candidate_id"].as_str().unwrap()
        ),
        &opened.owner,
        None,
    )
    .await;
    assert_eq!(empty.status, 200, "{}", empty.text);
    assert_eq!(empty.json()["items"], json!([]));
    let export = format!(
        "{root}/candidates/{}/export",
        first["candidate_id"].as_str().unwrap()
    );
    let response = call(&app.router, "POST", &export, &opened.owner, None).await;
    assert_eq!(response.status, 200, "{}", response.text);
    let document = response.json();
    let outreach = &document["outreach"];
    assert_eq!(outreach["sourcing_profile"]["skills"], json!(["Rust"]));
    assert_eq!(
        outreach["privacy_notice_due_at"],
        candidate["privacy_notice"]["due_at"]
    );
    assert_eq!(outreach["prospects"][0]["job_title"], "Platform Engineer");
    assert_eq!(outreach["prospects"][0]["status"], "sourced");
    let audit = ats_core::testing::snapshot(&app.pool, "audit_logs").await;
    assert_eq!(
        audit
            .iter()
            .filter(|row| row.contains("outreach.profile_imported"))
            .count(),
        2
    );
    for value in [
        "Ada Lovelace",
        "ada@example.com",
        "+14155550123",
        "Private headline",
        "Private title",
        "Private company",
        "private-profile",
        "private_source",
        "America/New_York",
        "Rust",
    ] {
        assert!(
            audit.iter().all(|row| !row.contains(value)),
            "audit exposed {value}"
        );
    }
}

#[tokio::test]
async fn outreach_sequences_reject_unknown_placeholders_and_preview_without_delivery() {
    let app = AuthApp::new().await;
    let opened = open_job(&app, "sequence").await;
    let root = format!("/v1/business-units/{}", opened.unit);
    let uri = format!("{root}/jobs/{}/outreach-sequences", opened.job);
    let mut request = json!({
        "name": "Introduction", "locale": "en-US",
        "steps": [{"channel":"email","subject":"Hello {first_name}","body":"{unknown}","wait_days":0}]
    });
    let denied = call(
        &app.router,
        "POST",
        &uri,
        &opened.owner,
        Some(request.clone()),
    )
    .await;
    assert_eq!(denied.status, 422, "{}", denied.text);
    assert_eq!(denied.json()["errors"][0]["pointer"], "/steps/0/body");
    request["steps"][0]["body"] = json!("Hello from {current_company|our team} about {skill}");
    let created = call(&app.router, "POST", &uri, &opened.owner, Some(request)).await;
    assert_eq!(created.status, 201, "{}", created.text);
    let created = created.json();
    let id = created["id"].as_str().unwrap();
    let prospect = call(
        &app.router,
        "POST",
        &format!("{root}/crm/import-profile"),
        &opened.owner,
        Some(json!({"job_id":opened.job,"full_name":"Ada Lovelace","email":"ada@example.com","skills":["Design","rust"]})),
    )
    .await;
    assert_eq!(prospect.status, 201, "{}", prospect.text);
    let before = ats_core::testing::snapshot(&app.pool, "audit_logs").await;
    let preview = call(
        &app.router,
        "POST",
        &format!("{root}/outreach-sequences/{id}/preview"),
        &opened.owner,
        Some(json!({"prospect_id":prospect.json()["prospect"]["id"]})),
    )
    .await;
    assert_eq!(preview.status, 200, "{}", preview.text);
    let preview = preview.json();
    let step = &preview["steps"][0];
    assert_eq!(step["subject"], "Hello Ada");
    assert_eq!(
        step["facts_used"],
        json!([
            {"placeholder":"first_name","fact":"full_name"},
            {"placeholder":"current_company","fact":"fallback"},
            {"placeholder":"skill","fact":"skills"}
        ])
    );
    assert!(
        step["body"]
            .as_str()
            .unwrap()
            .starts_with("Hello from our team about rust")
    );
    assert_eq!(
        ats_core::testing::snapshot(&app.pool, "audit_logs").await,
        before
    );
    assert!(
        step["body"]
            .as_str()
            .unwrap()
            .contains("https://example.invalid/notice")
    );
    assert_eq!(step["footer_included"], true);
    assert!(
        step["body"]
            .as_str()
            .unwrap()
            .contains(&format!("{}/privacy/sequence", common::ORIGIN))
    );
    let audit = ats_core::testing::snapshot(&app.pool, "audit_logs").await;
    assert!(
        audit
            .iter()
            .any(|row| row.contains("outreach.sequence_created"))
    );
    for text in [
        "Hello {first_name}",
        "Hello from {current_company|our team}",
    ] {
        assert!(
            audit.iter().all(|row| !row.contains(text)),
            "audit exposed template text"
        );
    }
}

#[test]
fn outreach_enrollment_fixture_round_trips_the_documented_wire_contract() {
    use ats_api::enrollment_contract::{EnrollRequest, EnrollmentCheck, OutreachEnrollment};
    let (check, enrollment) = ats_api::enrollment_contract::fixture();
    let check = serde_json::to_value(check).unwrap();
    assert_eq!(check["recipient"], json!({"available":true,"reason":null}));
    assert_eq!(check["email"], check["recipient"]);
    assert_eq!(check["phone"], Value::Null);
    assert_eq!(check["missing_facts"], json!([]));
    assert_eq!(check["first_send_at"], "2027-01-04T14:00:00Z");
    let decoded: EnrollmentCheck = serde_json::from_value(check.clone()).unwrap();
    assert_eq!(serde_json::to_value(decoded).unwrap(), check);
    let enrollment = serde_json::to_value(enrollment).unwrap();
    assert_eq!(enrollment["status"], "active");
    assert_eq!(enrollment["timeline"][0]["status"], "scheduled");
    assert_eq!(enrollment["timeline"][0]["sender_differs"], false);
    let reply = json!({
        "id": "00000000-0000-0000-0000-000000000008",
        "direction": "inbound", "step_index": null, "channel": "email", "status": "received",
        "sender_differs": true, "outcome_code": null, "earliest_at": null, "send_at": null,
        "sent_at": null, "received_at": "2027-01-04T15:00:00Z", "subject": null,
        "body": "Thank you", "facts_used": null
    });
    let decoded: ats_api::enrollment_contract::OutreachTimelineEntry =
        serde_json::from_value(reply.clone()).unwrap();
    assert_eq!(serde_json::to_value(decoded).unwrap(), reply);
    assert!(!enrollment.to_string().contains("reply_sender_hash"));
    assert_eq!(enrollment["timeline"][0]["send_at"], check["first_send_at"]);
    assert_eq!(
        enrollment["timeline"][0]["facts_used"],
        json!([{"placeholder":"first_name","fact":"full_name"}])
    );
    for field in ["reply_channel", "replied_at", "end_reason", "ended_at"] {
        assert!(enrollment.get(field).unwrap().is_null());
    }
    let decoded: OutreachEnrollment = serde_json::from_value(enrollment.clone()).unwrap();
    assert_eq!(serde_json::to_value(decoded).unwrap(), enrollment);
    let mut hidden = enrollment.clone();
    hidden["status"] = json!("completed");
    hidden["ended_at"] = json!("2027-01-04T13:00:00Z");
    hidden["end_reason"] = json!("recipient_unavailable");
    hidden["timeline"][0]["status"] = json!("cancelled");
    hidden["timeline"][0]["outcome_code"] = json!("recipient_unavailable");
    let decoded: OutreachEnrollment = serde_json::from_value(hidden.clone()).unwrap();
    assert_eq!(serde_json::to_value(decoded).unwrap(), hidden);
    assert!(
        serde_json::from_value::<ats_core::outreach::EndReason>(hidden["end_reason"].clone())
            .is_err()
    );
    assert!(
        serde_json::from_value::<ats_core::outreach::OutcomeCode>(
            hidden["timeline"][0]["outcome_code"].clone()
        )
        .is_err()
    );
    let request = json!({"sequence_id":enrollment["sequence"]["id"],"contact_attestation":true,"timezone":"America/New_York"});
    let decoded: EnrollRequest = serde_json::from_value(request.clone()).unwrap();
    assert_eq!(serde_json::to_value(decoded).unwrap(), request);
    assert!(serde_json::from_value::<EnrollRequest>(json!({"sequence_id":enrollment["sequence"]["id"],"sender_user_id":enrollment["sender"]["user_id"]})).is_err());
}

#[tokio::test]
async fn outreach_enrollment_operations_fail_closed_without_writes() {
    let app = AuthApp::new().await;
    let opened = open_job(&app, "disabled-enrollment").await;
    let root = format!("/v1/business-units/{}", opened.unit);
    let profile = call(
        &app.router,
        "POST",
        &format!("{root}/crm/import-profile"),
        &opened.owner,
        Some(json!({"job_id":opened.job,"full_name":"Ada Lovelace","email":"ada@example.com"})),
    )
    .await;
    assert_eq!(profile.status, 201, "{}", profile.text);
    let prospect = profile.json()["prospect"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let id = uuid::Uuid::new_v4();
    let key = call(
        &app.router,
        "POST",
        "/v1/api-keys",
        &opened.owner,
        Some(json!({"name":"Enrollment reader","grant":{"role":"admin"}})),
    )
    .await;
    assert_eq!(key.status, 201, "{}", key.text);
    let key = key.json()["key"].as_str().unwrap().to_owned();
    for (method, path, body, status) in [
        (
            "GET",
            format!("/prospects/{prospect}/enrollment-check?sequence_id={id}"),
            None,
            404,
        ),
        (
            "POST",
            format!("/prospects/{prospect}/enrollments"),
            Some(json!({"sequence_id":id})),
            409,
        ),
        (
            "POST",
            format!("/outreach-enrollments/{id}/cancel"),
            None,
            404,
        ),
        ("GET", format!("/outreach-enrollments/{id}"), None, 404),
        (
            "GET",
            format!("/candidates/{id}/outreach-enrollments"),
            None,
            404,
        ),
    ] {
        let path = format!("{root}{path}");
        let response = call(&app.router, method, &path, &opened.owner, body.clone()).await;
        assert_eq!(response.status, status, "{}", response.text);
        if status == 409 {
            assert!(
                response.json()["type"]
                    .as_str()
                    .unwrap()
                    .ends_with(":outreach-sending-disabled")
            );
        }
        let mut request = common::session_request(method, &path, None, body.as_ref());
        request
            .headers_mut()
            .insert("authorization", format!("Bearer {key}").parse().unwrap());
        let response = common::send(&app.router, request).await;
        assert_eq!(
            response.status,
            if method == "POST" { 403 } else { 404 },
            "{}",
            response.text
        );
    }
    for table in ["outreach_enrollments", "outreach_messages"] {
        assert!(
            ats_core::testing::snapshot(&app.pool, table)
                .await
                .is_empty()
        );
    }
}

async fn seed_enrollment(app: &AuthApp) -> (fast_apply::Opened, String, String, uuid::Uuid) {
    use ats_core::testing;
    let opened = open_job(app, "enrollment-schema").await;
    let root = format!("/v1/business-units/{}", opened.unit);
    let imported = call(
        &app.router,
        "POST",
        &format!("{root}/crm/import-profile"),
        &opened.owner,
        Some(json!({"job_id":opened.job,"full_name":"Ada Example","email":"ada@example.com"})),
    )
    .await;
    assert_eq!(imported.status, 201, "{}", imported.text);
    let created = call(&app.router, "POST", &format!("{root}/jobs/{}/outreach-sequences",opened.job), &opened.owner,
        Some(json!({"name":"Intro","locale":"en-US","steps":[{"channel":"email","wait_days":0,"subject":"Hello","body":"Hello"}]}))).await;
    assert_eq!(created.status, 201, "{}", created.text);
    let prospect = imported.json()["prospect"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let sequence = created.json()["id"].as_str().unwrap().to_owned();
    let enrollment = uuid::Uuid::new_v4();
    let email_hash = hex::encode(testing::screening_hash_key().address_digest(
        opened.organization,
        ats_core::messaging::ChannelKind::Email,
        "ada@example.com",
    ));
    let mut tx = testing::tenant_tx(&app.pool, opened.organization).await;
    testing::execute_plain(&mut tx, &format!(
        "INSERT INTO outreach_enrollments
            (id, organization_id, business_unit_id, job_id, candidate_id, prospect_id, sequence_id,
             status, steps_snapshot, locale, lawful_basis, email_address, email_hash,
             recipient_country, recipient_timezone, sender_user_id, enrolled_at)
         SELECT '{enrollment}', p.organization_id, p.business_unit_id, p.job_id, p.candidate_id,
             p.id, s.id, 'active', s.steps, s.locale, '{{}}', 'ada@example.com', decode('{email_hash}','hex'),
             'US','America/New_York', u.id, now()
         FROM job_prospects p
         JOIN outreach_sequences s ON s.organization_id = p.organization_id AND s.id = '{sequence}'
         JOIN users u ON u.organization_id = p.organization_id
         WHERE p.organization_id = '{}' AND p.id = '{prospect}'",opened.organization)).await;
    testing::execute_plain(&mut tx,&format!(
        "INSERT INTO outreach_messages
             (id,organization_id,business_unit_id,candidate_id,enrollment_id,direction,channel,status,
              step_id,step_index,provider_message_hash,created_at,updated_at)
         SELECT gen_random_uuid(),organization_id,business_unit_id,candidate_id,id,'outbound','email',
             'sent',gen_random_uuid(),0,decode(repeat('bb',32),'hex'),now(),now()
         FROM outreach_enrollments WHERE organization_id = '{}' AND id = '{enrollment}'",opened.organization)).await;
    testing::execute_plain(
        &mut tx,
        &format!(
            "INSERT INTO outreach_messages
                (id,organization_id,business_unit_id,candidate_id,enrollment_id,direction,channel,status,
                 step_id,step_index,send_at,created_at,updated_at)
             SELECT gen_random_uuid(),organization_id,business_unit_id,candidate_id,id,'outbound','email',
                 'scheduled',gen_random_uuid(),1,now()+interval '1 day',now()+interval '1 second',now()
             FROM outreach_enrollments WHERE organization_id = '{}' AND id = '{enrollment}'",
            opened.organization
        ),
    )
    .await;
    testing::execute_plain(
        &mut tx,
        &format!(
            "INSERT INTO outreach_messages
                (id,organization_id,business_unit_id,candidate_id,enrollment_id,direction,channel,status,
                 reply_sender_hash,received_at,created_at,updated_at)
             SELECT gen_random_uuid(),organization_id,business_unit_id,candidate_id,id,'inbound','email',
                 'received',decode(repeat('cc',32),'hex'),now(),now()+interval '2 seconds',now()
             FROM outreach_enrollments WHERE organization_id = '{}' AND id = '{enrollment}'",
            opened.organization
        ),
    )
    .await;
    assert_eq!(
        testing::count_rows(&mut tx, "outreach_enrollments").await,
        1
    );
    assert_eq!(testing::count_rows(&mut tx, "outreach_messages").await, 3);
    tx.commit().await.unwrap();
    (opened, prospect, sequence, enrollment)
}

async fn enrollment_exports(
    app: &AuthApp,
    opened: &fast_apply::Opened,
    candidate: ats_core::ids::CandidateId,
    email: &str,
) -> [serde_json::Value; 2] {
    export_responses(app, opened, candidate, email)
        .await
        .map(|response| {
            assert_eq!(response.status, 200, "{}", response.text);
            response.json()
        })
}

async fn export_responses(
    app: &AuthApp,
    opened: &fast_apply::Opened,
    candidate: ats_core::ids::CandidateId,
    email: &str,
) -> [common::TestResponse; 2] {
    let (_, session) = common::portal::insert_portal_session(
        &app.pool,
        opened.organization,
        opened.unit,
        candidate,
        email,
        common::start_time(),
    )
    .await;
    let portal = common::portal::portal_call(
        &app.router,
        "GET",
        "/v1/portal/export",
        session.cookie_value(),
        None,
    )
    .await;
    let staff = call(
        &app.router,
        "POST",
        &format!(
            "/v1/business-units/{}/candidates/{candidate}/export",
            opened.unit
        ),
        &opened.owner,
        None,
    )
    .await;
    [portal, staff]
}

#[tokio::test]
async fn outreach_enrollment_exports_require_the_inbound_sender_digest() {
    use ats_core::testing;
    let app = AuthApp::new().await;
    let (opened, _, _, enrollment) = seed_enrollment(&app).await;
    let mut tx = testing::tenant_tx(&app.pool, opened.organization).await;
    testing::execute_plain(&mut tx, &format!(
        "WITH sent AS (
            UPDATE outreach_messages SET body = 'current outbound'
            WHERE organization_id = '{org}' AND enrollment_id = '{enrollment}' AND status = 'sent'
         )
         INSERT INTO outreach_messages
            (id, organization_id, business_unit_id, candidate_id, enrollment_id,
             direction, channel, status, subject, body, received_at, created_at, updated_at)
         SELECT gen_random_uuid(), organization_id, business_unit_id, candidate_id, id,
             'inbound', 'email', 'received', 'unknown sender canary', 'private reply canary', now(), now(), now()
         FROM outreach_enrollments WHERE organization_id = '{org}' AND id = '{enrollment}'",
        org = opened.organization,
    )).await;
    tx.commit().await.unwrap();
    let path = format!(
        "/v1/business-units/{}/outreach-enrollments/{enrollment}",
        opened.unit
    );
    let read = call(&app.router, "GET", &path, &opened.owner, None).await;
    assert_eq!(read.status, 200, "{}", read.text);
    assert!(read.text.contains("private reply canary"));
    let candidate = serde_json::from_value(read.json()["candidate_id"].clone()).unwrap();
    for export in enrollment_exports(&app, &opened, candidate, "ada@example.com").await {
        assert!(!export.to_string().contains("canary"));
        let messages = &export["outreach"]["enrollments"][0]["messages"];
        assert_eq!(messages.as_array().unwrap().len(), 2);
        assert_eq!(messages[0]["body"], "current outbound");
        assert_eq!(messages[1]["status"], "scheduled");
        assert_eq!(export["status"], "partial");
        assert!(export["omitted"].as_array().unwrap().contains(&json!({
            "section": "outreach_messages", "reason": "previous_address", "count": 2
        })));
    }
}

#[tokio::test]
async fn outreach_enrollment_corrections_and_both_exports() {
    use ats_core::testing;
    let app = AuthApp::new().await;
    let (opened, _, _, enrollment) = seed_enrollment(&app).await;
    let root = format!("/v1/business-units/{}", opened.unit);
    let path = format!("{root}/outreach-enrollments/{enrollment}");
    let read = call(&app.router, "GET", &path, &opened.owner, None).await;
    let candidate: ats_core::ids::CandidateId =
        serde_json::from_value(read.json()["candidate_id"].clone()).unwrap();
    let contact = format!("{root}/candidates/{candidate}");
    let mut tx = testing::tenant_tx(&app.pool, opened.organization).await;
    testing::execute_plain(
        &mut tx,
        &format!(
            "UPDATE outreach_messages SET subject = 'subject canary', body = 'body canary',
            reply_sender_hash = CASE WHEN direction = 'inbound' THEN e.email_hash END
         FROM outreach_enrollments e
         WHERE e.organization_id = '{org}' AND e.id = '{enrollment}'
           AND outreach_messages.organization_id = e.organization_id
           AND outreach_messages.enrollment_id = e.id",
            org = opened.organization,
        ),
    )
    .await;
    tx.commit().await.unwrap();
    for change in [
        json!({"email":" ADA@EXAMPLE.COM "}),
        json!({"phone":"+14155550123"}),
        json!({"phone":"+14155550124"}),
    ] {
        let response = call(&app.router, "PATCH", &contact, &opened.owner, Some(change)).await;
        assert_eq!(response.status, 200, "{}", response.text);
        let row = call(&app.router, "GET", &path, &opened.owner, None).await;
        assert_eq!(row.json()["status"], "active");
    }
    for export in enrollment_exports(&app, &opened, candidate, "ada@example.com").await {
        assert_eq!(export["status"], "complete", "{export}");
        let messages = &export["outreach"]["enrollments"][0]["messages"];
        assert_eq!(messages.as_array().unwrap().len(), 3);
        assert_eq!(messages[2]["direction"], "inbound");
        assert_eq!(messages[2]["body"], "body canary");
    }
    let response = call(
        &app.router,
        "PATCH",
        &contact,
        &opened.owner,
        Some(json!({"email":"new@example.com"})),
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.text);
    let read = call(&app.router, "GET", &path, &opened.owner, None).await;
    assert_eq!(read.json()["end_reason"], "recipient_changed");
    assert_eq!(read.json()["timeline"][1]["status"], "cancelled");
    assert_eq!(
        read.json()["timeline"][1]["outcome_code"],
        "recipient_changed"
    );
    assert!(read.text.contains("body canary"));
    for export in enrollment_exports(&app, &opened, candidate, "new@example.com").await {
        assert_eq!(export["status"], "partial");
        let history = &export["outreach"]["enrollments"][0];
        assert_eq!(history["end_reason"], "recipient_changed");
        assert_eq!(history["messages"], json!([]));
        assert!(!export.to_string().contains("canary"));
        assert!(export["omitted"].as_array().unwrap().contains(&json!({
            "section":"outreach_messages","count":3,"reason":"previous_address"
        })));
    }
    let requests = testing::snapshot(&app.pool, "privacy_requests").await;
    assert_eq!(
        requests
            .iter()
            .filter(|row| row.contains(r#""completeness":"partial""#))
            .count(),
        2
    );
}

#[tokio::test]
async fn outreach_enrollment_held_phone_correction_cancels_the_schedule() {
    use ats_core::testing;
    let app = AuthApp::new().await;
    let (opened, _, _, enrollment) = seed_enrollment(&app).await;
    let root = format!("/v1/business-units/{}", opened.unit);
    let path = format!("{root}/outreach-enrollments/{enrollment}");
    let read = call(&app.router, "GET", &path, &opened.owner, None).await;
    let candidate = read.json()["candidate_id"].as_str().unwrap().to_owned();
    let contact = format!("{root}/candidates/{candidate}");
    let phone = "+14155550123";
    let response = call(
        &app.router,
        "PATCH",
        &contact,
        &opened.owner,
        Some(json!({"phone":phone})),
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.text);
    let localized = call(
        &app.router,
        "PATCH",
        &contact,
        &opened.owner,
        Some(json!({"locale":"pt-BR"})),
    )
    .await;
    assert_eq!(localized.status, 200, "{}", localized.text);
    let hash = hex::encode(testing::screening_hash_key().address_digest(
        opened.organization,
        ats_core::messaging::ChannelKind::Sms,
        phone,
    ));
    let mut tx = testing::tenant_tx(&app.pool, opened.organization).await;
    let locked = ats_core::repo::candidates::get_for_update(
        &mut tx,
        opened.unit,
        serde_json::from_value(read.json()["candidate_id"].clone()).unwrap(),
    )
    .await
    .unwrap()
    .unwrap();
    let permission = ats_core::outreach::phone_contact_permission(
        &locked,
        ats_core::country_packs::CountryCode::parse("US").unwrap(),
        serde_json::from_value(read.json()["sender"]["user_id"].clone()).unwrap(),
        jiff::Timestamp::now(),
    );
    assert_eq!(permission["text"]["locale"], "pt-BR");
    let expected =
        include_str!("../../ats-core/src/country_packs/us/outreach/contact_attestation.pt-BR.txt");
    assert_eq!(
        permission["text"]["sha256"],
        hex::encode(ats_core::country_packs::privacy::notice_sha256(
            expected.trim_end()
        ))
    );
    testing::execute_plain(&mut tx, &format!(
        "WITH held AS (
             UPDATE outreach_enrollments SET phone_address = '{phone}', phone_hash = decode('{hash}', 'hex'),
                 contact_permission = '{permission}', steps_snapshot = steps_snapshot || '[{{\"channel\":\"sms\"}}]'::jsonb
             WHERE organization_id = '{org}' AND id = '{enrollment}' RETURNING id
         )
         UPDATE outreach_messages SET channel = 'sms'
         WHERE organization_id = '{org}' AND enrollment_id IN (SELECT id FROM held) AND status = 'scheduled'",
        org = opened.organization,
    )).await;
    tx.commit().await.unwrap();
    let response = call(
        &app.router,
        "PATCH",
        &contact,
        &opened.owner,
        Some(json!({"phone":"+14155550124"})),
    )
    .await;
    assert_eq!(response.status, 200, "{}", response.text);
    let read = call(&app.router, "GET", &path, &opened.owner, None).await;
    assert_eq!(read.json()["end_reason"], "recipient_changed");
    assert_eq!(read.json()["timeline"][1]["status"], "cancelled");
    assert_eq!(
        read.json()["timeline"][1]["outcome_code"],
        "recipient_changed"
    );
}

#[tokio::test]
async fn outreach_enrollment_masking_hides_content_but_preserves_timeline() {
    use ats_core::testing;
    let app = AuthApp::new().await;
    let (opened, _, _, enrollment) = seed_enrollment(&app).await;
    let root = format!("/v1/business-units/{}", opened.unit);
    let path = format!("{root}/outreach-enrollments/{enrollment}");
    let mut tx = testing::tenant_tx(&app.pool, opened.organization).await;
    testing::execute_plain(&mut tx, &format!(
        "UPDATE outreach_messages SET
             subject = CASE WHEN direction = 'outbound' THEN 'subject canary' END,
             body = CASE WHEN direction = 'inbound' THEN 'reply canary' ELSE 'body canary' END,
             facts_used = CASE WHEN direction = 'outbound' THEN
                 jsonb_build_array(jsonb_build_object('placeholder', 'first_name', 'fact', 'full_name')) END
         WHERE organization_id = '{org}' AND enrollment_id = '{enrollment}' AND status <> 'scheduled'",
        org = opened.organization,
    )).await;
    tx.commit().await.unwrap();
    let masked = app.router_with_masker(std::sync::Arc::new(MaskEverything));
    let redact = |mut row: serde_json::Value| {
        for message in row["timeline"].as_array_mut().unwrap() {
            for field in ["subject", "body", "facts_used"] {
                message[field] = serde_json::Value::Null;
            }
        }
        row
    };
    let expected = call(&app.router, "GET", &path, &opened.owner, None)
        .await
        .json();
    let candidate = expected["candidate_id"].as_str().unwrap();
    let list = format!("{root}/candidates/{candidate}/outreach-enrollments");
    assert_eq!(expected["timeline"][0]["subject"], "subject canary");
    assert_eq!(expected["timeline"][0]["body"], "body canary");
    assert_eq!(
        expected["timeline"][0]["facts_used"],
        json!([{"placeholder":"first_name","fact":"full_name"}])
    );
    assert_eq!(expected["timeline"][2]["body"], "reply canary");
    assert_eq!(expected["timeline"][2]["sender_differs"], true);
    let expected = redact(expected);
    let detail = call(&masked, "GET", &path, &opened.owner, None).await;
    assert_eq!(detail.status, 200, "{}", detail.text);
    assert_eq!(detail.json(), expected);
    let history = call(&masked, "GET", &list, &opened.owner, None).await;
    assert_eq!(history.status, 200, "{}", history.text);
    assert_eq!(history.json()["items"], json!([expected]));
    let cancelled = call(
        &masked,
        "POST",
        &format!("{path}/cancel"),
        &opened.owner,
        None,
    )
    .await;
    assert_eq!(cancelled.status, 200, "{}", cancelled.text);
    let authorized = call(&app.router, "GET", &path, &opened.owner, None)
        .await
        .json();
    assert_eq!(authorized["end_reason"], "cancelled");
    assert_eq!(authorized["timeline"][1]["status"], "cancelled");
    assert_eq!(authorized["timeline"][2]["body"], "reply canary");
    assert_eq!(cancelled.json(), redact(authorized));
}

#[tokio::test]
async fn outreach_enrollment_access_and_rollback() {
    use ats_core::auth::{OrgRole, permissions::BusinessUnitRole};
    use ats_core::testing;
    let mut app = AuthApp::new().await;
    app.license_white_label();
    let (opened, _, _, enrollment) = seed_enrollment(&app).await;
    let root = format!("/v1/business-units/{}", opened.unit);
    let path = format!("{root}/outreach-enrollments/{enrollment}");
    let cancel = format!("{path}/cancel");
    let read = call(&app.router, "GET", &path, &opened.owner, None).await;
    let active = read.json();
    let candidate = active["candidate_id"].as_str().unwrap();
    let list = format!("{root}/candidates/{candidate}/outreach-enrollments");
    testing::set_business_unit_state(&app.pool, opened.unit, false, true).await;
    for (role, email) in [
        (BusinessUnitRole::Interviewer, "interviewer@example.com"),
        (BusinessUnitRole::ClientReviewer, "reviewer@example.com"),
    ] {
        let user =
            testing::insert_user(&app.pool, opened.organization, email, OrgRole::Member, None)
                .await;
        testing::insert_membership(&app.pool, opened.organization, user, opened.unit, role).await;
        let session = common::session_for(&app.pool, opened.organization, user).await;
        for (method, uri) in [("GET", &path), ("GET", &list), ("POST", &cancel)] {
            let response = call(&app.router, method, uri, &session, None).await;
            assert_eq!(response.status, 403, "{}", response.text);
        }
    }
    let key = call(
        &app.router,
        "POST",
        "/v1/api-keys",
        &opened.owner,
        Some(json!({"name":"Enrollment reader","grant":{"role":"admin"}})),
    )
    .await;
    assert_eq!(key.status, 201, "{}", key.text);
    let bearer = format!("Bearer {}", key.json()["key"].as_str().unwrap());
    for (method, uri, expected) in [
        ("GET", &path, 200),
        ("GET", &list, 200),
        ("POST", &cancel, 403),
    ] {
        let mut request = common::session_request(method, uri, None, None);
        request
            .headers_mut()
            .insert("authorization", bearer.parse().unwrap());
        let response = common::send(&app.router, request).await;
        assert_eq!(response.status, expected, "{}", response.text);
    }
    let other = testing::create_business_unit(&app.pool, opened.organization, "Other").await;
    let foreign = open_job(&app, "other-enrollment").await;
    for (unit, owner) in [(other, &opened.owner), (foreign.unit, &foreign.owner)] {
        let uri = format!("/v1/business-units/{unit}/outreach-enrollments/{enrollment}");
        for (method, target) in [("GET", uri.clone()), ("POST", format!("{uri}/cancel"))] {
            let response = call(&app.router, method, &target, owner, None).await;
            assert_eq!(response.status, 404, "{}", response.text);
        }
    }
    // Fail after the candidate, enrollment and scheduled message have all been written.
    sqlx::raw_sql(
        "CREATE FUNCTION reject_cancellation() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN RAISE EXCEPTION 'test cancellation failure'; END $$;
         CREATE TRIGGER reject_cancellation AFTER UPDATE ON outreach_messages FOR EACH ROW
         WHEN (NEW.status = 'cancelled') EXECUTE FUNCTION reject_cancellation();",
    )
    .execute(&app.pool)
    .await
    .unwrap();
    let before = testing::snapshot(&app.pool, "candidates").await;
    let failed = call(
        &app.router,
        "PATCH",
        &format!("{root}/candidates/{candidate}"),
        &opened.owner,
        Some(json!({"email":"changed@example.com"})),
    )
    .await;
    assert!(failed.status.is_server_error(), "{}", failed.text);
    assert_eq!(testing::snapshot(&app.pool, "candidates").await, before);
    let failed = call(&app.router, "POST", &cancel, &opened.owner, None).await;
    assert!(failed.status.is_server_error(), "{}", failed.text);
    let after = call(&app.router, "GET", &path, &opened.owner, None).await;
    assert_eq!(after.json(), active);
}

#[tokio::test]
async fn outreach_enrollment_projects_a_candidate_stop_before_dispatch() {
    use ats_core::testing;
    let app = AuthApp::new().await;
    let (opened, _, _, enrollment) = seed_enrollment(&app).await;
    let path = format!(
        "/v1/business-units/{}/outreach-enrollments/{enrollment}",
        opened.unit
    );
    let read = call(&app.router, "GET", &path, &opened.owner, None).await;
    let candidate = read.json()["candidate_id"].as_str().unwrap().to_owned();
    let mut tx = testing::tenant_tx(&app.pool, opened.organization).await;
    testing::execute_plain(&mut tx, &format!(
        "INSERT INTO outreach_candidate_opt_outs (organization_id, business_unit_id, candidate_id, source)
         VALUES ('{}', '{}', '{candidate}', 'keyword')", opened.organization, opened.unit,
    )).await;
    tx.commit().await.unwrap();
    let read = call(&app.router, "GET", &path, &opened.owner, None).await;
    let projected = read.json();
    assert_eq!(projected["status"], "unsubscribed");
    assert!(projected["end_reason"].is_null());
    assert_eq!(projected["timeline"][1]["status"], "cancelled");
    assert_eq!(projected["timeline"][1]["outcome_code"], "unsubscribed");
    let cancel = call(
        &app.router,
        "POST",
        &format!("{path}/cancel"),
        &opened.owner,
        None,
    )
    .await;
    assert_eq!(cancel.status, 409, "{}", cancel.text);
    let stored = testing::snapshot(&app.pool, "outreach_enrollments").await;
    assert!(stored[0].contains(r#""status":"active""#));
}

#[tokio::test]
async fn outreach_enrollment_address_lock_timeout_rolls_back_correction_and_erasure() {
    use ats_core::{messaging::ChannelKind, testing};
    let mut app = AuthApp::new().await;
    app.configure_scheduling(|mut state| {
        state.screening_hash_key = Some(testing::screening_hash_key());
        state.with_lock_timeout(std::time::Duration::from_millis(150))
    });
    let (opened, _, _, enrollment) = seed_enrollment(&app).await;
    let root = format!("/v1/business-units/{}", opened.unit);
    let path = format!("{root}/outreach-enrollments/{enrollment}");
    let current = call(&app.router, "GET", &path, &opened.owner, None)
        .await
        .json();
    let candidate = format!(
        "{root}/candidates/{}",
        current["candidate_id"].as_str().unwrap()
    );
    let phone = "+14155550123";
    let added = call(
        &app.router,
        "PATCH",
        &candidate,
        &opened.owner,
        Some(json!({"phone":phone})),
    )
    .await;
    assert_eq!(added.status, 200, "{}", added.text);
    // Exercise immediate erasure outside the legal hold, not the scheduling path.
    let mut tx = testing::tenant_tx(&app.pool, opened.organization).await;
    testing::execute_plain(
        &mut tx,
        &format!(
            "UPDATE candidates SET last_activity_at = '2000-01-01', retention_until = '2001-01-01'
         WHERE organization_id = '{}'",
            opened.organization
        ),
    )
    .await;
    tx.commit().await.unwrap();
    let tables = [
        "candidates",
        "outreach_enrollments",
        "outreach_messages",
        "audit_logs",
    ];
    let mut before = Vec::new();
    for table in tables {
        before.push(testing::snapshot(&app.pool, table).await);
    }
    for (channel, address) in [
        (ChannelKind::Email, "ada@example.com"),
        (ChannelKind::Whatsapp, phone),
        (ChannelKind::Sms, phone),
    ] {
        let digest =
            testing::screening_hash_key().address_digest(opened.organization, channel, address);
        let key = i64::from_be_bytes(digest[..8].try_into().unwrap());
        let mut held = testing::tenant_tx(&app.pool, opened.organization).await;
        testing::execute_plain(
            &mut held,
            &format!("SELECT pg_advisory_xact_lock({key}::bigint)"),
        )
        .await;
        let corrected = call(
            &app.router,
            "PATCH",
            &candidate,
            &opened.owner,
            Some(json!({"email":"new@example.com"})),
        )
        .await;
        assert_eq!(corrected.status, 503, "{}", corrected.text);
        let erased = call(
            &app.router,
            "POST",
            &format!("{candidate}/erasure"),
            &opened.owner,
            Some(json!({"confirm":true})),
        )
        .await;
        assert_eq!(erased.status, 503, "{}", erased.text);
        held.rollback().await.unwrap();
        for (table, expected) in tables.into_iter().zip(&before) {
            assert_eq!(
                &testing::snapshot(&app.pool, table).await,
                expected,
                "{table}"
            );
        }
    }
}

#[tokio::test]
async fn outreach_enrollment_retention_worker_retries_a_locked_address_without_screening_jobs() {
    use ats_core::privacy::jobs::SweepOrganization;
    use ats_core::{repo, testing};
    use ats_workers::{WorkerSettings, Workers};
    use sqlx::postgres::PgListener;
    use std::time::Duration;

    let mut app = AuthApp::new().await;
    let (opened, _, _, enrollment) = seed_enrollment(&app).await;
    let org = opened.organization;
    let mut tx = testing::tenant_tx(&app.pool, org).await;
    testing::execute_plain(
        &mut tx,
        &format!(
            "UPDATE candidates SET last_activity_at = '2000-01-01', retention_until = '2001-01-01'
         WHERE organization_id = '{org}'"
        ),
    )
    .await;
    tx.commit().await.unwrap();

    let key = testing::screening_hash_key();
    let mut held = testing::tenant_tx(&app.pool, org).await;
    repo::outreach::lock_addresses(&mut held, &key, Some("ada@example.com"), None)
        .await
        .unwrap();
    let pid = testing::backend_pid(&mut held).await;
    let workers = Workers::start_with(
        app.pool.clone(),
        WorkerSettings {
            clock: app.clock.clone(),
            screening_hash_key: Some(key),
            ..WorkerSettings::new(testing::digest_keys())
        },
    )
    .await
    .unwrap();

    // The worker retries a failed attempt. Observe its committed result without polling.
    sqlx::raw_sql(
        "CREATE FUNCTION public.test_sweep_result() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           PERFORM pg_notify('sweep_result', NEW.attempt_number::text || ':' || NEW.state::text);
           RETURN NEW;
         END $$;
         CREATE TRIGGER test_sweep_result AFTER UPDATE OF state ON underway.task_attempt
           FOR EACH ROW WHEN (NEW.task_queue_name = 'privacy.sweep_organization'
                              AND OLD.state IS DISTINCT FROM NEW.state
                              AND NEW.state IN ('failed','succeeded'))
           EXECUTE FUNCTION public.test_sweep_result();",
    )
    .execute(&app.pool)
    .await
    .unwrap();
    let mut listener = PgListener::connect_with(&app.pool).await.unwrap();
    listener.listen("sweep_result").await.unwrap();
    let tables = ["candidates", "outreach_enrollments", "outreach_messages"];
    let mut before = Vec::new();
    for table in tables {
        before.push(testing::snapshot(&app.pool, table).await);
    }
    workers
        .sweep_organization()
        .enqueue(&SweepOrganization {
            organization_id: org.as_uuid(),
        })
        .await
        .unwrap();
    tokio::time::timeout(
        Duration::from_secs(15),
        testing::until_someone_waits_on(&app.pool, pid),
    )
    .await
    .unwrap();
    let result = tokio::time::timeout(Duration::from_secs(15), listener.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result.payload(), "1:failed");
    for (table, expected) in tables.into_iter().zip(&before) {
        assert_eq!(
            &testing::snapshot(&app.pool, table).await,
            expected,
            "{table}"
        );
    }
    // Other workers may audit their own jobs while the sweep is waiting.
    let audit = testing::snapshot(&app.pool, "audit_logs").await;
    assert!(!audit.iter().any(|row| row.contains("retention.anonymized")
        || row.contains("erasure.completed")
        || row.contains("outreach.status_changed")));
    held.rollback().await.unwrap();
    let retry = tokio::time::timeout(Duration::from_secs(120), listener.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(retry.payload(), "2:succeeded");
    workers.shutdown().await.unwrap();
    let path = format!(
        "/v1/business-units/{}/outreach-enrollments/{enrollment}",
        opened.unit
    );
    let read = call(&app.router, "GET", &path, &opened.owner, None).await;
    assert_eq!(read.json()["end_reason"], "candidate_erased");
    app.configure_scheduling(|state| state);
    let ended = call(&app.router, "GET", &path, &opened.owner, None).await;
    assert_eq!(ended.status, 200, "{}", ended.text);
    assert_eq!(ended.json(), read.json());
    let mut before = Vec::new();
    for table in tables.into_iter().chain(["audit_logs"]) {
        before.push(testing::snapshot(&app.pool, table).await);
    }
    let cancel = call(
        &app.router,
        "POST",
        &format!("{path}/cancel"),
        &opened.owner,
        None,
    )
    .await;
    assert_eq!(cancel.status, 409, "{}", cancel.text);
    for (table, expected) in tables.into_iter().chain(["audit_logs"]).zip(before) {
        assert_eq!(
            testing::snapshot(&app.pool, table).await,
            expected,
            "{table}"
        );
    }
}

#[tokio::test]
async fn outreach_enrollment_projects_a_stop_on_a_new_phone_without_claiming_a_step() {
    use ats_core::testing;
    let mut app = AuthApp::new().await;
    let (opened, _, _, enrollment) = seed_enrollment(&app).await;
    let root = format!("/v1/business-units/{}", opened.unit);
    let path = format!("{root}/outreach-enrollments/{enrollment}");
    let read = call(&app.router, "GET", &path, &opened.owner, None).await;
    let candidate = read.json()["candidate_id"].as_str().unwrap().to_owned();
    let phone = "+14155550123";
    let patch = call(
        &app.router,
        "PATCH",
        &format!("{root}/candidates/{candidate}"),
        &opened.owner,
        Some(json!({"phone":phone})),
    )
    .await;
    assert_eq!(patch.status, 200, "{}", patch.text);
    let hash = hex::encode(testing::screening_hash_key().address_digest(
        opened.organization,
        ats_core::messaging::ChannelKind::Sms,
        phone,
    ));
    let mut tx = testing::tenant_tx(&app.pool, opened.organization).await;
    testing::execute_plain(&mut tx, &format!(
        "INSERT INTO outreach_opt_outs (organization_id, business_unit_id, address_kind, address_hash, source, created_at)
         VALUES ('{org}', NULL, 'phone', decode('{hash}', 'hex'), 'link', '2026-12-02 00:00:00+00')",
        org = opened.organization,
    )).await;
    tx.commit().await.unwrap();
    let read = call(&app.router, "GET", &path, &opened.owner, None).await;
    let row = read.json();
    assert_eq!(row["status"], "completed");
    assert_eq!(row["end_reason"], "opted_out_elsewhere");
    assert_eq!(row["ended_at"], "2026-12-02T00:00:00+00:00");
    assert_eq!(row["timeline"][1]["outcome_code"], "opted_out_elsewhere");
    let tables = ["outreach_enrollments", "outreach_messages", "audit_logs"];
    let mut before = Vec::new();
    for table in tables {
        before.push(testing::snapshot(&app.pool, table).await);
    }
    let cancel = call(
        &app.router,
        "POST",
        &format!("{path}/cancel"),
        &opened.owner,
        None,
    )
    .await;
    assert_eq!(cancel.status, 409, "{}", cancel.text);
    assert_eq!(
        call(&app.router, "GET", &path, &opened.owner, None)
            .await
            .json(),
        row
    );
    for (table, expected) in tables.into_iter().zip(before) {
        assert_eq!(
            testing::snapshot(&app.pool, table).await,
            expected,
            "{table}"
        );
    }
    let id = serde_json::from_value(row["candidate_id"].clone()).unwrap();
    app.configure_scheduling(|state| state);
    for uri in [
        path.clone(),
        format!("{root}/candidates/{candidate}/outreach-enrollments"),
        format!("{root}/jobs/{}/prospects", opened.job),
    ] {
        let response = call(&app.router, "GET", &uri, &opened.owner, None).await;
        assert_eq!(response.status, 503, "{uri}: {}", response.text);
    }
    for response in export_responses(&app, &opened, id, "ada@example.com").await {
        assert_eq!(response.status, 503, "{}", response.text);
    }
    let unavailable = call(
        &app.router,
        "POST",
        &format!("{path}/cancel"),
        &opened.owner,
        None,
    )
    .await;
    assert_eq!(unavailable.status, 503, "{}", unavailable.text);
    app.configure_screening();
    assert_eq!(
        call(&app.router, "GET", &path, &opened.owner, None)
            .await
            .json(),
        row
    );
    let prospects = call(
        &app.router,
        "GET",
        &format!("{root}/jobs/{}/prospects", opened.job),
        &opened.owner,
        None,
    )
    .await;
    let prospect = &prospects.json()["items"][0]["enrollment"];
    assert_eq!(prospect["status"], "completed");
    assert!(prospect["next_send_at"].is_null());
    let before = enrollment_exports(&app, &opened, id, "ada@example.com").await;
    for export in &before {
        let history = &export["outreach"]["enrollments"][0];
        for field in ["status", "end_reason", "ended_at"] {
            assert_eq!(history[field], row[field]);
        }
        assert_eq!(history["messages"][0]["status"], "sent");
        assert_eq!(history["messages"][1]["status"], "cancelled");
        assert_eq!(
            history["messages"][1]["outcome_code"],
            "opted_out_elsewhere"
        );
    }
    let mut tx = testing::tenant_tx(&app.pool, opened.organization).await;
    testing::execute_plain(
        &mut tx,
        &format!(
        "WITH ended AS (
            UPDATE outreach_enrollments SET status = 'completed', end_reason = 'opted_out_elsewhere',
                ended_at = '2026-12-02 00:00:00+00'
            WHERE organization_id = '{org}' AND id = '{enrollment}' RETURNING id
         )
         UPDATE outreach_messages SET status = 'cancelled', outcome_code = 'opted_out_elsewhere'
         WHERE organization_id = '{org}' AND enrollment_id IN (SELECT id FROM ended) AND step_index = 1",
        org = opened.organization,
    ),
    )
    .await;
    tx.commit().await.unwrap();
    let after = enrollment_exports(&app, &opened, id, "ada@example.com").await;
    for (before, after) in before.iter().zip(after) {
        assert_eq!(before["outreach"], after["outreach"]);
    }
    app.configure_scheduling(|state| state);
    for response in export_responses(&app, &opened, id, "ada@example.com").await {
        assert_eq!(response.status, 503, "{}", response.text);
    }
}

#[tokio::test]
async fn outreach_enrollment_hidden_stops_have_one_unit_scoped_projection() {
    use ats_core::auth::{OrgRole, permissions::BusinessUnitRole};
    use ats_core::testing;
    let app = AuthApp::new().await;
    let (opened, _, _, enrollment) = seed_enrollment(&app).await;
    let user = testing::insert_user(
        &app.pool,
        opened.organization,
        "recruiter@example.com",
        OrgRole::Member,
        None,
    )
    .await;
    testing::insert_membership(
        &app.pool,
        opened.organization,
        user,
        opened.unit,
        BusinessUnitRole::Recruiter,
    )
    .await;
    let recruiter = common::session_for(&app.pool, opened.organization, user).await;
    let root = format!("/v1/business-units/{}", opened.unit);
    let path = format!("{root}/outreach-enrollments/{enrollment}");
    let read = call(&app.router, "GET", &path, &opened.owner, None).await;
    let candidate = read.json()["candidate_id"].as_str().unwrap().to_owned();
    let list = format!("{root}/candidates/{candidate}/outreach-enrollments");
    let org = opened.organization;
    let mut tx = testing::tenant_tx(&app.pool, org).await;
    testing::execute_plain(
        &mut tx,
        &format!(
            "INSERT INTO outreach_opt_outs (organization_id, address_kind, address_hash, source)
         SELECT organization_id, 'email', email_hash, 'link' FROM outreach_enrollments
         WHERE organization_id = '{org}' AND id = '{enrollment}'"
        ),
    )
    .await;
    tx.commit().await.unwrap();

    let mut unit_projection = None;
    let mut owner_projection = None;
    for stored in ["scheduled", "cancelled", "skipped"] {
        if stored != "scheduled" {
            let mut tx = testing::tenant_tx(&app.pool, org).await;
            testing::execute_plain(&mut tx, &format!(
                "WITH ended AS (
                    UPDATE outreach_enrollments SET status = 'completed', end_reason = 'opted_out_elsewhere',
                        ended_at = (SELECT max(created_at) FROM outreach_opt_outs WHERE organization_id = '{org}')
                    WHERE organization_id = '{org}' AND id = '{enrollment}' RETURNING id
                 )
                 UPDATE outreach_messages SET status = '{stored}', outcome_code = 'opted_out_elsewhere'
                 WHERE organization_id = '{org}' AND enrollment_id IN (SELECT id FROM ended) AND step_index = 1"
            )).await;
            tx.commit().await.unwrap();
        }
        let before = testing::snapshot(&app.pool, "outreach_enrollments").await;
        for (session, reason, status) in [
            (
                &opened.owner,
                "opted_out_elsewhere",
                if stored == "skipped" {
                    "skipped"
                } else {
                    "cancelled"
                },
            ),
            (&recruiter, "recipient_unavailable", "cancelled"),
        ] {
            let read = call(&app.router, "GET", &path, session, None).await;
            assert_eq!(read.status, 200, "{}", read.text);
            let row = read.json();
            assert_eq!(row["status"], "completed");
            assert_eq!(row["end_reason"], reason);
            assert!(row["ended_at"].is_string());
            assert_eq!(row["timeline"][1]["status"], status);
            assert_eq!(row["timeline"][1]["outcome_code"], reason);
            assert_eq!(row["timeline"][0]["status"], "sent");
            let history = call(&app.router, "GET", &list, session, None).await;
            assert_eq!(history.status, 200, "{}", history.text);
            assert_eq!(history.json()["items"], json!([row]));
            let prospects = call(
                &app.router,
                "GET",
                &format!("{root}/jobs/{}/prospects", opened.job),
                session,
                None,
            )
            .await;
            assert_eq!(prospects.status, 200, "{}", prospects.text);
            let prospect = &prospects.json()["items"][0]["enrollment"];
            assert_eq!(prospect["status"], "completed");
            assert!(prospect["next_send_at"].is_null());
            let expected = if session == &recruiter {
                assert!(!read.text.contains("opted_out_elsewhere"));
                &mut unit_projection
            } else {
                &mut owner_projection
            };
            let mut responses = (row, history.json(), prospects.json());
            // Only organization readers may distinguish a skipped claim from a cancellation.
            if session == &opened.owner && stored == "skipped" {
                responses.0["timeline"][1]["status"] = json!("cancelled");
                responses.1["items"][0]["timeline"][1]["status"] = json!("cancelled");
            }
            if let Some(previous) = expected {
                assert_eq!(&responses, previous);
            } else {
                *expected = Some(responses);
            }
        }
        assert_eq!(
            testing::snapshot(&app.pool, "outreach_enrollments").await,
            before
        );
    }
}

#[tokio::test]
async fn outreach_enrollment_constraints_and_tenant_visibility() {
    use ats_core::testing;
    let app = AuthApp::new().await;
    let (opened, prospect, _, enrollment) = seed_enrollment(&app).await;
    let root = format!("/v1/business-units/{}", opened.unit);
    let (foreign, _) = testing::create_organization(&app.pool, "foreign-enrollment").await;
    let mut other = testing::tenant_tx(&app.pool, foreign).await;
    for table in ["outreach_enrollments", "outreach_messages"] {
        assert_eq!(testing::count_rows(&mut other, table).await, 0);
    }
    other.rollback().await.unwrap();
    let dismiss = call(
        &app.router,
        "POST",
        &format!("{root}/prospects/{prospect}/dismiss"),
        &opened.owner,
        None,
    )
    .await;
    assert_eq!(dismiss.status, 409, "{}", dismiss.text);
    let path = format!("{root}/outreach-enrollments/{enrollment}");
    let read = call(&app.router, "GET", &path, &opened.owner, None).await;
    assert_eq!(read.status, 200, "{}", read.text);
    let active = read.json();
    assert_eq!(active["status"], "active");
    assert_eq!(active["timeline"][0]["sender_differs"], false);
    assert!(active["timeline"][1]["send_at"].is_string());
    assert_eq!(active["timeline"][2]["sender_differs"], true);
    assert!(!read.text.contains("reply_sender_hash"));
    assert!(!read.text.contains("provider_message_hash"));
    let candidate = active["candidate_id"].as_str().unwrap();
    let list = call(
        &app.router,
        "GET",
        &format!("{root}/candidates/{candidate}/outreach-enrollments"),
        &opened.owner,
        None,
    )
    .await;
    assert_eq!(list.status, 200, "{}", list.text);
    assert_eq!(list.json()["items"], json!([active]));
    let mut tx = testing::tenant_tx(&app.pool, opened.organization).await;
    for (table, change) in [
        ("outreach_enrollments", "status='unknown'"),
        ("outreach_enrollments", "end_reason='cancelled'"),
        ("outreach_enrollments", "reply_channel='application'"),
        ("outreach_enrollments", "contact_permission='{}'"),
        ("outreach_enrollments", "stop_email_hash=email_hash"),
        ("outreach_messages", "channel='application'"),
        ("outreach_messages", "status='received'"),
        ("outreach_messages", "outcome_code='raw_provider_detail'"),
        (
            "outreach_messages",
            "provider_message_hash=decode('ab','hex')",
        ),
    ] {
        testing::execute_plain(
            &mut tx,
            &format!(
                "DO $$ BEGIN
                UPDATE {table} SET {change} WHERE organization_id = '{}';
                RAISE EXCEPTION 'accepted invalid value';
             EXCEPTION WHEN check_violation THEN NULL; END $$",
                opened.organization
            ),
        )
        .await;
    }
    testing::execute_plain(&mut tx,&format!(
        "DO $$ BEGIN
             INSERT INTO outreach_messages
                 (id,organization_id,business_unit_id,candidate_id,enrollment_id,direction,channel,status,
                  step_id,step_index,provider_message_hash,created_at,updated_at)
             SELECT gen_random_uuid(),organization_id,business_unit_id,candidate_id,enrollment_id,direction,
                    channel,status,step_id,step_index,provider_message_hash,now(),now()
             FROM outreach_messages WHERE organization_id = '{}' AND provider_message_hash IS NOT NULL;
             RAISE EXCEPTION 'duplicate provider digest';
         EXCEPTION WHEN unique_violation THEN NULL; END $$",opened.organization)).await;
    testing::execute_plain(&mut tx,&format!(
        "UPDATE outreach_enrollments SET status='completed', end_reason='candidate_erased', ended_at=now(),
            stop_email_hash=email_hash, stop_hashes_expire_at=now()+interval '180 days',
            email_hash=NULL, email_address=NULL
         WHERE organization_id='{}' AND id='{enrollment}'",opened.organization)).await;
    tx.rollback().await.unwrap();
    let cancel_path = format!("{path}/cancel");
    let cancelled = call(&app.router, "POST", &cancel_path, &opened.owner, None).await;
    assert_eq!(cancelled.status, 200, "{}", cancelled.text);
    assert_eq!(cancelled.json()["status"], "completed");
    assert_eq!(cancelled.json()["end_reason"], "cancelled");
    assert_eq!(cancelled.json()["timeline"][0]["status"], "sent");
    assert_eq!(cancelled.json()["timeline"][1]["status"], "cancelled");
    assert_eq!(
        cancelled.json()["timeline"][1]["outcome_code"],
        "cancelled_by_staff"
    );
    let repeat = call(&app.router, "POST", &cancel_path, &opened.owner, None).await;
    assert_eq!(repeat.status, 409, "{}", repeat.text);
    let historical = call(&app.router, "GET", &path, &opened.owner, None).await;
    assert_eq!(historical.json(), cancelled.json());
    let list = call(
        &app.router,
        "GET",
        &format!("{root}/candidates/{candidate}/outreach-enrollments"),
        &opened.owner,
        None,
    )
    .await;
    assert_eq!(list.json()["items"], json!([cancelled.json()]));
    let rows = testing::snapshot(&app.pool, "audit_logs").await;
    assert_eq!(
        rows.iter()
            .filter(|row| row.contains("outreach.status_changed"))
            .count(),
        1
    );
}

#[tokio::test]
async fn outreach_enrollment_erasure_retains_only_sms_stop_hashes_for_phone_history() {
    use ats_core::{messaging::ChannelKind, testing};
    let app = AuthApp::new().await;
    let (opened, _, _, enrollment) = seed_enrollment(&app).await;
    let org = opened.organization;
    let phone = "+14155550123";
    let digest =
        hex::encode(testing::screening_hash_key().address_digest(org, ChannelKind::Sms, phone));
    let mut tx = testing::tenant_tx(&app.pool, org).await;
    let candidate = ats_core::repo::outreach::enrollment_candidate(
        &mut tx,
        opened.unit,
        ats_core::ids::OutreachEnrollmentId::from_uuid(enrollment),
    )
    .await
    .unwrap()
    .unwrap();
    let at = "2026-12-30T12:00:00Z".parse().unwrap();
    testing::execute_plain(&mut tx, &format!(
        "WITH history AS (
           INSERT INTO outreach_enrollments
             (id, organization_id, business_unit_id, job_id, candidate_id, prospect_id, sequence_id,
              status, end_reason, steps_snapshot, locale, phone_address, phone_hash, contact_permission,
              recipient_country, recipient_timezone, sender_user_id, enrolled_at, ended_at)
           SELECT gen_random_uuid(), organization_id, business_unit_id, job_id, candidate_id, prospect_id,
              sequence_id, 'completed', 'all_steps_sent',
              jsonb_build_array(jsonb_build_object('id',gen_random_uuid(),'channel',channel,'wait_days',0)),
              locale, '{phone}', decode('{digest}','hex'), '{{}}', recipient_country, recipient_timezone,
              sender_user_id, '2026-10-01', '2026-10-02'
           FROM outreach_enrollments CROSS JOIN (VALUES ('sms'), ('whatsapp')) AS channels(channel)
           WHERE organization_id = '{org}' AND id = '{enrollment}' RETURNING *
         )
         INSERT INTO outreach_messages
           (id,organization_id,business_unit_id,candidate_id,enrollment_id,direction,channel,status,
            step_id,step_index,created_at,updated_at)
         SELECT gen_random_uuid(),organization_id,business_unit_id,candidate_id,id,'outbound',
           steps_snapshot->0->>'channel','delivered',(steps_snapshot->0->>'id')::uuid,0,ended_at,ended_at
         FROM history"
    )).await;
    ats_core::repo::outreach::erase(&mut tx, opened.unit, candidate, at)
        .await
        .unwrap();
    testing::execute_plain(&mut tx, &format!(
        "DO $$ BEGIN
           IF NOT EXISTS (SELECT FROM outreach_enrollments WHERE organization_id = '{org}'
              AND steps_snapshot->0->>'channel' = 'sms' AND stop_phone_hash = decode('{digest}','hex')
              AND stop_hashes_expire_at = '2026-12-30 12:00:00+00'::timestamptz + interval '180 days'
              AND ended_at = '2026-10-02' AND end_reason = 'all_steps_sent'
              AND phone_address IS NULL AND phone_hash IS NULL)
           OR NOT EXISTS (SELECT FROM outreach_enrollments WHERE organization_id = '{org}'
              AND steps_snapshot->0->>'channel' = 'whatsapp' AND stop_phone_hash IS NULL
              AND stop_hashes_expire_at IS NULL AND phone_address IS NULL AND phone_hash IS NULL)
           THEN RAISE EXCEPTION 'unexpected phone stop retention'; END IF;
         END $$"
    )).await;
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn outreach_enrollment_erasure_keeps_only_structural_steps_and_stop_hashes() {
    use ats_core::testing;
    let app = AuthApp::new().await;
    let (opened, _, sequence, enrollment) = seed_enrollment(&app).await;
    let path = format!(
        "/v1/business-units/{}/outreach-enrollments/{enrollment}",
        opened.unit
    );
    let active = call(&app.router, "GET", &path, &opened.owner, None)
        .await
        .json();
    let mut tx = testing::tenant_tx(&app.pool, opened.organization).await;
    testing::execute_plain(&mut tx, &format!(
        "WITH enrolled AS (
            UPDATE outreach_enrollments SET
                steps_snapshot = jsonb_build_array(jsonb_build_object(
                    'id', id, 'channel', 'email', 'wait_days', 0, 'subject', 'snapshot canary',
                    'body', 'private canary', 'whatsapp_template', jsonb_build_object('params', 'template canary')))
            WHERE organization_id = '{org}' AND id = '{enrollment}' RETURNING *
         ), stopped AS (
            INSERT INTO outreach_candidate_opt_outs (organization_id, business_unit_id, candidate_id, source)
            SELECT organization_id, business_unit_id, candidate_id, 'link' FROM enrolled
         ), addresses AS (
            INSERT INTO outreach_opt_outs (organization_id, business_unit_id, address_kind, address_hash, source)
            SELECT organization_id, business_unit_id, 'email', email_hash, 'link' FROM enrolled
         )
         UPDATE outreach_messages SET subject = 'subject canary', body = 'private canary'
         WHERE organization_id = '{org}' AND enrollment_id = '{enrollment}'",
        org = opened.organization,
    )).await;
    let reference = ats_core::privacy::registry::CandidateRef {
        business_unit_id: opened.unit,
        candidate_id: serde_json::from_value(active["candidate_id"].clone()).unwrap(),
        at: jiff::Timestamp::now(),
    };
    let provider = ats_core::privacy::registry::PROVIDERS
        .iter()
        .find(|provider| provider.tables().contains(&"outreach_messages"))
        .unwrap();
    provider
        .erase(&mut tx, &reference, &Default::default())
        .await
        .unwrap();
    testing::execute_plain(
        &mut tx,
        &format!(
            "DO $$ BEGIN
                IF NOT EXISTS (SELECT FROM outreach_enrollments WHERE organization_id = '{org}'
                    AND id = '{enrollment}' AND email_hash IS NULL AND stop_email_hash IS NOT NULL
                    AND phone_hash IS NULL AND stop_phone_hash IS NULL
                    AND status = 'completed' AND end_reason = 'candidate_erased'
                    AND email_address IS NULL AND phone_address IS NULL
                    AND stop_hashes_expire_at = ended_at + interval '180 days'
                    AND steps_snapshot = jsonb_build_array(jsonb_build_object('id', id, 'channel', 'email', 'wait_days', 0)))
                OR NOT EXISTS (SELECT FROM outreach_messages WHERE organization_id = '{org}'
                    AND status = 'cancelled' AND outcome_code = 'candidate_erased')
                OR EXISTS (SELECT FROM outreach_candidate_opt_outs WHERE organization_id = '{org}')
                OR NOT EXISTS (SELECT FROM outreach_opt_outs WHERE organization_id = '{org}')
                OR EXISTS (SELECT FROM outreach_messages WHERE organization_id = '{org}'
                    AND (subject IS NOT NULL OR body IS NOT NULL OR provider_message_hash IS NOT NULL OR reply_sender_hash IS NOT NULL))
                OR NOT EXISTS (SELECT FROM outreach_sequences WHERE organization_id = '{org}'
                    AND id = '{sequence}' AND steps->0->>'body' = 'Hello')
                THEN RAISE EXCEPTION 'invalid outreach erasure'; END IF;
             END $$",
            org = opened.organization
        ),
    )
    .await;
    assert_eq!(testing::count_rows(&mut tx, "outreach_messages").await, 3);
    assert_eq!(
        testing::count_rows(&mut tx, "outreach_enrollments").await,
        1
    );
    assert_eq!(testing::count_rows(&mut tx, "job_prospects").await, 1);
    tx.rollback().await.unwrap();
}

#[test]
fn outreach_enrollment_openapi_requires_nullable_fields_and_all_five_operations() {
    let doc: Value = serde_json::from_str(&openapi::to_json()).unwrap();
    let paths = &doc["paths"];
    let unit = "/v1/business-units/{business_unit_id}";
    for (path, method, status) in [
        ("/prospects/{prospect_id}/enrollment-check", "get", "200"),
        ("/prospects/{prospect_id}/enrollments", "post", "201"),
        (
            "/outreach-enrollments/{enrollment_id}/cancel",
            "post",
            "200",
        ),
        ("/outreach-enrollments/{enrollment_id}", "get", "200"),
        (
            "/candidates/{candidate_id}/outreach-enrollments",
            "get",
            "200",
        ),
    ] {
        let operation = &paths[format!("{unit}{path}")][method];
        for code in [status, "403", "404"] {
            assert!(
                operation["responses"][code].is_object(),
                "{method} {path} {code}"
            );
        }
    }
    let enroll = &paths[format!("{unit}/prospects/{{prospect_id}}/enrollments")]["post"];
    for code in ["400", "409", "410", "413", "415", "422"] {
        assert!(
            enroll["responses"][code]["content"]["application/problem+json"]["schema"].is_object()
        );
    }
    let schemas = &doc["components"]["schemas"];
    let timeline = &schemas["OutreachTimelineEntry"];
    for name in ["EnrollmentEndReasonResponse", "MessageOutcomeCodeResponse"] {
        let values = schemas[name]["enum"].as_array().unwrap();
        assert!(values.contains(&json!("recipient_unavailable")));
        assert!(values.contains(&json!("opted_out_elsewhere")));
    }
    assert!(
        timeline["required"]
            .as_array()
            .unwrap()
            .contains(&json!("sender_differs"))
    );
    assert_eq!(timeline["properties"]["sender_differs"]["type"], "boolean");
    assert!(timeline["properties"].get("reply_sender_hash").is_none());
    let conflict = &schemas["EnrollmentConflict"];
    assert!(conflict["allOf"][1]["properties"]["enrollment_id"].is_object());
    assert!(conflict["allOf"][1]["properties"]["recipient"].is_object());
    assert!(conflict["allOf"][1].get("required").is_none());
    for (name, fields) in [
        ("EnrollmentCheck", &["email", "phone", "first_send_at"][..]),
        (
            "OutreachEnrollment",
            &["end_reason", "reply_channel", "replied_at", "ended_at"],
        ),
        (
            "OutreachTimelineEntry",
            &[
                "step_index",
                "subject",
                "body",
                "facts_used",
                "outcome_code",
                "earliest_at",
                "send_at",
                "sent_at",
                "received_at",
            ],
        ),
    ] {
        for field in fields {
            let schema = &schemas[name];
            assert!(
                schema["required"]
                    .as_array()
                    .unwrap()
                    .contains(&json!(field)),
                "{name}.{field}"
            );
            assert!(
                schema["properties"][field].to_string().contains("null"),
                "{name}.{field}"
            );
        }
    }
}
