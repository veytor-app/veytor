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
    assert_eq!(
        step["subject_spans"],
        json!([{"start":6,"end":9,"fact":"full_name"}])
    );
    assert_eq!(step["body_spans"], json!([]));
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
    let app = AuthApp::new().await;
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

    let export = format!(
        "{root}/candidates/{}/export",
        first["candidate_id"].as_str().unwrap()
    );
    let response = call(&app.router, "POST", &export, &opened.owner, None).await;
    assert_eq!(response.status, 200, "{}", response.text);
    let document = response.json();
    assert_eq!(document["spam_clusters"], json!([]));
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
fn outreach_inbound_schema_describes_both_signed_events() {
    let doc: serde_json::Value =
        serde_json::from_str(include_str!("../../../openapi/openapi.json")).unwrap();
    let schema = &doc["paths"]["/v1/webhooks/email/inbound/{adapter}"]["post"]["requestBody"]["content"]
        ["application/json"]["schema"];
    let variants = &doc["components"]["schemas"]["InboundEmailEvent"]["oneOf"];
    assert_eq!(schema["$ref"], "#/components/schemas/InboundEmailEvent");
    for (kind, fields) in [
        (
            "bounce",
            &["original_message_id", "recipient", "permanent"][..],
        ),
        (
            "message",
            &["recipients", "from", "subject", "text", "message_id"][..],
        ),
    ] {
        let variant = variants
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["properties"]["type"]["enum"] == json!([kind]))
            .unwrap();
        let required = variant["required"].as_array().unwrap();
        for field in fields.iter().copied().chain(["type"]) {
            assert!(required.contains(&json!(field)));
        }
        if kind == "message" {
            for field in ["in_reply_to", "auto_submitted", "precedence"] {
                assert!(variant["properties"][field].is_object());
                assert!(!required.contains(&json!(field)));
            }
        }
    }
}

#[tokio::test]
async fn outreach_inbound_requires_a_signature_without_an_origin() {
    use ats_api::app::{AppState, LayerConfig, router};
    use ats_core::outreach::inbound_email::GenericJson;
    use axum::{
        body::Body,
        http::{Request, StatusCode},
    };
    let app = AuthApp::new().await;
    let body = r#"{"type":"bounce","original_message_id":"unknown","recipient":"ada@example.org","permanent":true}"#;
    let valid = "sha256=4ef328e4ae442a46213831fbe8a4cec6828039d545904a9d21462a03f9e5583d";
    let empty = "sha256=554c35d87f4de2fad890043dc755b2361dee818b22241d7198074737ae5dbbbf";
    for secret in [None, Some(""), Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")] {
        let mut state = AppState::new(app.pool.clone(), ats_core::testing::digest_keys());
        state.outreach_inbound = GenericJson::from_lookup(&|_| secret.map(str::to_owned)).unwrap();
        let router = router(state, LayerConfig::default());
        let mut error = None;
        let changed = format!("{}0", &valid[..valid.len() - 1]);
        for (signature, payload) in [
            (None, body),
            (Some(empty), body),
            (Some("sha256=bad"), "{"),
            (Some(&changed), body),
            (Some(&valid[..valid.len() - 1]), body),
            (Some(&valid[7..]), body),
            (Some(valid), "{}"),
            (Some(valid), body),
        ] {
            let mut request = Request::post("/v1/webhooks/email/inbound/generic_json");
            if let Some(signature) = signature {
                request = request.header("X-Veytor-Signature", signature)
            }
            let result = common::send(&router, request.body(Body::from(payload)).unwrap()).await;
            if secret.is_some_and(|s| !s.is_empty()) && signature == Some(valid) && payload == body
            {
                assert_eq!(result.status, StatusCode::OK);
                assert!(result.text.is_empty());
            } else {
                assert_eq!(result.status, StatusCode::UNAUTHORIZED);
                if let Some(prior) = &error {
                    assert_eq!(prior, &result.text)
                }
                error = Some(result.text);
            }
        }
    }
}

