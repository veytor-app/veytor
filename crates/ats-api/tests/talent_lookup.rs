//! `POST …/talent-pool/lookup` (talent pool search spec §7.2a and §9 S1 item 7): an exact lookup
//! by identity key, over the talent pool only, with per-key visibility, no AI, and the limit it
//! shares with the search.

mod common;
#[path = "../../ats-core/tests/talent_world/mod.rs"]
mod talent_world;

use std::sync::Arc;

use ats_core::auth::OrgRole;
use ats_core::auth::permissions::BusinessUnitRole;
use ats_core::candidates::identity::LookupQuery;
use ats_core::country_packs::{CountryCode, Purpose};
use ats_core::extensions::pii::{FieldView, PiiField, PiiMasker, Viewer};
use ats_core::ids::{BusinessUnitId, CandidateId};
use ats_core::privacy::consents::ConsentAction;
use ats_core::testing;
use axum::Router;
use common::team::{Org, assert_problem, org};
use common::{AuthApp, CapturedLogs, TestResponse, call, session_for, start_time};
use serde_json::{Value, json};
use talent_world::{Profile, World};

const EMAIL: &str = "jane.doe@example.test";
const PHONE: &str = "+5511987654321";
const LINKEDIN: &str = "https://www.linkedin.com/in/jane-doe";
const CPF: &str = "529.982.247-25";

/// A Brazilian unit whose pool holds one candidate with every identity key.
async fn holder() -> (AuthApp, Org, World, CandidateId) {
    let app = AuthApp::new().await;
    let acme = org(&app, "acme").await;
    let world = World::attach(
        app.pool.clone(),
        acme.id,
        acme.unit,
        acme.owner,
        start_time(),
    );
    let candidate = world.profile(Profile::default()).await;
    let mut tx = world.raw().await;
    sqlx::query("UPDATE business_units SET country_code = 'BR' WHERE id = $1")
        .bind(acme.unit.as_uuid())
        .execute(&mut *tx)
        .await
        .expect("a Brazilian unit");
    tx.commit().await.expect("commit");
    give_keys(&world, candidate, "cpf", CPF).await;
    (app, acme, world, candidate)
}

/// Gives a candidate every identity key, with `tax_id` of `kind`.
async fn give_keys(world: &World, candidate: CandidateId, kind: &str, tax_id: &str) {
    let digests = LookupQuery::parse(
        tax_id,
        CountryCode::parse("BR").expect("a country"),
        world.org,
        &testing::digest_keys(),
    )
    .tax_id_digests;
    let mut tx = world.raw().await;
    sqlx::query(
        "UPDATE candidates SET email = $2, phone = $3, phone_digest = sha256('x'),
             linkedin_url = $4, tax_id_kind = $5, tax_id_digest = $6 WHERE id = $1",
    )
    .bind(candidate.as_uuid())
    .bind(EMAIL)
    .bind(PHONE)
    .bind(LINKEDIN)
    .bind(kind)
    .bind(digests[0].as_bytes())
    .execute(&mut *tx)
    .await
    .expect("the keys");
    tx.commit().await.expect("commit");
}

async fn lookup_on(router: &Router, acme: &Org, token: &str, key: &str) -> TestResponse {
    let uri = format!(
        "/v1/business-units/{}/talent-pool/lookup",
        acme.unit.as_uuid()
    );
    call(router, "POST", &uri, token, Some(json!({ "key": key }))).await
}

async fn lookup(app: &AuthApp, acme: &Org, key: &str) -> Value {
    let response = lookup_on(&app.router, acme, &acme.owner_token, key).await;
    assert_eq!(response.status, 200, "{}", response.text);
    response.json()
}

async fn count(world: &World, table: &str) -> i64 {
    let mut tx = world.raw().await;
    sqlx::query_scalar(&format!("SELECT count(*) FROM {table}"))
        .fetch_one(&mut *tx)
        .await
        .expect("a count")
}

/// `word` without any UUID or hash in it, also one that is part of a longer name.
fn without_ids(word: &str) -> String {
    let mut kept = String::new();
    let mut rest = word;
    while let Some(first) = rest.chars().next() {
        let run = rest
            .find(|c: char| !(c.is_ascii_hexdigit() || c == '-'))
            .unwrap_or(rest.len());
        let (head, tail) = rest.split_at(run.max(first.len_utf8()));
        if head.chars().filter(char::is_ascii_hexdigit).count() < 32 {
            kept.push_str(head);
        }
        rest = tail;
    }
    kept
}

