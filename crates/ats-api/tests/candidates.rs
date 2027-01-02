//! ATS-002 S2: the staff candidate API of consent and privacy spec §7.1 under
//! `/v1/business-units/{business_unit_id}/candidates`.
//!
//! - AC 2: create, list (cursor, `limit` default 50 and at most 100, `include_anonymized`),
//!   read, and update through `BusinessUnitScope` with `candidates.manage` and
//!   `candidates.read`; no `DELETE`; a candidate of another unit is `404`.
//! - AC 3: `retention_until` from the effective profile at creation and on every change of the
//!   last activity or the country of residence (a US unit with an EU-resident candidate keeps
//!   365 days), and after a change of the unit's country.
//! - AC 4: an email is unique per unit among candidates who are not anonymized (`409`); the
//!   same email in two units makes two records.
//! - AC 5 in this build: every role sees every value, `masked_fields` empty, even a
//!   `client_reviewer` membership (the Community masker masks nothing).
//! - AC 1: `privacy_contact_email` on business units, in `PATCH` and in the response.
//! - An anonymized candidate is `410 candidate-anonymized` on `PATCH`, with every PII field
//!   `null` on reads.

mod common;

use std::time::Duration;

use ats_core::auth::OrgRole;
use ats_core::auth::permissions::BusinessUnitRole;
use ats_core::business_units::{self, BusinessUnitDraft};
use ats_core::candidates::{self, CandidateDraft};
use ats_core::country_packs::CountryCode;
use ats_core::ids::{BusinessUnitId, CandidateId, OrganizationId};
use ats_core::repo;
use ats_core::tenancy::TenantTx;
use ats_core::testing;
use serde_json::{Value, json};
use sqlx::PgPool;

use common::{AuthApp, TestResponse, call};

struct Org {
    app: AuthApp,
    id: OrganizationId,
    /// A `US` unit.
    us_unit: BusinessUnitId,
    /// A `DE` unit.
    de_unit: BusinessUnitId,
    owner: String,
}

impl Org {
    async fn new() -> Self {
        Self::with_app(AuthApp::new().await).await
    }

    async fn with_app(app: AuthApp) -> Self {
        common::assert_rls_applies(&app.pool).await;
        let (id, us_unit) = testing::create_organization(&app.pool, "acme").await;
        let de_unit = testing::create_business_unit(&app.pool, id, "Acme Deutschland").await;
        let owner_id =
            testing::insert_user(&app.pool, id, "owner@example.com", OrgRole::Owner, None).await;
        let owner = common::session_for(&app.pool, id, owner_id).await;
        Self {
            app,
            id,
            us_unit,
            de_unit,
            owner,
        }
    }

    /// A member with `role` in `unit`, signed in.
    async fn member(&self, email: &str, unit: BusinessUnitId, role: BusinessUnitRole) -> String {
        let user =
            testing::insert_user(&self.app.pool, self.id, email, OrgRole::Member, None).await;
        testing::insert_membership(&self.app.pool, self.id, user, unit, role).await;
        common::session_for(&self.app.pool, self.id, user).await
    }

    async fn call(
        &self,
        token: &str,
        method: &str,
        uri: &str,
        body: Option<Value>,
    ) -> TestResponse {
        call(&self.app.router, method, uri, token, body).await
    }

    async fn create(&self, unit: BusinessUnitId, body: Value) -> TestResponse {
        self.call(
            &self.owner,
            "POST",
            &format!("/v1/business-units/{unit}/candidates"),
            Some(body),
        )
        .await
    }

    async fn created(&self, unit: BusinessUnitId, body: Value) -> Value {
        let response = self.create(unit, body).await;
        assert_eq!(response.status, 201, "{}", response.text);
        response.json()
    }
}

fn uri(unit: BusinessUnitId, candidate: &Value) -> String {
    format!(
        "/v1/business-units/{unit}/candidates/{}",
        candidate["id"].as_str().unwrap()
    )
}

fn assert_validation(response: &TestResponse, pointer: &str, code: &str) {
    assert_eq!(response.status, 422, "{}", response.text);
    let body = response.json();
    assert_eq!(body["type"], "urn:talvoro:problem:validation-failed");
    assert!(
        body["errors"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["pointer"] == pointer && e["code"] == code),
        "{pointer} {code}: {body}"
    );
}

fn assert_problem(response: &TestResponse, status: u16, slug: &str) {
    assert_eq!(response.status, status, "{}", response.text);
    assert_eq!(
        response.json()["type"],
        format!("urn:talvoro:problem:{slug}"),
        "{}",
        response.text
    );
}

#[tokio::test]
async fn a_candidate_is_created_read_listed_and_updated() {
    let org = Org::new().await;
    let created = org
        .created(
            org.us_unit,
            json!({
                "full_name": "  Ana Souza ",
                "email": " Ana.Souza@Example.COM ",
                "phone": "+5511987654321",
                "country_code": "BR",
                "locale": "pt-BR",
            }),
        )
        .await;
    assert_eq!(created["business_unit_id"], org.us_unit.to_string());
    assert_eq!(created["full_name"], "Ana Souza");
    assert_eq!(created["email"], "ana.souza@example.com");
    assert_eq!(created["phone"], "+5511987654321");
    assert_eq!(created["country_code"], "BR");
    assert_eq!(created["locale"], "pt-BR");
    assert_eq!(created["created_at"], "2026-11-30T10:00:00Z");
    assert_eq!(created["last_activity_at"], "2026-11-30T10:00:00Z");
    // A US unit: the one-year hold.
    assert_eq!(created["retention_until"], "2027-11-30T10:00:00Z");
    assert_eq!(created["anonymized_at"], Value::Null);
    assert_eq!(created["masked_fields"], json!([]));
    assert!(created.get("created_by").is_none(), "{created}");

    let read = org
        .call(&org.owner, "GET", &uri(org.us_unit, &created), None)
        .await;
    assert_eq!(read.status, 200, "{}", read.text);
    assert_eq!(read.json(), created);

    let minimal = org
        .created(
            org.us_unit,
            json!({ "full_name": "Bo", "email": "bo@example.com" }),
        )
        .await;
    assert_eq!(minimal["locale"], "en-US");
    assert_eq!(minimal["phone"], Value::Null);
    assert_eq!(minimal["country_code"], Value::Null);

    let list = org
        .call(
            &org.owner,
            "GET",
            &format!("/v1/business-units/{}/candidates", org.us_unit),
            None,
        )
        .await;
    assert_eq!(list.status, 200, "{}", list.text);
    let list = list.json();
    assert_eq!(list["next_cursor"], Value::Null);
    let ids: Vec<&str> = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids.len(), 2);
    assert!(ids.contains(&created["id"].as_str().unwrap()));

    // A change sets the last activity and recomputes retention.
    org.app.clock.advance(Duration::from_secs(3600));
    let updated = org
        .call(
            &org.owner,
            "PATCH",
            &uri(org.us_unit, &created),
            Some(json!({ "full_name": "Ana Maria Souza", "phone": null, "locale": "en-US" })),
        )
        .await;
    assert_eq!(updated.status, 200, "{}", updated.text);
    let updated = updated.json();
    assert_eq!(updated["full_name"], "Ana Maria Souza");
    assert_eq!(updated["email"], "ana.souza@example.com");
    assert_eq!(updated["phone"], Value::Null);
    assert_eq!(updated["country_code"], "BR");
    assert_eq!(updated["locale"], "en-US");
    assert_eq!(updated["created_at"], "2026-11-30T10:00:00Z");
    assert_eq!(updated["last_activity_at"], "2026-11-30T11:00:00Z");
    assert_eq!(updated["retention_until"], "2027-11-30T11:00:00Z");

    // A request that changes nothing changes neither date.
    org.app.clock.advance(Duration::from_secs(3600));
    for body in [
        json!({}),
        json!({ "full_name": " Ana Maria Souza ", "email": "ANA.SOUZA@example.com" }),
    ] {
        let same = org
            .call(&org.owner, "PATCH", &uri(org.us_unit, &created), Some(body))
            .await;
        assert_eq!(same.status, 200, "{}", same.text);
        assert_eq!(same.json(), updated);
    }

    // There is no DELETE.
    let delete = org
        .call(&org.owner, "DELETE", &uri(org.us_unit, &created), None)
        .await;
    assert_problem(&delete, 405, "method-not-allowed");
}