#[tokio::test]
async fn outreach_contact_changes_preserve_the_first_schedule_and_reopen_only_the_covered_address()
{
    use ats_core::{
        email::RecordingEmailSender,
        outreach::keys::LinkKeys,
        privacy::notice::Dispatcher,
        repo::outreach::notice::{Backstop, Input, QUEUE},
        testing,
    };
    use std::sync::Arc;
    let app = Box::pin(AuthApp::new()).await;
    let opened = open_job(&app, "notice-edits").await;
    let root = format!("/v1/business-units/{}", opened.unit);
    let uri = format!("{root}/crm/import-profile");
    let mut import = json!({"job_id":opened.job,"full_name":"Ada","phone":"+14155550123"});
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
    let candidate = first["candidate_id"].as_str().unwrap();
    let path = format!("{root}/candidates/{candidate}");
    let input = Input {
        organization_id: opened.organization.as_uuid(),
        candidate_id: candidate.parse().unwrap(),
    };
    let tasks = || async {
        sqlx::query_scalar::<_,i64>("SELECT (extract(epoch FROM created_at+delay)*1000000)::bigint
            FROM underway.task WHERE task_queue_name=$1 AND input->'step_input'=$2 ORDER BY created_at")
            .bind(QUEUE).bind(serde_json::to_value(input).unwrap()).fetch_all(&app.pool).await.unwrap()
    };
    let dismiss = format!(
        "{root}/prospects/{}/dismiss",
        first["prospect"]["id"].as_str().unwrap()
    );
    assert_eq!(
        call(&app.router, "POST", &dismiss, &opened.owner, None)
            .await
            .status,
        200
    );
    let original = tasks().await;
    assert_eq!(original.len(), 1);
    import["email"] = json!("ada@example.org");
    let repeat = call(&app.router, "POST", &uri, &opened.owner, Some(import)).await;
    assert_eq!(repeat.status, 200, "{}", repeat.text);
    assert_eq!(repeat.json()["candidate_id"], candidate);
    assert_eq!(repeat.json()["prospect"]["status"], "dismissed");
    assert_eq!(repeat.json()["prospect"]["id"], first["prospect"]["id"]);
    assert_eq!(
        repeat.json()["prospect"]["candidate"]["privacy_notice"]["due_at"],
        first["prospect"]["candidate"]["privacy_notice"]["due_at"]
    );
    assert_eq!(tasks().await, original);
    assert_eq!(
        first["prospect"]["candidate"]["privacy_notice"]["due_at"],
        ats_core::outreach::notice_deadline(common::start_time()).to_string()
    );
    let sender = Arc::new(RecordingEmailSender::new());
    let mailpit = testing::mailpit::Mailpit::from_env();
    let smtp = ats_core::email::SmtpSender::new(
        &mailpit.smtp_settings(),
        ats_core::email::Mailbox::new("notices@example.org").unwrap(),
    )
    .unwrap();
    let worker_clock = Arc::new(ats_core::ai::ManualClock::new(common::start_time()));
    let worker = Backstop {
        pool: app.pool.clone(),
        clock: worker_clock.clone(),
        email: Some(Dispatcher {
            pool: app.pool.clone(),
            clock: worker_clock.clone(),
            sender: Arc::new(NoticeMail {
                smtp,
                recording: sender.clone(),
            }),
            keys: testing::digest_keys(),
            public_origin: common::ORIGIN.into(),
            trusted_origins: vec![],
            recovery_origin: None,
        }),
        links: LinkKeys::from_lookup(&|name| match name {
            "OUTREACH_LINK_KEY_ID" => Some("k1".into()),
            "OUTREACH_LINK_KEY" => Some("AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=".into()),
            _ => None,
        })
        .unwrap(),
        hash: Some(testing::screening_hash_key()),
        domain: Some("example.org".into()),
        phone: None,
        stages: std::sync::Arc::new(ats_core::queue::NoStageEntry),
    };
    Box::pin(worker.deliver(input)).await.unwrap();
    assert!(sender.sent().is_empty());
    let due = ats_core::outreach::notice_deadline(common::start_time());
    let window = due
        .checked_sub(jiff::SignedDuration::from_hours(168))
        .unwrap();
    worker_clock.set(
        window
            .checked_sub(jiff::SignedDuration::from_secs(1))
            .unwrap(),
    );
    Box::pin(worker.deliver(input)).await.unwrap();
    assert!(sender.sent().is_empty());
    worker_clock.set(window);
    Box::pin(worker.deliver(input)).await.unwrap();
    Box::pin(worker.deliver(input)).await.unwrap();
    assert_eq!(sender.sent().len(), 1);
    let profile = format!("{path}/sourcing-profile");
    let read = || async {
        call(&app.router, "GET", &profile, &opened.owner, None)
            .await
            .json()
    };
    let given = read().await;
    assert_eq!(given["privacy_notice_via"], "notice_email");
    assert_eq!(given["privacy_notice_address_kind"], "email");
    let first_id = sender.sent()[0].message_id.clone();
    check_notice_delivery(
        &mailpit,
        &worker,
        opened.organization,
        &first_id,
        "ada@example.org",
        &given,
    )
    .await;
    for patch in [
        json!({"phone":"+14155550199"}),
        json!({"email":" ADA@EXAMPLE.ORG "}),
    ] {
        let edited = call(&app.router, "PATCH", &path, &opened.owner, Some(patch)).await;
        assert_eq!(edited.status, 200, "{}", edited.text);
        assert_eq!(
            read().await["privacy_notice_address_hash"],
            given["privacy_notice_address_hash"]
        );
    }
    let edited = call(
        &app.router,
        "PATCH",
        &path,
        &opened.owner,
        Some(json!({"email":"new@example.org"})),
    )
    .await;
    assert_eq!(edited.status, 200, "{}", edited.text);
    assert!(read().await["privacy_notice_given_at"].is_null());
    use ats_core::{ids::CandidateId, pipeline::automations};
    let stage_input = Box::pin(stage_for_candidate(
        &app,
        &opened,
        CandidateId::from_uuid(input.candidate_id),
    ))
    .await;
    let stage_sender = RecordingEmailSender::new();
    let keys = testing::digest_keys();
    let delivery = automations::Delivery {
        keys: &keys,
        sender: Some(&stage_sender),
        clock: worker_clock.as_ref(),
        public_origin: Some(common::ORIGIN),
        lock_timeout: std::time::Duration::from_secs(1),
        send_deadline: std::time::Duration::from_secs(5),
        monotonic: &std::time::Instant::now,
    };
    Box::pin(automations::run_transition(
        &app.pool,
        &delivery,
        stage_input,
    ))
    .await
    .unwrap();
    assert!(stage_sender.sent().is_empty());
    Box::pin(worker.deliver(input)).await.unwrap();
    Box::pin(worker.deliver(input)).await.unwrap();
    let replacement = read().await;
    assert_ne!(
        replacement["privacy_notice_address_hash"],
        given["privacy_notice_address_hash"]
    );
    let sent = sender.sent();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].email.to()[0].address(), "ada@example.org");
    assert_eq!(sent[1].email.to()[0].address(), "new@example.org");
    assert_ne!(first_id, sent[1].message_id);
    check_notice_delivery(
        &mailpit,
        &worker,
        opened.organization,
        &sent[1].message_id,
        "new@example.org",
        &replacement,
    )
    .await;

    Box::pin(check_replacement_tasks(&app, &worker)).await;

    let other = open_job(&app, "other-tenant").await;
    let other_uri = format!("/v1/business-units/{}/crm/import-profile", other.unit);
    let imported = call(
        &app.router,
        "POST",
        &other_uri,
        &other.owner,
        Some(json!({"job_id":other.job,"full_name":"Ada","email":"new@example.org"})),
    )
    .await;
    assert_eq!(imported.status, 201, "{}", imported.text);
    let other_id = imported.json()["candidate_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();

    Box::pin(worker.deliver(Input {
        organization_id: other.organization.as_uuid(),
        candidate_id: other_id,
    }))
    .await
    .unwrap();
    let other_profile = format!(
        "/v1/business-units/{}/candidates/{other_id}/sourcing-profile",
        other.unit
    );
    let other_read = || async {
        call(&app.router, "GET", &other_profile, &other.owner, None)
            .await
            .json()
    };
    let other_marker = other_read().await;
    assert_eq!(other_marker["privacy_notice_via"], "notice_email");

    let mut state = ats_api::app::AppState::new(app.pool.clone(), testing::digest_keys());
    state.outreach_keys = worker.links.clone();
    state.screening_hash_key = worker.hash.clone();
    let secret = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    state.outreach_inbound =
        ats_core::outreach::inbound_email::GenericJson::from_lookup(&|_| Some(secret.into()))
            .unwrap();
    let router = ats_api::app::router(state, ats_api::app::LayerConfig::default());
    let bounce = json!({"type":"bounce","original_message_id":sent[1].message_id,"recipient":"new@example.org","permanent":true});
    let message = json!({"type":"message","recipients":["inbound@example.org"],"from":"new@example.org","subject":"reply","text":"hello","message_id":"reply@example.org","in_reply_to":sent[1].message_id});
    let before = read().await;
    let raw = bounce.to_string();
    let empty = testing::relay_signature("", raw.as_bytes());
    let mut refusal = None;
    let before_tasks = tasks().await;
    for disabled in [None, Some("")] {
        let mut state = ats_api::app::AppState::new(app.pool.clone(), testing::digest_keys());
        state.outreach_keys = worker.links.clone();
        state.screening_hash_key = worker.hash.clone();
        state.outreach_inbound =
            ats_core::outreach::inbound_email::GenericJson::from_lookup(&|_| {
                disabled.map(str::to_owned)
            })
            .unwrap();
        let disabled_router = ats_api::app::router(state, ats_api::app::LayerConfig::default());
        for signature in [Some(empty.as_str()), None, Some("sha256=bad")] {
            let mut request = axum::http::Request::post("/v1/webhooks/email/inbound/generic_json");
            if let Some(signature) = signature {
                request = request.header("X-Veytor-Signature", signature);
            }
            let result = common::send(
                &disabled_router,
                request.body(axum::body::Body::from(raw.clone())).unwrap(),
            )
            .await;
            assert_eq!(result.status, 401);
            assert_eq!(
                refusal.get_or_insert_with(|| result.text.clone()),
                &result.text
            );
            assert_eq!(read().await, before);
            assert_eq!(other_read().await, other_marker);
            assert_eq!(tasks().await, before_tasks);
        }
    }
    for (event, signed, status) in [
        (bounce.clone(), false, 401),
        (message, true, 200),
        (
            json!({"recipient":"wrong@example.org", "type":"bounce","original_message_id":sent[1].message_id,"permanent":true}),
            true,
            200,
        ),
        (bounce.clone(), true, 200),
        (bounce, true, 200),
    ] {
        let raw = event.to_string();
        let signature = testing::relay_signature(if signed { secret } else { "" }, raw.as_bytes());
        let request = axum::http::Request::post("/v1/webhooks/email/inbound/generic_json")
            .header("X-Veytor-Signature", signature)
            .body(axum::body::Body::from(raw))
            .unwrap();
        assert_eq!(common::send(&router, request).await.status, status);
        if signed && event["recipient"] == "new@example.org" {
            assert!(read().await["privacy_notice_given_at"].is_null());
        } else {
            assert_eq!(read().await, before);
        }
        assert_eq!(other_read().await, other_marker);
        if event["type"] == "message" {
            Box::pin(automations::run_transition(
                &app.pool,
                &delivery,
                stage_input,
            ))
            .await
            .unwrap();
            let delivered = stage_sender.sent();
            assert_eq!(delivered.len(), 1);
            assert_eq!(delivered[0].email.to()[0].address(), "new@example.org");
        }
    }
}