/// `text` without what holds digits by chance: IDs, hashes, timestamps and durations.
fn without_varying_fields(text: &str) -> String {
    let mut duration_next = false;
    let mut kept = Vec::new();
    let separators = |c: char| c.is_whitespace() || "\"'()[]{},/\\=".contains(c);
    for word in text.split(separators) {
        let word = without_ids(word.trim_matches(':'));
        if word.is_empty() {
            continue;
        }
        let timestamp = word.len() >= 19 && word.as_bytes()[4] == b'-' && word.contains(':');
        let number = word.starts_with(|c: char| c.is_ascii_digit());
        if !(timestamp || (duration_next && number)) {
            kept.push(word.clone());
        }
        duration_next = ["latency", "elapsed", "duration", "_ms"]
            .iter()
            .any(|name| word.contains(name));
    }
    kept.join(" ")
}

#[test]
fn an_id_inside_a_longer_name_is_removed() {
    let id = "0123456789abcdef4321987650247250";
    let uuid = "01234567-89ab-cdef-4321-987650247250";

    let text = format!("CREATE DATABASE \"talvoro_t_{id}\" x-{uuid}.y 4321");

    assert_eq!(
        without_varying_fields(&text),
        "CREATE DATABASE talvoro_t_ x.y 4321"
    );
}

#[tokio::test]
async fn each_key_in_another_written_form_finds_its_holder() {
    let logs = CapturedLogs::default();
    let _guard = logs.install();
    let (app, acme, world, candidate) = holder().await;

    for (typed, kind) in [
        ("  Jane.DOE@Example.TEST ", "email"),
        ("(11) 98765-4321", "phone"),
        (
            "https://br.linkedin.com/in/Jane-Doe/pt/?originalSubdomain=br",
            "linkedin_url",
        ),
        (CPF, "tax_id"),
    ] {
        let body = lookup(&app, &acme, typed).await;

        let kinds = body["key_kinds"].as_array().expect("kinds");
        assert!(kinds.contains(&json!(kind)), "{typed}: {body}");
        let items = body["items"].as_array().expect("items");
        assert_eq!(items.len(), 1, "{typed}: {body}");
        assert_eq!(items[0]["key"], kind);
        assert_eq!(items[0]["candidate"]["id"], candidate.to_string());
        assert_eq!(items[0]["candidate"]["email"], EMAIL);
        assert_eq!(items[0]["candidate"]["masked_fields"], json!([]));
        assert!(items[0]["candidate"].get("tax_id").is_none());
    }

    // No AI, and neither a key nor a digest in what is recorded.
    assert_eq!(count(&world, "ai_scoring_audit_logs").await, 0);
    assert_eq!(count(&world, "talent_query_embeddings").await, 0);
    let mut tx = world.raw().await;
    let rows: Vec<Value> = sqlx::query_scalar(
        "SELECT to_jsonb(a) FROM audit_logs a WHERE action = 'talent_pool.key_looked_up'",
    )
    .fetch_all(&mut *tx)
    .await
    .expect("the rows");
    assert_eq!(rows.len(), 4);
    let recorded = format!("{rows:?}{}", logs.contents()).to_lowercase();
    for secret in [
        "jane.doe",
        "jane-doe",
        // Long enough that no random ID or duration holds them by chance.
        "987654321",
        "98765-4321",
        "529.982.247",
        "52998224725",
        "digest\":",
    ] {
        assert!(!recorded.contains(secret), "{secret}");
    }
    // A part of a key, searched for once the random and numeric fields are gone.
    let stripped = without_varying_fields(&recorded);
    for part in ["98765", "4321", "529982", "529.982", "247-25", "24725"] {
        assert!(!stripped.contains(part), "{part} in {stripped}");
    }
    // The names as words of their own: a logged statement says "does".
    let mut words = stripped.split(|c: char| !c.is_alphanumeric());
    assert!(
        !words.any(|word| word == "jane" || word == "doe"),
        "{stripped}"
    );
    assert!(recorded.contains("key_kinds") && recorded.contains(&candidate.to_string()));
}