/// AC 3: a US unit with an EU-resident candidate keeps 365 days; the country of residence and
/// the unit's country both feed the effective profile.
#[tokio::test]
async fn retention_follows_the_effective_profile_of_the_unit_and_the_candidate() {
    let org = Org::new().await;
    let us_with_eu = org
        .created(
            org.us_unit,
            json!({ "full_name": "Eva", "email": "eva@example.com", "country_code": "DE" }),
        )
        .await;
    assert_eq!(us_with_eu["retention_until"], "2027-11-30T10:00:00Z");

    // A DE unit keeps 180 days; a US-resident candidate there brings the US hold.
    let de = org
        .created(
            org.de_unit,
            json!({ "full_name": "Dirk", "email": "dirk@example.com" }),
        )
        .await;
    assert_eq!(de["retention_until"], "2027-05-29T10:00:00Z");
    org.app.clock.advance(Duration::from_secs(3600));
    let moved = org
        .call(
            &org.owner,
            "PATCH",
            &uri(org.de_unit, &de),
            Some(json!({ "country_code": "US" })),
        )
        .await;
    assert_eq!(moved.status, 200, "{}", moved.text);
    assert_eq!(moved.json()["last_activity_at"], "2026-11-30T11:00:00Z");
    assert_eq!(moved.json()["retention_until"], "2027-11-30T11:00:00Z");
    let back = org
        .call(
            &org.owner,
            "PATCH",
            &uri(org.de_unit, &de),
            Some(json!({ "country_code": null })),
        )
        .await;
    assert_eq!(back.json()["retention_until"], "2027-05-29T11:00:00Z");

    // The unit's country changes: its candidates' retention follows; their last activity and
    // the other unit's candidates do not change.
    let unit = org
        .call(
            &org.owner,
            "PATCH",
            &format!("/v1/business-units/{}", org.de_unit),
            Some(json!({ "country_code": "BR" })),
        )
        .await;
    assert_eq!(unit.status, 200, "{}", unit.text);
    let after = org
        .call(&org.owner, "GET", &uri(org.de_unit, &de), None)
        .await
        .json();
    assert_eq!(after["last_activity_at"], "2026-11-30T11:00:00Z");
    assert_eq!(after["retention_until"], "2027-05-29T11:00:00Z");
    let unit = org
        .call(
            &org.owner,
            "PATCH",
            &format!("/v1/business-units/{}", org.de_unit),
            Some(json!({ "country_code": "US" })),
        )
        .await;
    assert_eq!(unit.status, 200, "{}", unit.text);
    let after = org
        .call(&org.owner, "GET", &uri(org.de_unit, &de), None)
        .await
        .json();
    assert_eq!(after["last_activity_at"], "2026-11-30T11:00:00Z");
    assert_eq!(after["retention_until"], "2027-11-30T11:00:00Z");
    let untouched = org
        .call(&org.owner, "GET", &uri(org.us_unit, &us_with_eu), None)
        .await
        .json();
    assert_eq!(untouched, us_with_eu);
}

/// AC 4.
#[tokio::test]
async fn an_email_is_unique_per_unit_and_the_same_person_may_be_in_two_units() {
    let org = Org::new().await;
    let first = org
        .created(
            org.us_unit,
            json!({ "full_name": "Ana", "email": "ana@example.com" }),
        )
        .await;
    let duplicate = org
        .create(
            org.us_unit,
            json!({ "full_name": "Other Ana", "email": "ANA@example.com " }),
        )
        .await;
    assert_problem(&duplicate, 409, "candidate-key-held");
    assert_eq!(
        duplicate.json()["conflicts"],
        json!([{ "key": "email", "candidate_id": first["id"] }])
    );
    assert!(
        !duplicate.text.contains("ana@example.com"),
        "{}",
        duplicate.text
    );

    let other_unit = org
        .created(
            org.de_unit,
            json!({ "full_name": "Ana", "email": "ana@example.com" }),
        )
        .await;
    assert_ne!(other_unit["id"], first["id"]);

    let second = org
        .created(
            org.us_unit,
            json!({ "full_name": "Bo", "email": "bo@example.com" }),
        )
        .await;
    let taken = org
        .call(
            &org.owner,
            "PATCH",
            &uri(org.us_unit, &second),
            Some(json!({ "email": "ana@example.com" })),
        )
        .await;
    assert_problem(&taken, 409, "candidate-key-held");

    // Anonymized: the email is free again in that unit, and the record never changes.
    let first_id = CandidateId::from_uuid(first["id"].as_str().unwrap().parse().unwrap());
    testing::anonymize_candidate(&org.app.pool, first_id, common::start_time()).await;
    org.created(
        org.us_unit,
        json!({ "full_name": "New Ana", "email": "ana@example.com" }),
    )
    .await;
    let gone = org
        .call(
            &org.owner,
            "PATCH",
            &uri(org.us_unit, &first),
            Some(json!({ "full_name": "Back" })),
        )
        .await;
    assert_problem(&gone, 410, "candidate-anonymized");
    let read = org
        .call(&org.owner, "GET", &uri(org.us_unit, &first), None)
        .await
        .json();
    assert_eq!(read["anonymized_at"], "2026-11-30T10:00:00Z");
    for field in ["full_name", "email", "phone"] {
        assert_eq!(read[field], Value::Null, "{read}");
    }
}

#[tokio::test]
async fn invalid_fields_are_reported_with_their_codes() {
    let org = Org::new().await;
    let response = org
        .create(
            org.us_unit,
            json!({
                "full_name": " ",
                "email": "nope",
                "phone": "12ab34",
                "country_code": "XX",
            }),
        )
        .await;
    assert_validation(&response, "/full_name", "full_name.invalid_length");
    assert_validation(&response, "/email", "email.invalid");
    assert_validation(&response, "/phone", "phone.invalid_format");
    assert_validation(&response, "/country_code", "country_code.unknown");
    assert!(!response.text.contains("12ab34"), "{}", response.text);

    for body in [
        json!({ "full_name": "A", "email": "a@example.com", "locale": "fr-FR" }),
        json!({ "full_name": "A", "email": "a@example.com", "business_unit_id": "x" }),
        json!({ "full_name": "A" }),
    ] {
        let response = org.create(org.us_unit, body).await;
        assert_eq!(response.status, 422, "{}", response.text);
    }

    let created = org
        .created(
            org.us_unit,
            json!({ "full_name": "Ana", "email": "ana@example.com" }),
        )
        .await;
    for (body, pointer, code) in [
        (
            json!({ "full_name": "" }),
            "/full_name",
            "full_name.invalid_length",
        ),
        (json!({ "email": "x" }), "/email", "email.invalid"),
        (
            json!({ "phone": "12ab34" }),
            "/phone",
            "phone.invalid_format",
        ),
        (
            json!({ "country_code": "de" }),
            "/country_code",
            "country_code.unknown",
        ),
    ] {
        let response = org
            .call(&org.owner, "PATCH", &uri(org.us_unit, &created), Some(body))
            .await;
        assert_validation(&response, pointer, code);
    }
}

#[tokio::test]
async fn pages_are_newest_first_with_a_cursor_and_a_bounded_limit() {
    let org = Org::new().await;
    let mut ids = Vec::new();
    for n in 0..7 {
        let created = org
            .created(
                org.us_unit,
                json!({ "full_name": format!("Person {n}"), "email": format!("p{n}@example.com") }),
            )
            .await;
        ids.push(created["id"].as_str().unwrap().to_owned());
        org.app.clock.advance(Duration::from_secs(60));
    }
    let anonymized = CandidateId::from_uuid(ids[3].parse().unwrap());
    testing::anonymize_candidate(&org.app.pool, anonymized, common::start_time()).await;
    ids.reverse();

    let base = format!("/v1/business-units/{}/candidates", org.us_unit);
    for (include, expected) in [
        (
            "",
            ids.iter()
                .filter(|id| **id != ids[3])
                .cloned()
                .collect::<Vec<_>>(),
        ),
        ("&include_anonymized=true", ids.clone()),
    ] {
        let mut seen = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let mut page_uri = format!("{base}?limit=3{include}");
            if let Some(cursor) = &cursor {
                page_uri.push_str(&format!("&cursor={cursor}"));
            }
            let page = org.call(&org.owner, "GET", &page_uri, None).await;
            assert_eq!(page.status, 200, "{}", page.text);
            let page = page.json();
            let items = page["items"].as_array().unwrap();
            assert!(items.len() <= 3);
            seen.extend(items.iter().map(|c| c["id"].as_str().unwrap().to_owned()));
            match page["next_cursor"].as_str() {
                Some(next) => cursor = Some(next.to_owned()),
                None => break,
            }
        }
        assert_eq!(seen, expected, "{include}");
    }

    // The default page is 50; 100 is the largest.
    for n in 7..60 {
        org.created(
            org.us_unit,
            json!({ "full_name": "More", "email": format!("m{n}@example.com") }),
        )
        .await;
    }
    let default = org.call(&org.owner, "GET", &base, None).await.json();
    assert_eq!(default["items"].as_array().unwrap().len(), 50);
    assert!(default["next_cursor"].is_string());
    let all = org
        .call(&org.owner, "GET", &format!("{base}?limit=100"), None)
        .await
        .json();
    assert_eq!(all["items"].as_array().unwrap().len(), 59);
    assert_eq!(all["next_cursor"], Value::Null);
    for bad in [
        "?limit=0",
        "?limit=101",
        "?limit=-1",
        "?cursor=not-a-cursor",
        "?limit=x",
    ] {
        let response = org
            .call(&org.owner, "GET", &format!("{base}{bad}"), None)
            .await;
        assert_problem(&response, 400, "malformed-request");
    }
}