async fn check_notice_delivery(
    mailpit: &ats_core::testing::mailpit::Mailpit,
    worker: &ats_core::repo::outreach::notice::Backstop,
    org: ats_core::ids::OrganizationId,
    id: &str,
    address: &str,
    profile: &Value,
) {
    let received = mailpit
        .find_by_message_id(id, std::time::Duration::from_secs(10))
        .await;
    assert_eq!(received.header("Message-ID"), [format!("<{id}>")]);
    assert!(received.header("List-Unsubscribe").is_empty());
    assert_eq!(received.to.len(), 1);
    assert_eq!(received.to[0].address, address);
    let digest = worker.hash.as_ref().unwrap().address_digest(
        org,
        ats_core::messaging::ChannelKind::Email,
        &received.to[0].address,
    );
    assert_eq!(profile["privacy_notice_via"], "notice_email");
    assert_eq!(profile["privacy_notice_address_kind"], "email");
    assert_eq!(profile["privacy_notice_address_hash"], hex::encode(digest));
}

struct NoticeMail {
    smtp: ats_core::email::SmtpSender,
    recording: std::sync::Arc<ats_core::email::RecordingEmailSender>,
}

impl ats_core::email::EmailSender for NoticeMail {
    fn send(
        &self,
        email: ats_core::email::OutboundEmail,
    ) -> ats_core::email::BoxFuture<
        '_,
        Result<ats_core::email::SentEmail, ats_core::email::EmailError>,
    > {
        Box::pin(async move {
            let sent = self.smtp.send(email.clone()).await?;
            self.recording.send(email).await?;
            Ok(sent)
        })
    }
}