#[tokio::test]
async fn a_part_of_a_key_and_a_holder_outside_the_pool_find_nothing() {
    let (app, acme, world, candidate) = holder().await;

    for part in [
        "jane.doe@example",
        "jane.doe",
        "98765-4321",
        "linkedin.com/in/jane",
        "529.982.247",
        "Jane Doe",
    ] {
        assert_eq!(
            lookup(&app, &acme, part).await["items"],
            json!([]),
            "{part}"
        );
    }
    assert_eq!(
        lookup(&app, &acme, "Jane Doe").await["key_kinds"],
        json!([])
    );

    let unheld = lookup(&app, &acme, "nobody@example.test").await;
    world
        .consent(candidate, Purpose::TalentPool, ConsentAction::Withdrawn)
        .await;
    for key in [EMAIL, PHONE, LINKEDIN, CPF] {
        assert_eq!(lookup(&app, &acme, key).await["items"], json!([]), "{key}");
    }
    assert_eq!(lookup(&app, &acme, EMAIL).await, unheld);
}

/// Hides the phone and the profile URL.
#[derive(Debug)]
struct HidesPhoneAndProfile;

impl PiiMasker for HidesPhoneAndProfile {
    fn mask(
        &self,
        _viewer: Viewer<'_>,
        _business_unit: BusinessUnitId,
        field: PiiField,
        value: &str,
    ) -> FieldView {
        match field {
            PiiField::Phone | PiiField::ProfileUrl => FieldView::Masked,
            _ => FieldView::Visible(value.to_owned()),
        }
    }
}

#[tokio::test]
async fn a_key_the_caller_sees_masked_finds_nothing() {
    let (app, acme, _world, _) = holder().await;
    let router = app.router_with_masker(Arc::new(HidesPhoneAndProfile));

    for key in [PHONE, LINKEDIN] {
        let response = lookup_on(&router, &acme, &acme.owner_token, key).await;
        assert_eq!(response.json()["items"], json!([]), "{key}");
    }
    let response = lookup_on(&router, &acme, &acme.owner_token, EMAIL).await;
    let candidate = &response.json()["items"][0]["candidate"];
    assert_eq!(candidate["phone"], Value::Null);
    assert_eq!(candidate["masked_fields"], json!(["phone", "linkedin_url"]));
}

#[tokio::test]
async fn a_short_national_number_is_looked_up() {
    let (app, acme, world, candidate) = holder().await;
    let mut tx = world.raw().await;
    sqlx::query(
        "UPDATE candidates SET phone = '+554321', phone_digest = sha256('y') WHERE id = $1",
    )
    .bind(candidate.as_uuid())
    .execute(&mut *tx)
    .await
    .expect("a short number");
    tx.commit().await.expect("commit");

    let body = lookup(&app, &acme, "4321").await;

    assert_eq!(body["items"][0]["candidate"]["id"], candidate.to_string());
}

#[tokio::test]
async fn only_a_user_with_the_pii_permission_looks_up_a_key_of_a_bounded_length() {
    let (app, acme, _world, _) = holder().await;
    let interviewer = testing::insert_user(
        &app.pool,
        acme.id,
        "interviewer@acme.test",
        OrgRole::Member,
        None,
    )
    .await;
    testing::insert_membership(
        &app.pool,
        acme.id,
        interviewer,
        acme.unit,
        BusinessUnitRole::Interviewer,
    )
    .await;
    let token = session_for(&app.pool, acme.id, interviewer).await;

    let response = lookup_on(&app.router, &acme, &token, EMAIL).await;
    assert_problem(&response, 403, "forbidden");

    // A lookup needs a user principal, like a search: an API key is refused, not unknown.
    let key = call(
        &app.router,
        "POST",
        "/v1/api-keys",
        &acme.owner_token,
        Some(json!({ "name": "CI", "grant": { "role": "admin" } })),
    )
    .await;
    assert_eq!(key.status, 201, "{}", key.text);
    let request = axum::http::Request::post(format!(
        "/v1/business-units/{}/talent-pool/lookup",
        acme.unit.as_uuid()
    ))
    .header(
        "authorization",
        format!("Bearer {}", key.json()["key"].as_str().expect("a key")),
    )
    .header("content-type", "application/json")
    .body(axum::body::Body::from(json!({ "key": EMAIL }).to_string()))
    .expect("a request");
    assert_problem(&common::send(&app.router, request).await, 403, "forbidden");

    for key in [String::new(), "a".repeat(321)] {
        let response = lookup_on(&app.router, &acme, &acme.owner_token, &key).await;
        assert_problem(&response, 422, "validation-failed");
    }
}