#[tokio::test]
async fn members_act_only_where_the_matrix_allows() {
    let org = Org::new().await;
    let created = org
        .created(
            org.us_unit,
            json!({ "full_name": "Ana Souza", "email": "ana@example.com", "phone": "+14155550123" }),
        )
        .await;
    let list = format!("/v1/business-units/{}/candidates", org.us_unit);
    let one = uri(org.us_unit, &created);
    let patch = Some(json!({ "full_name": "Changed" }));

    let recruiter = org
        .member(
            "recruiter@example.com",
            org.us_unit,
            BusinessUnitRole::Recruiter,
        )
        .await;
    let hiring = org
        .member(
            "hiring@example.com",
            org.us_unit,
            BusinessUnitRole::HiringManager,
        )
        .await;
    let interviewer = org
        .member(
            "interviewer@example.com",
            org.us_unit,
            BusinessUnitRole::Interviewer,
        )
        .await;
    let elsewhere = org
        .member(
            "elsewhere@example.com",
            org.de_unit,
            BusinessUnitRole::Recruiter,
        )
        .await;
    // `client_reviewer` cannot be granted in this build; inserted directly, it is inert, so it
    // never sees an unmasked value.
    testing::set_business_unit_state(&org.app.pool, org.us_unit, false, true).await;
    let reviewer = org
        .member(
            "reviewer@example.com",
            org.us_unit,
            BusinessUnitRole::ClientReviewer,
        )
        .await;

    // The recruiter manages; the hiring manager reads.
    let made = org
        .call(
            &recruiter,
            "POST",
            &list,
            Some(json!({ "full_name": "By Recruiter", "email": "r@example.com" })),
        )
        .await;
    assert_eq!(made.status, 201, "{}", made.text);
    assert_eq!(
        org.call(&recruiter, "PATCH", &one, patch.clone())
            .await
            .status,
        200
    );
    for path in [&list, &one] {
        assert_problem(
            &org.call(&reviewer, "GET", path, None).await,
            404,
            "not-found",
        );
    }
    for reader in [&hiring] {
        let listed = org.call(reader, "GET", &list, None).await;
        assert_eq!(listed.status, 200, "{}", listed.text);
        let read = org.call(reader, "GET", &one, None).await;
        assert_eq!(read.status, 200, "{}", read.text);
        let read = read.json();
        assert_eq!(read["full_name"], "Changed");
        assert_eq!(read["email"], "ana@example.com");
        assert_eq!(read["phone"], "+14155550123");
        assert_eq!(read["masked_fields"], json!([]));
        assert_problem(
            &org.call(reader, "PATCH", &one, patch.clone()).await,
            403,
            "forbidden",
        );
        assert_problem(
            &org.call(
                reader,
                "POST",
                &list,
                Some(json!({ "full_name": "X", "email": "x@example.com" })),
            )
            .await,
            403,
            "forbidden",
        );
    }
    // The interviewer reads the unit but not its candidates; a member of another unit reads
    // neither.
    for (token, method, path) in [
        (&interviewer, "GET", &list),
        (&interviewer, "GET", &one),
        (&interviewer, "PATCH", &one),
        (&elsewhere, "GET", &list),
        (&elsewhere, "GET", &one),
    ] {
        let body = (method == "PATCH").then(|| json!({ "full_name": "Y" }));
        assert_problem(&org.call(token, method, path, body).await, 403, "forbidden");
    }

    // A candidate of another unit, through a unit the caller manages, is not there.
    let in_de = org
        .created(
            org.de_unit,
            json!({ "full_name": "Dirk", "email": "dirk@example.com" }),
        )
        .await;
    let crossed = format!(
        "/v1/business-units/{}/candidates/{}",
        org.us_unit,
        in_de["id"].as_str().unwrap()
    );
    for (token, method) in [
        (&org.owner, "GET"),
        (&recruiter, "GET"),
        (&recruiter, "PATCH"),
    ] {
        let body = (method == "PATCH").then(|| json!({ "full_name": "Moved" }));
        assert_problem(
            &org.call(token, method, &crossed, body).await,
            404,
            "not-found",
        );
    }
    // A malformed or unknown candidate ID is not there either.
    for path in [
        format!("{list}/not-a-uuid"),
        format!("{list}/{}", uuid::Uuid::new_v4()),
    ] {
        assert_problem(
            &org.call(&org.owner, "GET", &path, None).await,
            404,
            "not-found",
        );
    }
}

/// AC 1: the unit's privacy contact, in `PATCH` and every unit response.
#[tokio::test]
async fn a_business_unit_has_a_privacy_contact() {
    let org = Org::new().await;
    let path = format!("/v1/business-units/{}", org.us_unit);
    let read = org.call(&org.owner, "GET", &path, None).await.json();
    assert_eq!(read["privacy_contact_email"], Value::Null);

    let set = org
        .call(
            &org.owner,
            "PATCH",
            &path,
            Some(json!({ "privacy_contact_email": " Privacy@Acme.Example " })),
        )
        .await;
    assert_eq!(set.status, 200, "{}", set.text);
    assert_eq!(set.json()["privacy_contact_email"], "privacy@acme.example");
    let listed = org
        .call(&org.owner, "GET", "/v1/business-units", None)
        .await
        .json();
    let unit = listed["business_units"]
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["id"] == org.us_unit.to_string())
        .unwrap()
        .clone();
    assert_eq!(unit["privacy_contact_email"], "privacy@acme.example");

    // A change elsewhere keeps it; `null` removes it; an invalid address is `422`.
    let renamed = org
        .call(
            &org.owner,
            "PATCH",
            &path,
            Some(json!({ "name": "Renamed" })),
        )
        .await;
    assert_eq!(
        renamed.json()["privacy_contact_email"],
        "privacy@acme.example"
    );
    let invalid = org
        .call(
            &org.owner,
            "PATCH",
            &path,
            Some(json!({ "privacy_contact_email": "not an address" })),
        )
        .await;
    assert_validation(
        &invalid,
        "/privacy_contact_email",
        "privacy_contact_email.invalid",
    );
    let cleared = org
        .call(
            &org.owner,
            "PATCH",
            &path,
            Some(json!({ "privacy_contact_email": null })),
        )
        .await;
    assert_eq!(cleared.json()["privacy_contact_email"], Value::Null);
}

// Retention against a concurrent change of the unit's country (consent and privacy spec §6.4:
// changing any input recomputes it). Each test holds one side's transaction open on its own
// connection, as the other handler would, and commits it only once the request under test waits
// on its lock; a request that never waits commits it as soon as it answers. No sleep: the
// database reports the wait.

/// Sends `request` while `held` is open, and commits `held` once the request waits on it (or
/// has answered). Returns the response and whether the request waited.
async fn commit_during(
    pool: &PgPool,
    mut held: TenantTx,
    request: impl Future<Output = TestResponse>,
) -> (TestResponse, bool) {
    let pid = testing::backend_pid(&mut held).await;
    let mut request = std::pin::pin!(request);
    let answered = tokio::select! {
        response = &mut request => Some(response),
        () = testing::until_someone_waits_on(pool, pid) => None,
    };
    held.commit().await.unwrap();
    match answered {
        Some(response) => (response, false),
        None => (request.await, true),
    }
}

/// A write that waited for a number lock must see the phone's release, even when the
/// database's default snapshot would still show the previous holder (ADR 0010 §5).
#[tokio::test]
async fn phone_writes_see_a_release_with_a_repeatable_read_default() {
    let org = Org::with_app(AuthApp::with_repeatable_read(None).await).await;
    let default: String = sqlx::query_scalar("SHOW default_transaction_isolation")
        .fetch_one(&org.app.pool)
        .await
        .unwrap();
    assert_eq!(default, "repeatable read");

    common::assert_candidate_write_isolation(&org.app.pool).await;

    let target = org
        .created(
            org.us_unit,
            json!({ "full_name": "Target", "email": "target@example.com" }),
        )
        .await;
    for (patch, phone) in [(false, "+14155550123"), (true, "+14155550124")] {
        let holder_email = format!("holder-{patch}@example.com");
        let holder = org
            .created(
                org.us_unit,
                json!({ "full_name": "Holder", "email": holder_email, "phone": phone }),
            )
            .await;
        let holder_id = CandidateId::from_uuid(holder["id"].as_str().unwrap().parse().unwrap());
        let mut held = testing::tenant_tx(&org.app.pool, org.id).await;
        let current = repo::candidates::get_for_update(&mut held, org.us_unit, holder_id)
            .await
            .unwrap()
            .unwrap();
        let mut updated = current.fields().unwrap();
        updated.phone = None;
        repo::number_locks::lock(&mut held, &testing::digest_keys(), [phone])
            .await
            .unwrap();
        repo::candidates::update(
            &mut held,
            &ats_core::testing::digest_keys(),
            org.us_unit,
            holder_id,
            &updated,
            common::start_time(),
            current.retention_until,
        )
        .await
        .unwrap()
        .unwrap();
        let (response, waited) = commit_during(&org.app.pool, held, async {
            if patch {
                org.call(
                    &org.owner,
                    "PATCH",
                    &uri(org.us_unit, &target),
                    Some(json!({ "phone": phone })),
                )
                .await
            } else {
                org.create(
                    org.us_unit,
                    json!({ "full_name": "New holder", "phone": phone, "email": "new@example.com" }),
                )
                .await
            }
        })
        .await;
        assert!(waited, "the phone write must wait for the number lock");
        assert_eq!(
            response.status,
            if patch { 200 } else { 201 },
            "{}",
            response.text
        );
        assert_eq!(response.json()["phone"], phone);
    }
    let cleared = org
        .call(
            &org.owner,
            "PATCH",
            &uri(org.us_unit, &target),
            Some(json!({ "phone": null })),
        )
        .await;
    assert_eq!(cleared.status, 200, "{}", cleared.text);
    assert!(cleared.json()["phone"].is_null());
}

/// An open transaction that has done what the unit `PATCH` does when the unit's country
/// becomes `country`: the organization locked, the unit row updated, its candidates' retention
/// recomputed.
async fn unit_country_change(org: &Org, unit: BusinessUnitId, country: &str) -> TenantTx {
    let mut tx = testing::tenant_tx(&org.app.pool, org.id).await;
    repo::organizations::lock(&mut tx).await.unwrap();
    let current = repo::business_units::get(&mut tx, unit)
        .await
        .unwrap()
        .unwrap();
    let valid = business_units::validate(BusinessUnitDraft {
        name: current.name,
        country_code: country.to_owned(),
        tax_id: None,
        currency_code: None,
        distance_unit: None,
        is_external_client: current.is_external_client,
        branding_config: current.branding_config,
        privacy_contact_email: current.privacy_contact_email,
        retention_days: current.retention_days,
        industry_vertical: None,
        company_summary: None,
        website_url: None,
    })
    .unwrap();
    repo::business_units::update(&mut tx, unit, &valid)
        .await
        .unwrap()
        .unwrap();
    repo::candidates::recompute_retention(
        &mut tx,
        unit,
        candidates::retention_days_for(valid.country, valid.retention_days),
    )
    .await
    .unwrap();
    tx
}