async fn stage_for_candidate(
    app: &AuthApp,
    opened: &fast_apply::Opened,
    candidate: ats_core::ids::CandidateId,
) -> ats_core::pipeline::automations::StageEntryInput {
    use ats_core::{
        ids::{ApplicationId, JobId, PipelineStageId},
        pipeline::{applications, automations, stages},
        repo::{self, candidates::CreatedBy},
        testing,
    };
    let actor = testing::insert_user(
        &app.pool,
        opened.organization,
        "stage@example.org",
        ats_core::auth::OrgRole::Owner,
        None,
    )
    .await;
    let fixture = testing::pipeline::insert_application(
        &app.pool,
        opened.organization,
        opened.unit,
        candidate,
        actor,
        common::start_time(),
    )
    .await;
    let queue = testing::pipeline::stage_entry_queue(&app.pool).await;
    let mut tx = testing::tenant_tx(&app.pool, opened.organization).await;
    let stage = PipelineStageId::from_uuid(fixture.interview_stage_id);
    let job = JobId::from_uuid(fixture.job_id);
    stages::update(
        &mut tx,
        opened.unit,
        job,
        stage,
        stages::StagePatch {
            name: None,
            after_stage_id: None,
            expected_entry_automations: None,
            entry_automations: Some(vec![stages::Automation::SendCandidateEmail {
                id: uuid::Uuid::new_v4(),
                subject: "Welcome".into(),
                body: "Hello".into(),
            }]),
        },
        common::start_time(),
    )
    .await
    .unwrap();
    applications::move_stage(
        &mut tx,
        opened.unit,
        applications::Move {
            job: None,
            to_stage: stage,
            items: vec![applications::MoveItem {
                application: ApplicationId::from_uuid(fixture.application_id),
                from_stage: PipelineStageId::from_uuid(fixture.applied_stage_id),
                expected_revision: 0,
            }],
            moved_by: CreatedBy::User(actor).into(),
            trace_id: None,
            at: common::start_time(),
            candidate_message_provenance: None,
        },
        &queue,
    )
    .await
    .unwrap();
    let transition = repo::applications::history(&mut tx, opened.unit, job, fixture.application_id)
        .await
        .unwrap()[0]
        .id;
    tx.commit().await.unwrap();
    automations::StageEntryInput {
        organization_id: opened.organization.as_uuid(),
        transition_id: transition.as_uuid(),
    }
}