#[tokio::test]
async fn lookups_and_searches_share_sixty_a_minute() {
    let (app, acme, _world, _) = holder().await;
    let search = format!(
        "/v1/business-units/{}/talent-pool/search",
        acme.unit.as_uuid()
    );
    for i in 0..60 {
        let response = if i % 2 == 0 {
            lookup_on(&app.router, &acme, &acme.owner_token, EMAIL).await
        } else {
            let body = json!({ "semantic_text": "engineer", "filter": {} });
            call(&app.router, "POST", &search, &acme.owner_token, Some(body)).await
        };
        assert_eq!(response.status, 200, "{i}: {}", response.text);
    }

    let response = lookup_on(&app.router, &acme, &acme.owner_token, EMAIL).await;

    assert_problem(&response, 429, "rate-limited");
    assert!(response.headers.contains_key("retry-after"));
}

#[tokio::test]
async fn a_key_reaches_only_the_holder_of_the_unit_in_the_path() {
    let (app, acme, world, first) = holder().await;
    let unit = testing::create_business_unit(&app.pool, acme.id, "Acme Two").await;
    let there = World::attach(app.pool.clone(), acme.id, unit, acme.owner, start_time());
    let second = there.profile(Profile::default()).await;
    give_keys(&there, second, "cpf", CPF).await;
    let in_second = |key: &'static str| {
        let uri = format!("/v1/business-units/{}/talent-pool/lookup", unit.as_uuid());
        let (app, token) = (&app, &acme.owner_token);
        async move {
            let response = call(
                &app.router,
                "POST",
                &uri,
                token,
                Some(json!({ "key": key })),
            )
            .await;
            assert_eq!(response.status, 200, "{}", response.text);
            response.json()
        }
    };
    // The same keys, a pool candidate in each unit. The phone is typed in full international
    // form, so the second unit's country does not matter.
    for key in [EMAIL, PHONE, LINKEDIN, CPF] {
        for (body, holder) in [
            (lookup(&app, &acme, key).await, first),
            (in_second(key).await, second),
        ] {
            let items = body["items"].as_array().expect("items");
            assert_eq!(items.len(), 1, "{key}: {body}");
            assert_eq!(items[0]["candidate"]["id"], holder.to_string(), "{key}");
        }
    }

    // Held in the other unit alone, a key answers as one that no one holds.
    let mut unheld = Vec::new();
    for key in ["nobody@example.test", "+5511912345678"] {
        unheld.push(lookup(&app, &acme, key).await);
    }
    let mut tx = world.raw().await;
    sqlx::query(
        "UPDATE candidates SET email = 'other@example.test', phone = NULL, phone_digest = NULL,
             linkedin_url = NULL, tax_id_kind = NULL, tax_id_digest = NULL WHERE id = $1",
    )
    .bind(first.as_uuid())
    .execute(&mut *tx)
    .await
    .expect("other keys in the first unit");
    tx.commit().await.expect("commit");
    assert_eq!(lookup(&app, &acme, EMAIL).await, unheld[0]);
    assert_eq!(lookup(&app, &acme, PHONE).await, unheld[1]);
    for key in [LINKEDIN, CPF] {
        assert_eq!(lookup(&app, &acme, key).await["items"], json!([]), "{key}");
    }
}

#[tokio::test]
async fn a_tax_id_of_another_country_finds_its_holder() {
    const SSN: &str = "536-90-4399";
    let (app, acme, world, candidate) = holder().await;
    let mut tx = world.raw().await;
    sqlx::query("UPDATE candidates SET country_code = 'US' WHERE id = $1")
        .bind(candidate.as_uuid())
        .execute(&mut *tx)
        .await
        .expect("a resident of the United States");
    tx.commit().await.expect("commit");
    give_keys(&world, candidate, "ssn", SSN).await;

    let body = lookup(&app, &acme, SSN).await;

    let items = body["items"].as_array().expect("items");
    assert_eq!(items.len(), 1, "{body}");
    assert_eq!(items[0]["key"], "tax_id");
    assert_eq!(items[0]["candidate"]["id"], candidate.to_string());
}