/// A candidate created while the unit's country changes from `DE` to `US` gets the `US` date
/// (365 days), whichever commits first.
#[tokio::test]
async fn a_candidate_created_during_a_unit_country_change_gets_the_new_date() {
    let org = Org::new().await;
    let held = unit_country_change(&org, org.de_unit, "US").await;
    let (created, waited) = commit_during(
        &org.app.pool,
        held,
        org.create(
            org.de_unit,
            json!({ "full_name": "Dirk", "email": "dirk@example.com", "phone": "4155550123" }),
        ),
    )
    .await;
    assert_eq!(created.status, 201, "{}", created.text);
    let stored = org
        .call(&org.owner, "GET", &uri(org.de_unit, &created.json()), None)
        .await
        .json();
    assert_eq!(stored["retention_until"], "2027-11-30T10:00:00Z");
    assert_eq!(stored["phone"], "+14155550123");
    assert_eq!(created.json(), stored);
    assert!(waited, "the insert waits for the unit's change");
}

/// A candidate `PATCH` that waits on the unit's recompute (which locked the candidate first)
/// computes its date from the unit's new country.
#[tokio::test]
async fn a_candidate_update_after_a_unit_country_change_gets_the_new_date() {
    let org = Org::new().await;
    let dirk = org
        .created(
            org.de_unit,
            json!({ "full_name": "Dirk", "email": "dirk@example.com" }),
        )
        .await;
    assert_eq!(dirk["retention_until"], "2027-05-29T10:00:00Z");
    let held = unit_country_change(&org, org.de_unit, "US").await;
    org.app.clock.advance(Duration::from_secs(3600));
    let (updated, waited) = commit_during(
        &org.app.pool,
        held,
        org.call(
            &org.owner,
            "PATCH",
            &uri(org.de_unit, &dirk),
            Some(json!({ "full_name": "Dirk Meyer", "phone": "4155550123" })),
        ),
    )
    .await;
    assert_eq!(updated.status, 200, "{}", updated.text);
    assert_eq!(updated.json()["retention_until"], "2027-11-30T11:00:00Z");
    assert_eq!(updated.json()["phone"], "+14155550123");
    let stored = org
        .call(&org.owner, "GET", &uri(org.de_unit, &dirk), None)
        .await
        .json();
    assert_eq!(updated.json(), stored);
    assert!(waited, "the update waits for the unit's change");
}

#[tokio::test]
async fn fallback_tax_ids_follow_the_controller_country_on_create_and_patch() {
    let org = Org::new().await;
    let target = org
        .created(
            org.us_unit,
            json!({ "full_name": "Target", "email": "target@example.com" }),
        )
        .await;
    let held = unit_country_change(&org, org.de_unit, "BR").await;
    let (created, waited) = commit_during(
        &org.app.pool,
        held,
        org.create(
            org.de_unit,
            json!({
                "full_name": "Ana", "tax_id": { "kind": "cpf", "value": CPF },
            }),
        ),
    )
    .await;
    assert!(waited);
    assert_eq!(created.status, 201, "{}", created.text);

    let held = unit_country_change(&org, org.us_unit, "BR").await;
    let (updated, waited) = commit_during(
        &org.app.pool,
        held,
        org.call(
            &org.owner,
            "PATCH",
            &uri(org.us_unit, &target),
            Some(json!({
                "tax_id": { "kind": "cpf", "value": CPF },
            })),
        ),
    )
    .await;
    assert!(waited);
    assert_eq!(updated.status, 200, "{}", updated.text);
}

#[tokio::test]
async fn lost_commit_replies_report_an_unknown_outcome_on_create_patch_and_staff_erasure() {
    let org = Org::new().await;
    let fault = common::team::CommitFault::start(&org.app).await;
    let phone = "+14155550123";
    let mut number = testing::tenant_tx(&org.app.pool, org.id).await;
    repo::number_locks::lock(&mut number, &testing::digest_keys(), [phone])
        .await
        .unwrap();
    let collection = format!("/v1/business-units/{}/candidates", org.us_unit);

    let create = call(
        &fault.router,
        "POST",
        &collection,
        &org.owner,
        Some(json!({ "full_name": "Ana", "phone": phone })),
    );
    let response = lose_commit_reply(&org, &fault, number, create).await;
    assert_problem(&response, 503, "outcome-unknown");
    assert!(!response.headers.contains_key("retry-after"));
    let listed = org.call(&org.owner, "GET", &collection, None).await.json();
    let matches = listed["items"].as_array().unwrap();
    assert_eq!(matches.len(), 1);
    let created = &matches[0];
    assert_eq!(created["phone"], phone);
    let id = CandidateId::from_uuid(created["id"].as_str().unwrap().parse().unwrap());
    let path = uri(org.us_unit, created);
    let erasure_path = format!("{path}/erasure");

    for (method, target, body) in [
        ("PATCH", path.as_str(), json!({ "full_name": "Ana Silva" })),
        ("POST", erasure_path.as_str(), json!({ "confirm": true })),
    ] {
        let mut held = testing::tenant_tx(&org.app.pool, org.id).await;
        repo::candidates::get_for_update(&mut held, org.us_unit, id)
            .await
            .unwrap()
            .unwrap();
        let request = call(&fault.router, method, target, &org.owner, Some(body));
        let response = lose_commit_reply(&org, &fault, held, request).await;
        assert_problem(&response, 503, "outcome-unknown");
        assert!(!response.headers.contains_key("retry-after"));
        let stored = org.call(&org.owner, "GET", &path, None).await.json();
        if method == "PATCH" {
            assert_eq!(stored["full_name"], "Ana Silva");
        } else {
            let rows = testing::snapshot(&org.app.pool, "audit_logs").await;
            assert!(rows.iter().any(|row| row.contains(&id.to_string())
                && (row.contains("erasure.scheduled") || row.contains("erasure.completed"))));
        }
    }
}

/// Arm after extraction has finished, while the write waits on its own lock.
async fn lose_commit_reply(
    org: &Org,
    fault: &common::team::CommitFault,
    mut held: TenantTx,
    request: impl Future<Output = TestResponse>,
) -> TestResponse {
    let pid = testing::backend_pid(&mut held).await;
    let mut request = std::pin::pin!(request);
    tokio::select! {
        response = &mut request => panic!("write answered before the lock was released: {}", response.text),
        () = testing::until_waiters_on(&org.app.pool, pid, 1) => {}
    }
    fault.arm();
    held.commit().await.unwrap();
    let response = request.await;
    assert!(fault.spent());
    response
}

/// A unit country change that waits on a candidate update which moves the candidate to another
/// country still recomputes that candidate's date.
#[tokio::test]
async fn a_unit_country_change_after_a_candidate_update_recomputes_its_date() {
    let org = Org::new().await;
    let dirk = org
        .created(
            org.de_unit,
            json!({ "full_name": "Dirk", "email": "dirk@example.com" }),
        )
        .await;
    let id = CandidateId::from_uuid(dirk["id"].as_str().unwrap().parse().unwrap());

    // What the candidate `PATCH` does when Dirk's country of residence becomes `DE`, still in
    // the `DE` unit: 180 days.
    let mut held = testing::tenant_tx(&org.app.pool, org.id).await;
    repo::candidates::get_for_update(&mut held, org.de_unit, id)
        .await
        .unwrap()
        .unwrap();
    let valid = candidates::validate(
        CandidateDraft {
            full_name: "Dirk".to_owned(),
            email: Some("dirk@example.com".to_owned()),
            phone: None,
            phone_country_code: None,
            tax_id: None,
            linkedin_url: None,
            postal_code: None,
            country_code: Some("DE".to_owned()),
            locale: None,
        },
        &candidates::ValidationContext {
            organization: org.id,
            unit_country: CountryCode::parse("DE").unwrap(),
            keys: &testing::digest_keys(),
        },
    )
    .unwrap();
    let now = common::start_time();
    let de = CountryCode::parse("DE").unwrap();
    let days = candidates::retention_days_for(de, None)(valid.country);
    repo::candidates::update(
        &mut held,
        &ats_core::testing::digest_keys(),
        org.de_unit,
        id,
        &valid,
        now,
        candidates::retention_until(now, days),
    )
    .await
    .unwrap()
    .unwrap();

    let (unit, waited) = commit_during(
        &org.app.pool,
        held,
        org.call(
            &org.owner,
            "PATCH",
            &format!("/v1/business-units/{}", org.de_unit),
            Some(json!({ "country_code": "US" })),
        ),
    )
    .await;
    assert_eq!(unit.status, 200, "{}", unit.text);
    let stored = org
        .call(&org.owner, "GET", &uri(org.de_unit, &dirk), None)
        .await
        .json();
    assert_eq!(stored["country_code"], "DE");
    // A US unit with an EU-resident candidate keeps 365 days (AC 3).
    assert_eq!(stored["retention_until"], "2027-11-30T10:00:00Z");
    assert!(waited, "the unit's change waits for the candidate update");
}