async fn check_replacement_tasks(
    app: &AuthApp,
    worker: &ats_core::repo::outreach::notice::Backstop,
) {
    use ats_core::{
        ids::CandidateId,
        repo::{
            self,
            outreach::notice::{Input, QUEUE},
        },
        testing,
    };
    use std::sync::Arc;
    let mailpit = testing::mailpit::Mailpit::from_env();
    let smtp = Arc::new(
        ats_core::email::SmtpSender::new(
            &mailpit.smtp_settings(),
            ats_core::email::Mailbox::new("notices@example.org").unwrap(),
        )
        .unwrap(),
    );
    for staff in [true, false] {
        let tenant = open_job(
            app,
            if staff {
                "staff-replacement"
            } else {
                "import-replacement"
            },
        )
        .await;
        let root = format!("/v1/business-units/{}", tenant.unit);
        let uri = format!("{root}/crm/import-profile");
        let mut draft = json!({"job_id":tenant.job,"full_name":"Ada","linkedin_url":"https://www.linkedin.com/in/ada-example"});
        let created = call(
            &app.router,
            "POST",
            &uri,
            &tenant.owner,
            Some(draft.clone()),
        )
        .await;
        assert_eq!(created.status, 201, "{}", created.text);
        let candidate = created.json()["candidate_id"].as_str().unwrap().to_string();
        let input = Input {
            organization_id: tenant.organization.as_uuid(),
            candidate_id: candidate.parse().unwrap(),
        };
        let path = format!("{root}/candidates/{candidate}");
        // Consume the original task as the queue would before invoking the worker.
        let original = sqlx::query_scalar::<_, Value>(
            "DELETE FROM underway.task WHERE task_queue_name=$1 AND input->'step_input'=$2
             AND state='pending' RETURNING input->'step_input'",
        )
        .bind(QUEUE)
        .bind(serde_json::to_value(input).unwrap())
        .fetch_one(&app.pool)
        .await
        .unwrap();
        worker
            .deliver(serde_json::from_value(original).unwrap())
            .await
            .unwrap();

        let get = || async {
            call(&app.router, "GET", &path, &tenant.owner, None)
                .await
                .json()
        };
        let failed = get().await;
        assert_eq!(failed["privacy_notice"]["outcome"], "no_address");
        let due = failed["privacy_notice"]["due_at"].clone();
        let queued = || async {
            sqlx::query_scalar::<_, Value>(
                "SELECT input->'step_input' FROM underway.task
                WHERE task_queue_name=$1 AND input->'step_input'=$2 AND state='pending'
                AND created_at+delay<=clock_timestamp()",
            )
            .bind(QUEUE)
            .bind(serde_json::to_value(input).unwrap())
            .fetch_all(&app.pool)
            .await
            .unwrap()
        };
        assert!(queued().await.is_empty());
        let profile = || async {
            let mut tx = testing::tenant_tx(&app.pool, tenant.organization).await;
            let profile = repo::outreach::profile(
                &mut tx,
                tenant.unit,
                CandidateId::from_uuid(input.candidate_id),
            )
            .await
            .unwrap()
            .unwrap();
            tx.commit().await.unwrap();
            profile
        };
        let original_due = profile().await.due_at.unwrap().as_microsecond();
        let replacement = if staff {
            call(
                &app.router,
                "PATCH",
                &path,
                &tenant.owner,
                Some(json!({"email":"recovered@example.org"})),
            )
            .await
        } else {
            draft["email"] = json!("recovered@example.org");
            call(&app.router, "POST", &uri, &tenant.owner, Some(draft)).await
        };
        assert_eq!(replacement.status, 200, "{}", replacement.text);
        let pending = get().await;
        assert_eq!(pending["privacy_notice"]["status"], "pending");
        assert_eq!(pending["privacy_notice"]["due_at"], due);
        assert_eq!(
            profile().await.due_at.unwrap().as_microsecond(),
            original_due
        );
        assert_eq!(
            original_due,
            due.as_str()
                .unwrap()
                .parse::<jiff::Timestamp>()
                .unwrap()
                .as_microsecond()
        );
        let tasks = queued().await;
        assert_eq!(tasks.len(), 1);
        let queued_input: Input = serde_json::from_value(tasks[0].clone()).unwrap();
        let mut delivery = worker.clone();
        delivery.email.as_mut().unwrap().sender = smtp.clone();
        delivery.deliver(queued_input).await.unwrap();
        let id = testing::system_scalar(&app.pool, &format!(
            "SELECT privacy_notice_backstop->>'send_id' FROM candidate_sourcing_profiles WHERE organization_id='{}' AND candidate_id='{candidate}'",
            tenant.organization
        )).await.unwrap();
        let id = ats_core::outreach::inbound_email::notice_id(
            &worker.links.as_ref().unwrap().current,
            id.parse().unwrap(),
            "example.org",
        );
        let received = mailpit
            .find_by_message_id(&id, std::time::Duration::from_secs(10))
            .await;
        assert_eq!(received.to[0].address, "recovered@example.org");
        assert!(received.header("List-Unsubscribe").is_empty());
        let marker = profile().await;
        assert_eq!(marker.via.as_deref(), Some("notice_email"));
        assert_eq!(marker.address_kind.as_deref(), Some("email"));
        delivery.deliver(queued_input).await.unwrap();
        assert_eq!(profile().await.given_at, marker.given_at);
        assert_eq!(get().await["privacy_notice"]["status"], "sent");
    }
}

