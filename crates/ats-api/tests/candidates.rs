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
        let app = AuthApp::new().await;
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
    assert_problem(&duplicate, 409, "conflict");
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
    assert_problem(&taken, 409, "conflict");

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
                "phone": "0800 123",
                "country_code": "XX",
            }),
        )
        .await;
    assert_validation(&response, "/full_name", "full_name.invalid_length");
    assert_validation(&response, "/email", "email.invalid");
    assert_validation(&response, "/phone", "phone.invalid_format");
    assert_validation(&response, "/country_code", "country_code.unknown");
    assert!(!response.text.contains("0800 123"), "{}", response.text);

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
        (json!({ "phone": "123" }), "/phone", "phone.invalid_format"),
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
    // `client_reviewer` cannot be granted in this build; inserted directly, it still sees every
    // value: the Community masker masks nothing.
    testing::set_business_unit_state(&org.app.pool, org.us_unit, false, true).await;
    let reviewer = org
        .member(
            "reviewer@example.com",
            org.us_unit,
            BusinessUnitRole::ClientReviewer,
        )
        .await;

    // The recruiter manages; the hiring manager and the client reviewer read.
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
    for reader in [&hiring, &reviewer] {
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
            json!({ "full_name": "Dirk", "email": "dirk@example.com" }),
        ),
    )
    .await;
    assert_eq!(created.status, 201, "{}", created.text);
    let stored = org
        .call(&org.owner, "GET", &uri(org.de_unit, &created.json()), None)
        .await
        .json();
    assert_eq!(stored["retention_until"], "2027-11-30T10:00:00Z");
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
            Some(json!({ "full_name": "Dirk Meyer" })),
        ),
    )
    .await;
    assert_eq!(updated.status, 200, "{}", updated.text);
    assert_eq!(updated.json()["retention_until"], "2027-11-30T11:00:00Z");
    let stored = org
        .call(&org.owner, "GET", &uri(org.de_unit, &dirk), None)
        .await
        .json();
    assert_eq!(updated.json(), stored);
    assert!(waited, "the update waits for the unit's change");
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
        org.de_unit,
        id,
        &valid,
        now,
        candidates::retention_until(now, days),
    )
    .await
    .unwrap()
    .unwrap()
    .0;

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