/// A unit `PATCH` that changes only the name, sent while another changes the unit's country from
/// `DE` to `US`, keeps the new country: it reads the unit after the other has committed, so the
/// unit's country and its candidates' dates agree.
#[tokio::test]
async fn a_unit_rename_during_a_unit_country_change_keeps_the_new_country() {
    let org = Org::new().await;
    let dirk = org
        .created(
            org.de_unit,
            json!({ "full_name": "Dirk", "email": "dirk@example.com" }),
        )
        .await;
    assert_eq!(dirk["retention_until"], "2027-05-29T10:00:00Z");
    let held = unit_country_change(&org, org.de_unit, "US").await;
    let unit_path = format!("/v1/business-units/{}", org.de_unit);
    let (renamed, waited) = commit_during(
        &org.app.pool,
        held,
        org.call(
            &org.owner,
            "PATCH",
            &unit_path,
            Some(json!({ "name": "Berlin Office" })),
        ),
    )
    .await;
    assert_eq!(renamed.status, 200, "{}", renamed.text);
    assert_eq!(renamed.json()["name"], "Berlin Office");
    assert_eq!(renamed.json()["country_code"], "US");
    let unit = org.call(&org.owner, "GET", &unit_path, None).await.json();
    assert_eq!(unit, renamed.json());
    let stored = org
        .call(&org.owner, "GET", &uri(org.de_unit, &dirk), None)
        .await
        .json();
    assert_eq!(stored["retention_until"], "2027-11-30T10:00:00Z");
    assert!(waited, "the rename waits for the country change");
}

// ---- ATS-002 I1: the four identity keys (ADR 0010 sections 1 to 3) ----

/// A valid CPF (the check digits are right) and the same number as it is normalized and stored.
const CPF: &str = "390.533.447-05";
const CPF_DIGITS: &str = "39053344705";

fn conflicts(response: &TestResponse) -> Vec<Value> {
    let mut list = response.json()["conflicts"].as_array().unwrap().clone();
    list.sort_by_key(|item| item["key"].as_str().unwrap().to_owned());
    list
}

/// Each key alone creates a candidate, and no key does not.
#[tokio::test]
async fn a_candidate_is_created_with_any_one_key_and_never_with_none() {
    let org = Org::new().await;
    for (key, body) in [
        (
            "email",
            json!({ "full_name": "A", "email": "a@example.com" }),
        ),
        (
            "phone",
            json!({ "full_name": "B", "phone": "+1 (415) 555-0123" }),
        ),
        (
            "linkedin_url",
            json!({ "full_name": "C", "linkedin_url": "http://br.linkedin.com/in/Only-Profile/?x=1" }),
        ),
        (
            "tax_id",
            json!({ "full_name": "D", "country_code": "BR", "tax_id": { "kind": "cpf", "value": CPF } }),
        ),
    ] {
        let created = org.created(org.us_unit, body).await;
        assert_eq!(created["anonymized_at"], Value::Null, "{key}");
        for other in ["email", "phone", "linkedin_url"] {
            if other != key {
                assert_eq!(created[other], Value::Null, "{key} has no {other}");
            }
        }
        match key {
            "phone" => assert_eq!(created["phone"], "+14155550123"),
            "linkedin_url" => assert_eq!(
                created["linkedin_url"],
                "https://www.linkedin.com/in/only-profile"
            ),
            "tax_id" => assert_eq!(created["tax_id"], json!({ "kind": "cpf", "on_file": true })),
            _ => {}
        }
    }
    for body in [
        json!({ "full_name": "Nobody" }),
        json!({ "full_name": "Nobody", "email": null, "phone": null }),
        json!({ "full_name": "Nobody", "country_code": "DE", "locale": "pt-BR" }),
    ] {
        let response = org.create(org.us_unit, body).await;
        assert_validation(&response, "", "candidate.identity_required");
    }
    // A national number needs a country with a calling code.
    let response = org
        .create(
            org.us_unit,
            json!({ "full_name": "E", "phone": "11 98765-4321", "phone_country_code": "AQ" }),
        )
        .await;
    assert_validation(&response, "/phone", "phone.country_required");
    // The country of the number is read from `phone_country_code`, then the candidate's, then
    // the unit's.
    let br = org
        .created(
            org.us_unit,
            json!({ "full_name": "F", "phone": "(11) 98765-4321", "phone_country_code": "BR" }),
        )
        .await;
    assert_eq!(br["phone"], "+5511987654321");
    for (body, pointer, code) in [
        (
            json!({ "full_name": "G", "linkedin_url": "https://www.linkedin.com/company/acme" }),
            "/linkedin_url",
            "linkedin_url.invalid",
        ),
        (
            json!({ "full_name": "G", "country_code": "BR", "tax_id": { "kind": "cpf", "value": "390.533.447-06" } }),
            "/tax_id",
            "tax_id.invalid_checksum",
        ),
        (
            json!({ "full_name": "G", "country_code": "BR", "tax_id": { "kind": "cnpj", "value": CPF } }),
            "/tax_id",
            "tax_id.unsupported_kind",
        ),
    ] {
        assert_validation(&org.create(org.us_unit, body).await, pointer, code);
    }
}

/// Clearing a key is allowed while another remains.
#[tokio::test]
async fn a_key_is_cleared_while_another_remains_and_the_last_one_never_is() {
    let org = Org::new().await;
    let both = org
        .created(
            org.us_unit,
            json!({ "full_name": "Ana", "email": "ana@example.com", "phone": "+14155550123" }),
        )
        .await;
    let path = uri(org.us_unit, &both);
    let cleared = org
        .call(&org.owner, "PATCH", &path, Some(json!({ "email": null })))
        .await;
    assert_eq!(cleared.status, 200, "{}", cleared.text);
    assert_eq!(cleared.json()["email"], Value::Null);
    assert_eq!(cleared.json()["phone"], "+14155550123");
    // A live candidate without an email stays live: it updates and reads as itself.
    let renamed = org
        .call(
            &org.owner,
            "PATCH",
            &path,
            Some(json!({ "full_name": "Ana Souza" })),
        )
        .await;
    assert_eq!(renamed.status, 200, "{}", renamed.text);
    assert_eq!(renamed.json()["full_name"], "Ana Souza");
    assert_eq!(renamed.json()["anonymized_at"], Value::Null);

    for body in [
        json!({ "phone": null }),
        json!({ "phone": null, "email": null }),
    ] {
        let response = org.call(&org.owner, "PATCH", &path, Some(body)).await;
        assert_validation(&response, "", "candidate.identity_required");
    }
    // Nothing changed, and the table's own check was never reached (no `500`).
    let stored = org.call(&org.owner, "GET", &path, None).await.json();
    assert_eq!(stored["phone"], "+14155550123");
    // Adding a key and clearing another in one request is fine.
    let swapped = org
        .call(
            &org.owner,
            "PATCH",
            &path,
            Some(json!({ "phone": null, "linkedin_url": "https://www.linkedin.com/in/ana-souza" })),
        )
        .await;
    assert_eq!(swapped.status, 200, "{}", swapped.text);
    assert_eq!(swapped.json()["phone"], Value::Null);
}

/// The `409` lists every colliding key with its holder, changes nothing, and the same key in
/// another unit is another candidate.
#[tokio::test]
async fn a_conflict_lists_every_colliding_key_and_changes_nothing() {
    let org = Org::new().await;
    let by_email = org
        .created(
            org.us_unit,
            json!({ "full_name": "One", "email": "one@example.com" }),
        )
        .await;
    let by_phone = org
        .created(
            org.us_unit,
            json!({ "full_name": "Two", "phone": "+14155550123" }),
        )
        .await;
    let by_tax_id = org
        .created(
            org.us_unit,
            json!({ "full_name": "Three", "country_code": "BR", "tax_id": { "kind": "cpf", "value": CPF } }),
        )
        .await;
    let by_profile = org
        .created(
            org.us_unit,
            json!({ "full_name": "Four", "linkedin_url": "https://www.linkedin.com/in/four-person" }),
        )
        .await;
    let before = testing::snapshot(&org.app.pool, "candidates").await;

    let response = org
        .create(
            org.us_unit,
            json!({
                "full_name": "Newcomer",
                "email": "ONE@example.com",
                "phone": "(415) 555-0123",
                "phone_country_code": "US",
                "country_code": "BR",
                "tax_id": { "kind": "cpf", "value": CPF_DIGITS },
                "linkedin_url": "https://pt.linkedin.com/in/Four-Person/pt-br",
            }),
        )
        .await;
    assert_problem(&response, 409, "candidate-key-held");
    assert_eq!(
        conflicts(&response),
        vec![
            json!({ "key": "email", "candidate_id": by_email["id"] }),
            json!({ "key": "linkedin_url", "candidate_id": by_profile["id"] }),
            json!({ "key": "phone", "candidate_id": by_phone["id"] }),
            json!({ "key": "tax_id", "candidate_id": by_tax_id["id"] }),
        ]
    );
    for secret in ["one@example.com", "4155550123", CPF_DIGITS, "four-person"] {
        assert!(!response.text.contains(secret), "{}", response.text);
    }
    assert_eq!(testing::snapshot(&org.app.pool, "candidates").await, before);

    // An update that collides on two keys of two candidates lists both, and a candidate does not
    // collide with itself.
    let own = org
        .call(
            &org.owner,
            "PATCH",
            &uri(org.us_unit, &by_email),
            Some(json!({ "full_name": "One Renamed", "email": "one@example.com" })),
        )
        .await;
    assert_eq!(own.status, 200, "{}", own.text);
    let taken = org
        .call(
            &org.owner,
            "PATCH",
            &uri(org.us_unit, &by_email),
            Some(json!({ "phone": "+14155550123", "linkedin_url": "https://www.linkedin.com/in/four-person" })),
        )
        .await;
    assert_problem(&taken, 409, "candidate-key-held");
    assert_eq!(
        conflicts(&taken),
        vec![
            json!({ "key": "linkedin_url", "candidate_id": by_profile["id"] }),
            json!({ "key": "phone", "candidate_id": by_phone["id"] }),
        ]
    );

    // The same keys in another unit make another candidate.
    let elsewhere = org
        .created(
            org.de_unit,
            json!({
                "full_name": "Newcomer",
                "email": "one@example.com",
                "phone": "+14155550123",
                "linkedin_url": "https://www.linkedin.com/in/four-person",
                "country_code": "BR",
                "tax_id": { "kind": "cpf", "value": CPF },
            }),
        )
        .await;
    assert_ne!(elsewhere["id"], by_email["id"]);
    // Anonymized, a candidate releases every key.
    let id = CandidateId::from_uuid(by_phone["id"].as_str().unwrap().parse().unwrap());
    testing::anonymize_candidate(&org.app.pool, id, common::start_time()).await;
    org.created(
        org.us_unit,
        json!({ "full_name": "Again", "phone": "+14155550123" }),
    )
    .await;
}