#[tokio::test]
async fn outreach_preview_tracks_the_saved_revision_and_utf16_substitutions() {
    let app = AuthApp::new().await;
    let opened = open_job(&app, "preview-revisions").await;
    let root = format!("/v1/business-units/{}", opened.unit);
    let request = json!({
        "name":"Preview","locale":"en-US","steps":[
            {"channel":"email","wait_days":0,"subject":"Hi {first_name}","body":"Hello"},
            {"channel":"whatsapp","wait_days":1,"whatsapp_template":{
                "name":"welcome","language":"en","parameters":["{first_name}","{skill}","{current_company|Us}","{first_name}"]
            }}
        ]
    });
    let created = call(
        &app.router,
        "POST",
        &format!("{root}/jobs/{}/outreach-sequences", opened.job),
        &opened.owner,
        Some(request.clone()),
    )
    .await;
    assert_eq!(created.status, 201, "{}", created.text);
    let created = created.json();
    let path = format!(
        "{root}/outreach-sequences/{}",
        created["id"].as_str().unwrap()
    );
    let prospect = call(
        &app.router,
        "POST",
        &format!("{root}/crm/import-profile"),
        &opened.owner,
        Some(json!({"job_id":opened.job,"full_name":"Ada","email":"ada@example.org"})),
    )
    .await;
    assert_eq!(prospect.status, 201, "{}", prospect.text);
    let preview = || async {
        let result = call(
            &app.router,
            "POST",
            &format!("{path}/preview"),
            &opened.owner,
            Some(json!({"prospect_id":prospect.json()["prospect"]["id"]})),
        )
        .await;
        assert_eq!(result.status, 200, "{}", result.text);
        result.json()
    };
    let initial = preview().await;
    assert_eq!(initial["sequence_updated_at"], created["updated_at"]);
    let mut steps = request["steps"].clone();
    steps[0]["subject"] = json!("🚀{first_name}{first_name}--{first_name}");
    steps[0]["body"] = json!("--{current_title|🚀}--{first_name}--");
    let edited = call(
        &app.router,
        "PATCH",
        &path,
        &opened.owner,
        Some(json!({"steps":steps})),
    )
    .await;
    assert_eq!(edited.status, 200, "{}", edited.text);
    let edited = edited.json();
    let current = preview().await;
    assert_eq!(current["sequence_updated_at"], edited["updated_at"]);
    let time = |row: &Value| {
        row["updated_at"]
            .as_str()
            .unwrap()
            .parse::<jiff::Timestamp>()
            .unwrap()
    };
    assert_eq!(
        time(&edited).as_microsecond(),
        time(&created).as_microsecond() + 1
    );
    let email = &current["steps"][0];
    assert_eq!(email["subject"], "🚀AdaAda--Ada");
    assert_eq!(
        email["subject_spans"],
        json!([
            {"start":2,"end":5,"fact":"full_name"},{"start":5,"end":8,"fact":"full_name"},
            {"start":10,"end":13,"fact":"full_name"}
        ])
    );
    assert_eq!(
        email["body_spans"],
        json!([
            {"start":2,"end":4,"fact":"fallback"},{"start":6,"end":9,"fact":"full_name"}
        ])
    );
    let whatsapp = &current["steps"][1];
    assert_eq!(
        whatsapp["whatsapp_placeholders"],
        json!(["first_name", "skill", "current_company", "first_name"])
    );
    assert_eq!(
        whatsapp["whatsapp_parameters"],
        json!(["Ada", null, "Us", "Ada"])
    );
    assert_eq!(whatsapp["subject_spans"], json!([]));
    assert_eq!(whatsapp["body_spans"], json!([]));
    // Activating a WhatsApp step needs an account (`outreach_template_check`).
    let email_only = call(
        &app.router,
        "PATCH",
        &path,
        &opened.owner,
        Some(json!({"steps":[steps[0]]})),
    )
    .await;
    assert_eq!(email_only.status, 200, "{}", email_only.text);
    let mut previous = email_only.json();
    app.clock.set("2026-11-29T10:00:00Z".parse().unwrap());
    for action in ["activate", "archive"] {
        let changed = call(
            &app.router,
            "POST",
            &format!("{path}/{action}"),
            &opened.owner,
            None,
        )
        .await;
        assert_eq!(changed.status, 200, "{}", changed.text);
        let changed = changed.json();
        assert_eq!(
            time(&changed).as_microsecond(),
            time(&previous).as_microsecond() + 1
        );
        let read = call(&app.router, "GET", &path, &opened.owner, None).await;
        assert_eq!(read.json()["updated_at"], changed["updated_at"]);
        previous = changed;
    }
}