/// The tax ID is never stored or returned: only its kind and a keyed digest.
#[tokio::test]
async fn a_tax_id_is_never_stored_or_returned() {
    let org = Org::new().await;
    let created = org
        .created(
            org.us_unit,
            json!({ "full_name": "Ana", "country_code": "BR", "tax_id": { "kind": "cpf", "value": CPF } }),
        )
        .await;
    assert_eq!(created["tax_id"], json!({ "kind": "cpf", "on_file": true }));
    let path = uri(org.us_unit, &created);
    let read = org.call(&org.owner, "GET", &path, None).await;
    let list = org
        .call(
            &org.owner,
            "GET",
            &format!("/v1/business-units/{}/candidates", org.us_unit),
            None,
        )
        .await;
    for text in [created.to_string(), read.text.clone(), list.text.clone()] {
        assert!(!text.contains(CPF_DIGITS) && !text.contains(CPF), "{text}");
    }
    for table in ["candidates", "audit_logs"] {
        for row in testing::snapshot(&org.app.pool, table).await {
            assert!(!row.contains(CPF_DIGITS) && !row.contains(CPF), "{row}");
        }
    }
    // A request that does not name the tax ID keeps it; `null` removes it.
    let renamed = org
        .call(
            &org.owner,
            "PATCH",
            &path,
            Some(json!({ "full_name": "Ana Souza" })),
        )
        .await;
    assert_eq!(
        renamed.json()["tax_id"],
        json!({ "kind": "cpf", "on_file": true })
    );
    let dropped = org
        .call(
            &org.owner,
            "PATCH",
            &path,
            Some(json!({ "tax_id": null, "email": "ana@example.com" })),
        )
        .await;
    assert_eq!(dropped.json()["tax_id"], Value::Null);
    // With the tax ID gone, the digest is free again in the unit.
    org.created(
        org.us_unit,
        json!({ "full_name": "Bo", "country_code": "BR", "tax_id": { "kind": "cpf", "value": CPF } }),
    )
    .await;
}

/// A masker like the Enterprise one for any viewer: every key but the name is masked.
#[derive(Debug)]
struct MaskEveryKey;

impl ats_core::extensions::pii::PiiMasker for MaskEveryKey {
    fn mask(
        &self,
        _viewer: ats_core::extensions::pii::Viewer<'_>,
        _business_unit: BusinessUnitId,
        field: ats_core::extensions::pii::PiiField,
        value: &str,
    ) -> ats_core::extensions::pii::FieldView {
        use ats_core::extensions::pii::{FieldView, PiiField};
        match field {
            PiiField::FullName => FieldView::Visible(value.to_owned()),
            _ => FieldView::Masked,
        }
    }
}

/// A caller who may not see a key learns nothing from a `409`: `conflicts` is empty, on the
/// read-then-write path and on the unique-index backstop alike. Use an authorized writer
/// with a masking policy here. The Enterprise masking suite separately checks the client
/// reviewer's write rejection.
#[tokio::test]
async fn a_masked_caller_gets_the_same_409_with_no_conflicts_on_both_paths() {
    let org = Org::new().await;
    let holder = org
        .created(
            org.us_unit,
            json!({ "full_name": "Holder", "email": "held@example.com", "phone": "+14155550123" }),
        )
        .await;
    let masked = org
        .app
        .router_with_masker(std::sync::Arc::new(MaskEveryKey));
    let post = |body: Value| {
        let masked = masked.clone();
        let owner = org.owner.clone();
        let unit = org.us_unit;
        async move {
            call(
                &masked,
                "POST",
                &format!("/v1/business-units/{unit}/candidates"),
                &owner,
                Some(body),
            )
            .await
        }
    };
    // Read-then-write: the keys collide, and the answer names nothing.
    let read_path = post(
        json!({ "full_name": "Newcomer", "email": "held@example.com", "phone": "+14155550123" }),
    )
    .await;
    assert_problem(&read_path, 409, "candidate-key-held");
    assert_eq!(read_path.json()["conflicts"], json!([]));
    assert!(!read_path.text.contains(holder["id"].as_str().unwrap()));
    // The caller sees the candidate's name and nothing else of it.
    let seen = call(&masked, "GET", &uri(org.us_unit, &holder), &org.owner, None)
        .await
        .json();
    assert_eq!(seen["email"], Value::Null);
    assert_eq!(seen["phone"], Value::Null);
    assert_eq!(
        seen["masked_fields"],
        json!([
            "email",
            "phone",
            "tax_id",
            "linkedin_url",
            "postal_code",
            "job_preferences"
        ])
    );

    // The unique-index backstop: another transaction holds the same email uncommitted, so the
    // request passes the read, waits on the index, and loses when the other commits.
    let mut held = testing::tenant_tx(&org.app.pool, org.id).await;
    let drafted = candidates::validate(
        CandidateDraft {
            full_name: "Racer".to_owned(),
            email: Some("race@example.com".to_owned()),
            phone: None,
            phone_country_code: None,
            tax_id: None,
            linkedin_url: None,
            postal_code: None,
            country_code: None,
            locale: None,
        },
        &candidates::ValidationContext {
            organization: org.id,
            unit_country: CountryCode::parse("US").unwrap(),
            keys: &testing::digest_keys(),
        },
    )
    .unwrap();
    repo::candidates::create(
        &mut held,
        &ats_core::testing::digest_keys(),
        org.us_unit,
        CandidateId::new(),
        &drafted,
        repo::candidates::CreatedBy::User(ats_core::ids::UserId::new()),
        common::start_time(),
        common::start_time(),
    )
    .await
    .unwrap();
    let (lost, waited) = commit_during(
        &org.app.pool,
        held,
        post(json!({ "full_name": "Loser", "email": "race@example.com" })),
    )
    .await;
    assert!(waited, "the write waits on the unique index");
    assert_problem(&lost, 409, "candidate-key-held");
    assert_eq!(lost.json()["conflicts"], json!([]));

    // The same race for an unmasked caller lists the holder it can see.
    let mut held = testing::tenant_tx(&org.app.pool, org.id).await;
    let drafted = ValidCandidateAlias::second(&org);
    repo::candidates::create(
        &mut held,
        &ats_core::testing::digest_keys(),
        org.us_unit,
        CandidateId::new(),
        &drafted,
        repo::candidates::CreatedBy::User(ats_core::ids::UserId::new()),
        common::start_time(),
        common::start_time(),
    )
    .await
    .unwrap();
    let (lost, waited) = commit_during(
        &org.app.pool,
        held,
        org.create(
            org.us_unit,
            json!({ "full_name": "Loser", "email": "second@example.com" }),
        ),
    )
    .await;
    assert!(waited);
    assert_problem(&lost, 409, "candidate-key-held");
    let list = lost.json()["conflicts"].as_array().unwrap().clone();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["key"], "email");
}

struct ValidCandidateAlias;

impl ValidCandidateAlias {
    fn second(org: &Org) -> candidates::ValidCandidate {
        candidates::validate(
            CandidateDraft {
                full_name: "Racer Two".to_owned(),
                email: Some("second@example.com".to_owned()),
                phone: None,
                phone_country_code: None,
                tax_id: None,
                linkedin_url: None,
                postal_code: None,
                country_code: None,
                locale: None,
            },
            &candidates::ValidationContext {
                organization: org.id,
                unit_country: CountryCode::parse("US").unwrap(),
                keys: &testing::digest_keys(),
            },
        )
        .unwrap()
    }
}

/// Two creates with the same phone at the same moment make one candidate; the loser gets `409`.
#[tokio::test]
async fn two_concurrent_creates_with_one_phone_make_one_candidate() {
    let org = Org::new().await;
    let create = |name: &'static str| {
        org.create(
            org.us_unit,
            json!({ "full_name": name, "phone": "+14155550123" }),
        )
    };
    let (a, b) = tokio::join!(create("First"), create("Second"));
    let mut statuses = [a.status, b.status];
    statuses.sort_unstable();
    assert_eq!(statuses, [201, 409], "{} {}", a.text, b.text);
    let loser = if a.status == 409 { &a } else { &b };
    assert_problem(loser, 409, "candidate-key-held");
    let winner = if a.status == 201 { &a } else { &b };
    assert_eq!(
        conflicts(loser),
        vec![json!({ "key": "phone", "candidate_id": winner.json()["id"] })]
    );
    let rows = testing::snapshot(&org.app.pool, "candidates").await;
    assert_eq!(rows.len(), 1, "{rows:?}");
}

/// An email, a phone or a tax ID change is audited by kind and change, never by value.
#[tokio::test]
async fn a_change_of_a_contact_key_writes_one_audit_row_without_the_value() {
    let org = Org::new().await;
    let created = org
        .created(
            org.us_unit,
            json!({ "full_name": "Ana", "email": "ana@example.com" }),
        )
        .await;
    let path = uri(org.us_unit, &created);
    for body in [
        json!({ "phone": "+14155550123" }),
        json!({ "phone": "+14155550199" }),
        json!({ "email": "ana.new@example.com" }),
        json!({ "email": null }),
        json!({ "full_name": "Ana Souza" }),
    ] {
        let response = org.call(&org.owner, "PATCH", &path, Some(body)).await;
        assert_eq!(response.status, 200, "{}", response.text);
    }
    let rows: Vec<String> = testing::snapshot(&org.app.pool, "audit_logs")
        .await
        .into_iter()
        .filter(|row| row.contains("candidate.contact_key_changed"))
        .collect();
    let mut changes: Vec<(String, String)> = rows
        .iter()
        .map(|row| {
            let key = |name: &str| {
                let after = row.split(&format!("\"{name}\": \"")).nth(1).unwrap();
                after.split('"').next().unwrap().to_owned()
            };
            (key("key"), key("change"))
        })
        .collect();
    changes.sort();
    let expected: Vec<(&str, &str)> = vec![
        ("email", "added"),
        ("email", "changed"),
        ("email", "cleared"),
        ("phone", "added"),
        ("phone", "changed"),
    ];
    // The creation added the email; each later write changed what its body names.
    let expected: Vec<(String, String)> = expected
        .into_iter()
        .map(|(a, b)| (a.to_owned(), b.to_owned()))
        .collect();
    assert_eq!(changes, expected, "{rows:?}");
    for row in &rows {
        for value in [
            "ana@example.com",
            "ana.new@example.com",
            "4155550123",
            "4155550199",
        ] {
            assert!(!row.contains(value), "{value} in {row}");
        }
    }
}