/// An imported candidate with an owed notice and one pending candidate email, and the delivery
/// of its stage entry as the worker runs it.
async fn waiting_stage_email(
    app: &AuthApp,
    slug: &str,
) -> (
    fast_apply::Opened,
    ats_core::ids::CandidateId,
    impl AsyncFn() -> usize,
) {
    use ats_core::{ids::CandidateId, pipeline::automations, testing};
    let opened = open_job(app, slug).await;
    let imported = call(
        &app.router,
        "POST",
        &format!("/v1/business-units/{}/crm/import-profile", opened.unit),
        &opened.owner,
        Some(json!({"job_id":opened.job,"full_name":"Ada","email":"ada@example.org"})),
    )
    .await;
    assert_eq!(imported.status, 201, "{}", imported.text);
    let candidate = CandidateId::from_uuid(
        imported.json()["candidate_id"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap(),
    );
    let input = Box::pin(stage_for_candidate(app, &opened, candidate)).await;
    let pool = app.pool.clone();
    let run = async move || {
        let clock = ats_core::ai::ManualClock::new(common::start_time());
        let keys = testing::digest_keys();
        let sender = ats_core::email::RecordingEmailSender::new();
        let delivery = automations::Delivery {
            keys: &keys,
            sender: Some(&sender),
            clock: &clock,
            public_origin: Some(common::ORIGIN),
            lock_timeout: std::time::Duration::from_secs(1),
            send_deadline: std::time::Duration::from_secs(5),
            monotonic: &std::time::Instant::now,
        };
        Box::pin(automations::run_transition(&pool, &delivery, input))
            .await
            .unwrap();
        // The task ran, as its worker would record it.
        testing::system_execute(
            &pool,
            "DELETE FROM underway.task WHERE task_queue_name = 'pipeline.stage_entry'",
        )
        .await;
        sender.sent().len()
    };
    (opened, candidate, run)
}

/// Pipeline §7.3: a run skipped for a missing notice reads back.
#[tokio::test]
async fn a_stage_email_skipped_for_a_missing_notice_reads_back() {
    use ats_core::{
        privacy::notice::{NoticeOutcome, NoticeState, NoticeStatus},
        repo, testing,
    };
    let app = Box::pin(AuthApp::new()).await;
    let (opened, candidate, run) = Box::pin(waiting_stage_email(&app, "notice-skip")).await;
    let mut tx = testing::tenant_tx(&app.pool, opened.organization).await;
    repo::privacy_notice::put(
        &mut tx,
        opened.unit,
        candidate,
        &NoticeState {
            status: Some(NoticeStatus::Undelivered),
            outcome: Some(NoticeOutcome::ChannelUnavailable),
            due_at: Some(ats_core::outreach::notice_deadline(common::start_time())),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(run().await, 0);

    let root = format!("/v1/business-units/{}", opened.unit);
    let application = testing::system_scalar(
        &app.pool,
        &format!(
            "SELECT id::text FROM applications WHERE candidate_id = '{}'",
            candidate.as_uuid()
        ),
    )
    .await
    .unwrap();
    let uri = format!("{root}/applications/{application}");
    let read = call(&app.router, "GET", &uri, &opened.owner, None).await;
    assert_eq!(read.status, 200, "{}", read.text);
    let run = &read.json()["automation_runs"][0];
    assert_eq!(run["status"], "skipped", "{run}");
    assert_eq!(run["outcome_code"], "notice_not_given", "{run}");
    // A page holds cards without runs, and stays readable after the skip.
    let uri = format!("{root}/candidates/{}/applications", candidate.as_uuid());
    let page = call(&app.router, "GET", &uri, &opened.owner, None).await;
    assert_eq!(page.status, 200, "{}", page.text);
}

/// ADR 0008 §2: the task that a recorded notice wakes has six attempts and the stage timeout.
#[tokio::test]
async fn a_recorded_notice_wakes_the_waiting_stage_email_with_the_stage_retry_policy() {
    let app = Box::pin(AuthApp::new()).await;
    let (opened, candidate, run) = Box::pin(waiting_stage_email(&app, "notice-wake")).await;
    assert_eq!(run().await, 0);

    let recorded = call(
        &app.router,
        "POST",
        &format!(
            "/v1/business-units/{}/candidates/{}/privacy-notice",
            opened.unit,
            candidate.as_uuid()
        ),
        &opened.owner,
        Some(json!({"received_via":"in_person","given_on":"2026-11-30"})),
    )
    .await;
    assert_eq!(recorded.status, 200, "{}", recorded.text);

    // The lock timeout and send deadline of the application set the stage timeout.
    let (attempts, timed): (i32, bool) = sqlx::query_as(
        "SELECT (retry_policy).max_attempts, timeout <> interval '15 minutes'
         FROM underway.task WHERE task_queue_name = 'pipeline.stage_entry'",
    )
    .fetch_one(&app.pool)
    .await
    .unwrap();
    assert_eq!((attempts, timed), (6, true));
    assert_eq!(run().await, 1);
}