/// Both authenticated writers preserve the outcome of an informational email even when the
/// audit trail refuses it. The sweep writes the outcome without another delivery attempt.
#[tokio::test]
async fn key_change_delivery_outcomes_survive_an_audit_write_failure() {
    use ats_core::email::{EmailError, EmailSender, OutboundEmail, SentEmail};
    use ats_core::privacy::jobs::{self, RecoverKeyNotices};
    use axum::{body::Body, http::Request};
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct RecordingSender(Mutex<Vec<(String, String)>>);

    impl EmailSender for RecordingSender {
        fn send(
            &self,
            message: OutboundEmail,
        ) -> Pin<Box<dyn Future<Output = Result<SentEmail, EmailError>> + Send + '_>> {
            Box::pin(async move {
                self.0.lock().unwrap().push((
                    message.subject().to_owned(),
                    message.to()[0].address().to_owned(),
                ));
                Ok(SentEmail {
                    message_id: "accepted@example.com".to_owned(),
                })
            })
        }
    }

    let sender = Arc::new(RecordingSender::default());
    let org = Org::with_app(AuthApp::with_email(sender.clone()).await).await;
    let candidate = org
        .created(
            org.us_unit,
            json!({ "full_name": "Ana", "email": "old@example.com", "phone": "+14155550123" }),
        )
        .await;
    let phone_only = org
        .created(
            org.us_unit,
            json!({ "full_name": "Bo", "phone": "+14155550124" }),
        )
        .await;
    org.app.background.idle().await;
    sender.0.lock().unwrap().clear();

    let key = org
        .call(
            &org.owner,
            "POST",
            "/v1/api-keys",
            Some(json!({ "name": "Candidate updates", "grant": { "role": "admin" } })),
        )
        .await;
    assert_eq!(key.status, 201, "{}", key.text);
    let key = key.json();
    let key_id = key["api_key"]["id"].as_str().unwrap();
    let bearer = format!("Bearer {}", key["key"].as_str().unwrap());
    let key_patch = |candidate_path: String, phone: &'static str| {
        let request = Request::builder()
            .method("PATCH")
            .uri(candidate_path)
            .header("authorization", &bearer)
            .header("content-type", "application/json")
            .body(Body::from(json!({ "phone": phone }).to_string()))
            .unwrap();
        common::send(&org.app.router, common::from_peer(request, common::PEER))
    };

    sqlx::raw_sql(
        "CREATE FUNCTION refuse_key_notice_audit() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN RAISE EXCEPTION 'test audit failure'; END $$;
         CREATE TRIGGER refuse_key_notice_audit BEFORE INSERT ON audit_logs FOR EACH ROW
           WHEN (NEW.action = 'key_notice.sent') EXECUTE FUNCTION refuse_key_notice_audit();",
    )
    .execute(&org.app.pool)
    .await
    .unwrap();

    let path = uri(org.us_unit, &candidate);
    let staff = org
        .call(
            &org.owner,
            "PATCH",
            &path,
            Some(json!({ "email": "new@example.com" })),
        )
        .await;
    assert_eq!(staff.status, 200, "{}", staff.text);
    let machine = key_patch(path.clone(), "+14155550125").await;
    assert_eq!(machine.status, 200, "{}", machine.text);
    let no_channel = key_patch(uri(org.us_unit, &phone_only), "+14155550126").await;
    assert_eq!(no_channel.status, 200, "{}", no_channel.text);
    org.app.background.idle().await;

    let key_recipients = || {
        let mut recipients: Vec<_> = sender
            .0
            .lock()
            .unwrap()
            .iter()
            .filter(|(subject, _)| subject.contains("contact"))
            .map(|(_, address)| address.clone())
            .collect();
        recipients.sort();
        recipients
    };
    assert_eq!(key_recipients(), ["new@example.com", "old@example.com"]);
    let rows = testing::snapshot(&org.app.pool, "audit_logs").await;
    assert!(!rows.iter().any(|row| row.contains("key_notice.sent")));
    assert!(rows.iter().any(|row| row.contains("key_notice.undelivered")
        && row.contains("channel_unavailable")
        && row.contains(key_id)));

    let waiting = testing::snapshot(&org.app.pool, "key_notice_outcomes").await;
    assert_eq!(waiting.len(), 2);
    for row in waiting {
        assert!(!row.contains("old@example.com"));
        assert!(!row.contains("new@example.com"));
    }
    sqlx::query("DROP TRIGGER refuse_key_notice_audit ON audit_logs")
        .execute(&org.app.pool)
        .await
        .unwrap();
    let recovery = jobs::recover_key_notices_job(org.app.pool.clone(), org.app.clock.clone())
        .await
        .unwrap();
    let input = RecoverKeyNotices {
        organization_id: org.id.as_uuid(),
    };
    for _ in 0..2 {
        recovery.enqueue(&input).await.unwrap();
        assert!(
            recovery
                .worker()
                .process_next_task()
                .await
                .unwrap()
                .is_some()
        );
    }
    let rows = testing::snapshot(&org.app.pool, "audit_logs").await;
    let sent: Vec<_> = rows
        .iter()
        .filter(|row| row.contains("key_notice.sent"))
        .collect();
    assert_eq!(sent.len(), 2);
    assert!(
        sent.iter()
            .any(|row| row.contains(key_id) && row.contains(r#""key": "phone""#))
    );
    assert!(
        sent.iter()
            .any(|row| row.contains(r#""kind": "user""#) && row.contains(r#""key": "email""#))
    );
    for row in sent {
        assert!(!row.contains("old@example.com"));
        assert!(!row.contains("new@example.com"));
    }
    assert_eq!(key_recipients(), ["new@example.com", "old@example.com"]);
    // If the process can't save the sender's result, its durable claim still tells the
    // sweep that it may have sent. The sweep records the uncertainty exactly once.
    sqlx::raw_sql(
        "CREATE TRIGGER refuse_key_notice_settlement BEFORE UPDATE ON key_notice_outcomes
           FOR EACH ROW WHEN (NEW.state = 'sent') EXECUTE FUNCTION refuse_key_notice_audit();",
    )
    .execute(&org.app.pool)
    .await
    .unwrap();
    let uncertain = key_patch(path, "+14155550127").await;
    assert_eq!(uncertain.status, 200, "{}", uncertain.text);
    org.app.background.idle().await;
    org.app
        .clock
        .set(common::start_time() + jiff::SignedDuration::from_hours(1));
    for _ in 0..2 {
        recovery.enqueue(&input).await.unwrap();
        assert!(
            recovery
                .worker()
                .process_next_task()
                .await
                .unwrap()
                .is_some()
        );
    }
    let rows = testing::snapshot(&org.app.pool, "audit_logs").await;
    let ambiguous: Vec<_> = rows
        .iter()
        .filter(|row| row.contains("key_notice.ambiguous"))
        .collect();
    assert_eq!(ambiguous.len(), 1);
    assert!(ambiguous[0].contains(key_id));
    assert_eq!(
        key_recipients(),
        ["new@example.com", "new@example.com", "old@example.com"]
    );
    assert!(
        testing::snapshot(&org.app.pool, "key_notice_outcomes")
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn erasure_prevents_a_background_key_notice_that_has_not_been_authorized() {
    use ats_core::email::{EmailError, EmailSender, OutboundEmail, SentEmail};
    use ats_core::storage::BoxFuture;
    use std::sync::{Arc, Mutex};
    use tokio::sync::Notify;

    #[derive(Default)]
    struct Sender {
        entered: Notify,
        erased: Notify,
        recipients: Mutex<Vec<String>>,
    }

    impl EmailSender for Sender {
        fn send(&self, message: OutboundEmail) -> BoxFuture<'_, Result<SentEmail, EmailError>> {
            Box::pin(async move {
                let recipient = message.to()[0].address();
                if message.subject().contains("contact") {
                    self.recipients.lock().unwrap().push(recipient.to_owned());
                    if recipient == "old@example.com" {
                        self.entered.notify_one();
                        self.erased.notified().await;
                    }
                }
                Ok(SentEmail {
                    message_id: "accepted@example.com".to_owned(),
                })
            })
        }
    }

    let sender = Arc::new(Sender::default());
    let org = Org::with_app(AuthApp::with_email(sender.clone()).await).await;
    let candidate = org
        .created(
            org.de_unit,
            json!({ "full_name": "Ana", "email": "old@example.com", "phone": "+14155550123" }),
        )
        .await;
    org.app.background.idle().await;
    let path = uri(org.de_unit, &candidate);
    let updated = org
        .call(
            &org.owner,
            "PATCH",
            &path,
            Some(json!({ "email": "new@example.com", "phone": "+14155550124" })),
        )
        .await;
    assert_eq!(updated.status, 200, "{}", updated.text);

    // The same background task handles the email key first. Holding its provider reply
    // keeps the phone key's send from reaching authorization before the erasure commits.
    tokio::time::timeout(Duration::from_secs(5), sender.entered.notified())
        .await
        .expect("email-key call reached the provider");
    let erased = org
        .call(
            &org.owner,
            "POST",
            &format!("{path}/erasure"),
            Some(json!({ "confirm": true })),
        )
        .await;
    assert_eq!(erased.status, 200, "{}", erased.text);
    assert_eq!(erased.json()["status"], "completed");
    assert!(org.call(&org.owner, "GET", &path, None).await.json()["email"].is_null());
    sender.erased.notify_one();
    org.app.background.idle().await;

    assert_eq!(*sender.recipients.lock().unwrap(), ["old@example.com"]);
    let audit = testing::snapshot(&org.app.pool, "audit_logs").await;
    for (action, key) in [
        ("key_notice.sent", "email"),
        ("key_notice.undelivered", "phone"),
    ] {
        assert_eq!(
            audit
                .iter()
                .filter(|row| row.contains(action) && row.contains(&format!(r#""key": "{key}""#)))
                .count(),
            1,
        );
    }
    assert!(
        testing::snapshot(&org.app.pool, "key_notice_outcomes")
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn staff_can_record_an_outstanding_notice_once() {
    let org = Org::new().await;
    let candidate = org
        .created(
            org.us_unit,
            json!({ "full_name": "Ana Souza", "phone": "+5511987654321" }),
        )
        .await;
    let path = format!("{}/privacy-notice", uri(org.us_unit, &candidate));
    let manager = org
        .member(
            "manager@example.com",
            org.us_unit,
            BusinessUnitRole::HiringManager,
        )
        .await;
    let in_other_unit = org
        .created(
            org.de_unit,
            json!({ "full_name": "Jo March", "phone": "+491701234567" }),
        )
        .await;
    let foreign_path = format!(
        "/v1/business-units/{}/candidates/{}/privacy-notice",
        org.us_unit,
        in_other_unit["id"].as_str().unwrap()
    );
    let record = json!({"received_via": "letter", "given_on": "2026-11-30"});
    let missing = org
        .call(&manager, "POST", &foreign_path, Some(record.clone()))
        .await;
    assert_problem(&missing, 404, "not-found");
    let forbidden = org
        .call(&manager, "POST", &path, Some(record.clone()))
        .await;
    assert_problem(&forbidden, 403, "forbidden");

    let invalid = org
        .call(
            &org.owner,
            "POST",
            &path,
            Some(json!({"received_via": "letter", "given_on": "2026-11-29"})),
        )
        .await;
    assert_validation(&invalid, "/given_on", "given_on.out_of_range");

    let response = org
        .call(&org.owner, "POST", &path, Some(record.clone()))
        .await;
    assert_eq!(response.status, 200, "{}", response.text);
    assert_eq!(response.json()["privacy_notice"]["status"], "recorded");
    assert_eq!(response.json()["privacy_notice"]["outcome"], "letter");
    let duplicate = org.call(&org.owner, "POST", &path, Some(record)).await;
    assert_problem(&duplicate, 409, "conflict");
}

/// The first notice recorded on a router also builds the stage dispatcher. With one pooled
/// connection, that must not wait for the connection the write already holds.
#[tokio::test]
async fn recording_a_notice_needs_only_one_pooled_connection() {
    let org = Org::new().await;
    let candidate = org
        .created(
            org.us_unit,
            json!({ "full_name": "Ana Souza", "phone": "+5511987654321" }),
        )
        .await;
    let path = format!("{}/privacy-notice", uri(org.us_unit, &candidate));
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(std::time::Duration::from_secs(5))
        .connect_with(org.app.test_db.connect_options())
        .await
        .expect("connect on one connection");
    let state = ats_api::app::AppState::new(pool, ats_core::testing::digest_keys())
        .with_clock(org.app.clock.clone())
        .with_auth(ats_api::app::AuthConfig {
            public_origin: Some(common::ORIGIN.to_owned()),
            sessions: ats_core::auth::SessionSettings::default(),
            trusted_proxies: Vec::new(),
        });
    let router = ats_api::app::router(state, ats_api::app::LayerConfig::default());

    let record = json!({"received_via": "letter", "given_on": "2026-11-30"});
    let response = call(&router, "POST", &path, &org.owner, Some(record)).await;
    assert_eq!(response.status, 200, "{}", response.text);
}

#[tokio::test]
async fn recording_a_notice_checks_permission_before_waiting_for_the_candidate() {
    let org = Org::new().await;
    let candidate = org
        .created(
            org.us_unit,
            json!({ "full_name": "Ana", "phone": "+14155550123" }),
        )
        .await;
    let id = CandidateId::from_uuid(candidate["id"].as_str().unwrap().parse().unwrap());
    let candidate_path = uri(org.us_unit, &candidate);
    let path = format!("{candidate_path}/privacy-notice");
    let before = org.call(&org.owner, "GET", &candidate_path, None).await;
    let manager = org
        .member(
            "manager@example.com",
            org.us_unit,
            BusinessUnitRole::HiringManager,
        )
        .await;
    let mut held = testing::tenant_tx(&org.app.pool, org.id).await;
    repo::candidates::get_for_update(&mut held, org.us_unit, id)
        .await
        .unwrap()
        .unwrap();
    let pid = testing::backend_pid(&mut held).await;
    let record = json!({"received_via": "letter", "given_on": "2026-11-30"});
    let forbidden = tokio::select! {
        response = org.call(&manager, "POST", &path, Some(record.clone())) => response,
        () = testing::until_someone_waits_on(&org.app.pool, pid) => {
            panic!("a denied caller waited for the candidate");
        }
    };
    assert_problem(&forbidden, 403, "forbidden");
    let timeout = org.call(&org.owner, "POST", &path, Some(record)).await;
    assert_problem(&timeout, 503, "service-unavailable");
    assert!(timeout.headers.contains_key("retry-after"));
    held.commit().await.unwrap();

    let stored = org.call(&org.owner, "GET", &candidate_path, None).await;
    assert_eq!(
        stored.json()["privacy_notice"],
        before.json()["privacy_notice"]
    );
}

#[tokio::test]
async fn a_pending_first_notice_is_overdue_in_candidate_detail_and_list_on_day_31() {
    use ats_core::email::{EmailError, EmailSender, OutboundEmail, SentEmail};
    use std::future::Future;
    use std::pin::Pin;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct RejectingSender(AtomicUsize);

    impl EmailSender for RejectingSender {
        fn send(
            &self,
            _: OutboundEmail,
        ) -> Pin<Box<dyn Future<Output = Result<SentEmail, EmailError>> + Send + '_>> {
            Box::pin(async {
                self.0.fetch_add(1, Ordering::SeqCst);
                Err(EmailError::Rejected {
                    permanent: false,
                    cause: ats_core::email::RejectionCause::Other,
                })
            })
        }
    }

    let sender = Arc::new(RejectingSender::default());
    let org = Org::with_app(AuthApp::with_email(sender.clone()).await).await;
    let candidate = org
        .created(
            org.us_unit,
            json!({ "full_name": "Ana Souza", "email": "ana@example.com" }),
        )
        .await;
    assert_eq!(candidate["privacy_notice"]["status"], "pending");
    assert_eq!(candidate["privacy_notice"]["overdue"], false);
    org.app.background.idle().await;
    assert_eq!(sender.0.load(Ordering::SeqCst), 1);
    let day_31 = "2026-12-31T10:00:00Z".parse().unwrap();
    org.app.clock.set(day_31);
    let dispatcher = ats_core::privacy::notice::Dispatcher {
        pool: org.app.pool.clone(),
        keys: testing::digest_keys(),
        sender: sender.clone(),
        clock: org.app.clock.clone(),
        public_origin: common::ORIGIN.to_owned(),
        trusted_origins: Vec::new(),
        recovery_origin: None,
    };
    let sweep = ats_core::privacy::notice::sweep(&dispatcher, org.id)
        .await
        .unwrap();
    assert_eq!(sweep.retry, 1);
    assert_eq!(sender.0.load(Ordering::SeqCst), 2);
    let user = testing::insert_user(
        &org.app.pool,
        org.id,
        "second-owner@example.com",
        OrgRole::Owner,
        None,
    )
    .await;
    let session = testing::insert_session(&org.app.pool, org.id, user, day_31).await;
    let token = session.cookie_value();
    let detail = org
        .call(token, "GET", &uri(org.us_unit, &candidate), None)
        .await;
    assert_eq!(detail.status, 200, "{}", detail.text);
    assert_eq!(
        detail.json()["privacy_notice"]["due_at"],
        "2026-12-30T10:00:00Z"
    );
    assert_eq!(detail.json()["privacy_notice"]["overdue"], true);
    let list = org
        .call(
            token,
            "GET",
            &format!("/v1/business-units/{}/candidates", org.us_unit),
            None,
        )
        .await;
    assert_eq!(list.status, 200, "{}", list.text);
    assert_eq!(list.json()["items"][0]["privacy_notice"]["overdue"], true);
}
