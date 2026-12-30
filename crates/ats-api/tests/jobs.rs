//! ATS-003 S1: the job drafts API of job requisitions spec §7.1 under
//! `/v1/business-units/{business_unit_id}/jobs`, and the country job profile.
//!
//! - AC 2: create, list (cursor, `status`, `limit` default 50 and at most 100), read, edit, and
//!   replace openings through `BusinessUnitScope` with `jobs.read` and `jobs.manage`; an
//!   interviewer reads and gets `403` on every write; a job of another unit is `404`.
//! - AC 3: content edits and opening changes on a job in each status but `draft` get
//!   `409 job-state-conflict`.
//! - AC 4: `contract_type.not_in_pack`, also after a change of `location_country_code`, unless
//!   the same request sets a valid contract type or `null`.
//! - AC 5: unknown currencies, subdivisions of another country, a salary with one bound,
//!   `min > max`, a negative or too large amount, and a salary without a period each get a
//!   distinct code; the currency defaults to the unit's.
//! - AC 6: criteria IDs assigned, weights summing to 100, knockout questions, the scorecard
//!   template with a `criterion_id` of the job, unknown members rejected, `autopilot_mode`.
//! - AC 8: `GET /v1/countries/{country_code}/job-profile`, without a credential.
//! - AC 9: `job.created` in `audit_logs`, with the job's ID only.

mod common;

use std::time::Duration;

use ats_core::auth::OrgRole;
use ats_core::auth::permissions::BusinessUnitRole;
use ats_core::ids::{BusinessUnitId, JobId, JobOpeningId, OrganizationId};
use ats_core::jobs::testing as jobs_testing;
use ats_core::jobs::{JobStatus, OpeningStatus};
use ats_core::testing;
use serde_json::{Value, json};

use common::{AuthApp, TestResponse, call};

struct Org {
    app: AuthApp,
    id: OrganizationId,
    /// A `US` unit, paid in `USD`.
    us_unit: BusinessUnitId,
    /// A `DE` unit, paid in `EUR`.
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
        self.call(&self.owner, "POST", &jobs_uri(unit), Some(body))
            .await
    }

    async fn created(&self, unit: BusinessUnitId, body: Value) -> Value {
        let response = self.create(unit, body).await;
        assert_eq!(response.status, 201, "{}", response.text);
        response.json()
    }

    async fn patch(&self, unit: BusinessUnitId, job: &Value, body: Value) -> TestResponse {
        self.call(&self.owner, "PATCH", &job_uri(unit, job), Some(body))
            .await
    }

    async fn put_openings(&self, unit: BusinessUnitId, job: &Value, body: Value) -> TestResponse {
        self.call(
            &self.owner,
            "PUT",
            &format!("{}/openings", job_uri(unit, job)),
            Some(body),
        )
        .await
    }
}

fn jobs_uri(unit: BusinessUnitId) -> String {
    format!("/v1/business-units/{unit}/jobs")
}

fn job_uri(unit: BusinessUnitId, job: &Value) -> String {
    format!("{}/{}", jobs_uri(unit), job["id"].as_str().unwrap())
}

fn job_id(job: &Value) -> JobId {
    JobId::from_uuid(uuid::Uuid::parse_str(job["id"].as_str().unwrap()).unwrap())
}

fn opening_id(opening: &Value) -> JobOpeningId {
    JobOpeningId::from_uuid(uuid::Uuid::parse_str(opening["id"].as_str().unwrap()).unwrap())
}

fn codes(response: &TestResponse) -> Vec<(String, String)> {
    assert_eq!(response.status, 422, "{}", response.text);
    let body = response.json();
    assert_eq!(body["type"], "urn:talvoro:problem:validation-failed");
    body["errors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["pointer"].as_str().unwrap().to_owned(),
                e["code"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect()
}

fn assert_validation(response: &TestResponse, pointer: &str, code: &str) {
    let found = codes(response);
    assert!(
        found.iter().any(|(p, c)| p == pointer && c == code),
        "{pointer} {code}: {found:?}"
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
async fn a_draft_is_created_with_the_units_defaults_and_one_opening() {
    let org = Org::new().await;
    let job = org
        .created(org.us_unit, json!({ "title": "  Platform Engineer " }))
        .await;
    assert_eq!(job["title"], "Platform Engineer");
    assert_eq!(job["business_unit_id"], org.us_unit.to_string());
    assert_eq!(job["status"], "draft");
    assert_eq!(job["language"], "en-US");
    assert_eq!(job["workplace_type"], "onsite");
    assert_eq!(
        job["location"],
        json!({
            "country_code": "US", "subdivision_code": null, "city": null, "postal_code": null
        })
    );
    assert_eq!(job["contract_type"], Value::Null);
    assert_eq!(job["salary"], Value::Null);
    assert_eq!(job["description"], "");
    assert_eq!(job["requirements_json"], json!({ "criteria": [] }));
    assert_eq!(job["knockout_questions"], json!([]));
    assert_eq!(job["scorecard_template"], json!({ "attributes": [] }));
    assert_eq!(job["autopilot_mode"], "off");
    assert_eq!(job["pending_approval"], Value::Null);
    assert_eq!(job.get("ideal_disc_vector"), Some(&Value::Null));
    assert_eq!(job["created_by"]["kind"], "user");
    assert_eq!(job["opened_at"], Value::Null);
    let openings = job["openings"].as_array().unwrap();
    assert_eq!(openings.len(), 1);
    assert_eq!(openings[0]["status"], "open");
    assert_eq!(openings[0]["target_start_date"], Value::Null);
    assert_eq!(
        job["headcount"],
        json!({ "total": 1, "open": 1, "filled": 0, "cancelled": 0 })
    );

    // The currency defaults to the unit's, and may differ from it.
    let salary = json!({ "salary_min_cents": 8_000_000, "salary_max_cents": 9_000_000, "salary_period": "year" });
    let mut body = salary.clone();
    body["title"] = json!("Backend Engineer");
    let de = org.created(org.de_unit, body.clone()).await;
    assert_eq!(de["location"]["country_code"], "DE");
    assert_eq!(
        de["salary"],
        json!({ "min_cents": 8_000_000, "max_cents": 9_000_000, "currency": "EUR", "period": "year" })
    );
    let us = org.created(org.us_unit, body.clone()).await;
    assert_eq!(us["salary"]["currency"], "USD");
    body["currency"] = json!("JPY");
    let yen = org.created(org.us_unit, body).await;
    assert_eq!(yen["salary"]["currency"], "JPY");

    // Openings may be given, with their target start dates.
    let two = org
        .created(
            org.us_unit,
            json!({ "title": "Two heads", "openings": [{ "target_start_date": "2027-03-01" }, {}] }),
        )
        .await;
    let dates: Vec<_> = two["openings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["target_start_date"].clone())
        .collect();
    assert_eq!(dates, vec![json!("2027-03-01"), Value::Null]);

    // Read back as created.
    let read = org
        .call(&org.owner, "GET", &job_uri(org.us_unit, &job), None)
        .await;
    assert_eq!(read.status, 200, "{}", read.text);
    assert_eq!(read.json(), job);
}

#[tokio::test]
async fn creating_a_job_provisions_the_default_pipeline_from_the_migration() {
    let org = Org::new().await;
    let job = org
        .created(org.us_unit, json!({ "title": "Platform Engineer" }))
        .await;

    let mut tx = org.app.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(org.id.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    let stages: Vec<(String, String, String, Option<String>)> = sqlx::query_as(
        "SELECT default_key, category, position, name
         FROM pipeline_stages
         WHERE organization_id = $1 AND business_unit_id = $2 AND job_id = $3
         ORDER BY position",
    )
    .bind(org.id.as_uuid())
    .bind(org.us_unit.as_uuid())
    .bind(job_id(&job).as_uuid())
    .fetch_all(&mut *tx)
    .await
    .unwrap();

    assert_eq!(
        stages
            .iter()
            .map(|(key, category, position, name)| {
                (
                    key.as_str(),
                    category.as_str(),
                    position.as_str(),
                    name.as_deref(),
                )
            })
            .collect::<Vec<_>>(),
        [
            ("applied", "active", "C", None),
            ("screening", "active", "O", None),
            ("interview", "active", "b", None),
            ("offer", "active", "n", None),
            ("hired", "hired", "x", None),
            ("rejected", "rejected", "y", None),
        ]
    );
}

#[tokio::test]
async fn every_field_is_stored_and_returned() {
    let org = Org::new().await;
    let criterion = uuid::Uuid::new_v4();
    let job = org
        .created(
            org.us_unit,
            json!({
                "title": "Staff Engineer",
                "language": "pt-BR",
                "contract_type": "full_time",
                "workplace_type": "hybrid",
                "location_country_code": "US",
                "location_subdivision_code": "US-CO",
                "location_city": " Denver ",
                "salary_min_cents": 15_000_000,
                "salary_max_cents": 15_000_000,
                "salary_period": "year",
                "description": "Build things.\n\n- Rust\n- Postgres",
                "requirements_json": { "criteria": [
                    { "id": criterion, "name": "Rust", "description": "Production Rust", "weight": 60, "must_have": true },
                    { "name": "SQL", "weight": 40 },
                ] },
                "knockout_questions": [
                    { "question": "Can you work in Colorado?", "disqualifying_answer": "no" },
                ],
                "scorecard_template": { "attributes": [
                    { "name": "Systems design", "criterion_id": criterion },
                    { "name": "Communication", "description": "Clear writing" },
                ] },
                "autopilot_mode": "off",
            }),
        )
        .await;
    assert_eq!(job["language"], "pt-BR");
    assert_eq!(job["contract_type"], "full_time");
    assert_eq!(job["workplace_type"], "hybrid");
    assert_eq!(
        job["location"],
        json!({
            "country_code": "US", "subdivision_code": "US-CO", "city": "Denver", "postal_code": null
        })
    );
    assert_eq!(
        job["salary"],
        json!({ "min_cents": 15_000_000, "max_cents": 15_000_000, "currency": "USD", "period": "year" })
    );
    assert_eq!(job["description"], "Build things.\n\n- Rust\n- Postgres");
    let criteria = job["requirements_json"]["criteria"].as_array().unwrap();
    assert_eq!(criteria[0]["id"], criterion.to_string());
    assert_eq!(criteria[0]["must_have"], true);
    assert_eq!(criteria[0]["weight"], 60);
    // A missing ID is assigned.
    assert!(uuid::Uuid::parse_str(criteria[1]["id"].as_str().unwrap()).is_ok());
    assert_eq!(criteria[1]["must_have"], false);
    assert_eq!(criteria[1]["description"], "");
    let question = &job["knockout_questions"][0];
    assert!(uuid::Uuid::parse_str(question["id"].as_str().unwrap()).is_ok());
    assert_eq!(question["disqualifying_answer"], "no");
    let attributes = job["scorecard_template"]["attributes"].as_array().unwrap();
    assert_eq!(attributes[0]["criterion_id"], criterion.to_string());
    assert_eq!(attributes[1]["criterion_id"], Value::Null);
}

#[tokio::test]
async fn jobs_are_listed_newest_first_by_page_and_status() {
    let org = Org::new().await;
    let mut ids = Vec::new();
    for n in 0..5 {
        let job = org
            .created(org.us_unit, json!({ "title": format!("Job {n}") }))
            .await;
        ids.push(job["id"].as_str().unwrap().to_owned());
        org.app.clock.advance(Duration::from_secs(1));
    }
    // A job of another unit is not listed.
    org.created(org.de_unit, json!({ "title": "Elsewhere" }))
        .await;
    let first: &str = &ids[0];
    jobs_testing::set_job_status(
        &org.app.pool,
        JobId::from_uuid(uuid::Uuid::parse_str(first).unwrap()),
        JobStatus::Open,
        common::start_time(),
    )
    .await;

    let list = |query: &'static str| {
        let org = &org;
        async move {
            org.call(
                &org.owner,
                "GET",
                &format!("{}{query}", jobs_uri(org.us_unit)),
                None,
            )
            .await
        }
    };
    let all = list("").await;
    assert_eq!(all.status, 200, "{}", all.text);
    let listed: Vec<String> = all.json()["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|j| j["id"].as_str().unwrap().to_owned())
        .collect();
    let mut newest_first = ids.clone();
    newest_first.reverse();
    assert_eq!(listed, newest_first);
    assert_eq!(all.json()["next_cursor"], Value::Null);
    assert_eq!(
        all.json()["items"][0]["openings"].as_array().unwrap().len(),
        1
    );

    let page = list("?limit=2").await.json();
    assert_eq!(page["items"].as_array().unwrap().len(), 2);
    let cursor = page["next_cursor"].as_str().unwrap().to_owned();
    let next = org
        .call(
            &org.owner,
            "GET",
            &format!("{}?limit=2&cursor={cursor}", jobs_uri(org.us_unit)),
            None,
        )
        .await
        .json();
    assert_eq!(next["items"][0]["id"], newest_first[2]);

    let drafts = list("?status=draft").await.json();
    assert_eq!(drafts["items"].as_array().unwrap().len(), 4);
    let open = list("?status=open").await.json();
    assert_eq!(open["items"][0]["id"], first);
    assert_eq!(open["items"].as_array().unwrap().len(), 1);

    for bad in [
        "?limit=0",
        "?limit=101",
        "?cursor=nonsense",
        "?status=archived",
    ] {
        assert_problem(&list(bad).await, 400, "malformed-request");
    }
}

#[tokio::test]
async fn a_draft_is_edited_and_a_missing_member_keeps_its_value() {
    let org = Org::new().await;
    let job = org
        .created(
            org.us_unit,
            json!({
                "title": "Engineer",
                "contract_type": "full_time",
                "location_city": "Boston",
                "salary_min_cents": 100, "salary_max_cents": 200, "salary_period": "hour",
            }),
        )
        .await;
    org.app.clock.advance(Duration::from_secs(5));
    let edited = org
        .patch(
            org.us_unit,
            &job,
            json!({ "title": "Senior Engineer", "location_city": null }),
        )
        .await;
    assert_eq!(edited.status, 200, "{}", edited.text);
    let edited = edited.json();
    assert_eq!(edited["title"], "Senior Engineer");
    assert_eq!(edited["location"]["city"], Value::Null);
    assert_eq!(edited["contract_type"], "full_time");
    assert_eq!(edited["salary"]["max_cents"], 200);
    assert_ne!(edited["updated_at"], job["updated_at"]);
    assert_eq!(edited["openings"], job["openings"]);

    // Removing the salary takes both bounds and the period.
    let removed = org
        .patch(
            org.us_unit,
            &job,
            json!({ "salary_min_cents": null, "salary_max_cents": null, "salary_period": null }),
        )
        .await;
    assert_eq!(removed.status, 200, "{}", removed.text);
    assert_eq!(removed.json()["salary"], Value::Null);

    // A job of another unit, or an ID that is not a UUID, is not there.
    let other = org
        .call(
            &org.owner,
            "PATCH",
            &job_uri(org.de_unit, &job),
            Some(json!({ "title": "X" })),
        )
        .await;
    assert_problem(&other, 404, "not-found");
    let garbage = org
        .call(
            &org.owner,
            "GET",
            &format!("{}/not-a-uuid", jobs_uri(org.us_unit)),
            None,
        )
        .await;
    assert_problem(&garbage, 404, "not-found");
}

#[tokio::test]
async fn contract_types_come_from_the_location_countrys_pack() {
    let org = Org::new().await;
    // `clt` is a Brazilian contract type.
    let mismatch = org
        .create(org.us_unit, json!({ "title": "T", "contract_type": "clt" }))
        .await;
    assert_validation(&mismatch, "/contract_type", "contract_type.not_in_pack");
    let br = org
        .created(
            org.us_unit,
            json!({ "title": "T", "location_country_code": "BR", "contract_type": "clt" }),
        )
        .await;
    assert_eq!(br["contract_type"], "clt");

    // Moving the job to the US keeps `clt`, which the `us` pack lacks.
    let moved = org
        .patch(org.us_unit, &br, json!({ "location_country_code": "US" }))
        .await;
    assert_validation(&moved, "/contract_type", "contract_type.not_in_pack");
    // Unless the same request sets a valid type, or none.
    let valid = org
        .patch(
            org.us_unit,
            &br,
            json!({ "location_country_code": "US", "contract_type": "contractor" }),
        )
        .await;
    assert_eq!(valid.status, 200, "{}", valid.text);
    let back = org
        .patch(
            org.us_unit,
            &br,
            json!({ "location_country_code": "PT", "contract_type": null }),
        )
        .await;
    assert_eq!(back.status, 200, "{}", back.text);
    assert_eq!(back.json()["contract_type"], Value::Null);
    let eu = org
        .patch(org.us_unit, &br, json!({ "contract_type": "fixed_term" }))
        .await;
    assert_eq!(eu.status, 200, "{}", eu.text);
}

#[tokio::test]
async fn every_location_and_salary_mistake_has_its_own_code() {
    let org = Org::new().await;
    let cases = [
        (
            json!({ "currency": "XYZ" }),
            "/currency",
            "currency.unknown",
        ),
        (
            json!({ "location_country_code": "ZZ" }),
            "/location_country_code",
            "location_country_code.unknown",
        ),
        (
            json!({ "location_subdivision_code": "BR-SP" }),
            "/location_subdivision_code",
            "location_subdivision_code.not_in_country",
        ),
        (
            json!({ "location_subdivision_code": "US-XX" }),
            "/location_subdivision_code",
            "location_subdivision_code.unknown",
        ),
        (
            json!({ "salary_min_cents": 100, "salary_period": "year" }),
            "/salary_max_cents",
            "salary.incomplete",
        ),
        (
            json!({ "salary_min_cents": 300, "salary_max_cents": 200, "salary_period": "year" }),
            "/salary_min_cents",
            "salary.min_above_max",
        ),
        (
            json!({ "salary_min_cents": -1, "salary_max_cents": 200, "salary_period": "year" }),
            "/salary_min_cents",
            "salary.out_of_range",
        ),
        (
            json!({ "salary_min_cents": 1, "salary_max_cents": 100_000_000_001_i64, "salary_period": "year" }),
            "/salary_max_cents",
            "salary.out_of_range",
        ),
        (
            json!({ "salary_min_cents": 100, "salary_max_cents": 200 }),
            "/salary_period",
            "salary_period.required",
        ),
        (
            json!({ "salary_period": "month" }),
            "/salary_period",
            "salary_period.without_salary",
        ),
        (
            json!({ "location_city": "   " }),
            "/location_city",
            "location_city.invalid_length",
        ),
        (json!({ "title": "  " }), "/title", "title.invalid_length"),
        (
            json!({ "autopilot_mode": "full" }),
            "/autopilot_mode",
            "autopilot_mode.unavailable",
        ),
    ];
    for (fields, pointer, code) in cases {
        let mut body = json!({ "title": "Engineer" });
        for (key, value) in fields.as_object().unwrap() {
            body[key] = value.clone();
        }
        let response = org.create(org.us_unit, body).await;
        assert_validation(&response, pointer, code);
        assert!(
            !response.text.contains("XYZ") && !response.text.contains("BR-SP"),
            "never echoes a value: {}",
            response.text
        );
    }
    // A subdivision of the job's own country, in an EU pack.
    let ok = org
        .create(
            org.de_unit,
            json!({ "title": "T", "location_subdivision_code": "DE-BY" }),
        )
        .await;
    assert_eq!(ok.status, 201, "{}", ok.text);
    // A JSON value of the wrong type, or an unknown member, is rejected before validation.
    for body in [
        json!({ "title": "T", "salary_period": "fortnight" }),
        json!({ "title": "T", "status": "open" }),
        json!({ "title": "T", "requirements_json": { "criteria": [], "x": 1 } }),
    ] {
        let response = org.create(org.us_unit, body).await;
        assert_eq!(response.status, 422, "{}", response.text);
    }
}

/// A NUL byte would fail the write in Postgres (a `text` column and a `jsonb` cast both refuse
/// it), so every free-text field refuses control characters with a `422` before any write.
#[tokio::test]
async fn a_control_character_in_any_text_field_is_a_validation_issue() {
    let org = Org::new().await;
    let nul = "a\u{0}b";
    let cases = [
        (
            json!({ "title": nul }),
            "/title",
            "title.control_characters",
        ),
        (
            json!({ "location_city": nul }),
            "/location_city",
            "location_city.control_characters",
        ),
        (
            json!({ "description": nul }),
            "/description",
            "description.control_characters",
        ),
        (
            json!({ "requirements_json": { "criteria": [{ "name": nul, "weight": 100 }] } }),
            "/requirements_json/criteria/0/name",
            "criterion.name_control_characters",
        ),
        (
            json!({ "requirements_json": { "criteria": [{ "name": "A", "description": nul, "weight": 100 }] } }),
            "/requirements_json/criteria/0/description",
            "criterion.description_control_characters",
        ),
        (
            json!({ "knockout_questions": [{ "question": nul, "disqualifying_answer": "no" }] }),
            "/knockout_questions/0/question",
            "knockout_question.control_characters",
        ),
        (
            json!({ "scorecard_template": { "attributes": [{ "name": nul }] } }),
            "/scorecard_template/attributes/0/name",
            "scorecard_attribute.name_control_characters",
        ),
        (
            json!({ "scorecard_template": { "attributes": [{ "name": "A", "description": nul }] } }),
            "/scorecard_template/attributes/0/description",
            "scorecard_attribute.description_control_characters",
        ),
    ];
    let job = org
        .created(org.us_unit, json!({ "title": "Engineer" }))
        .await;
    for (fields, pointer, code) in cases {
        let mut body = json!({ "title": "Engineer" });
        for (key, value) in fields.as_object().unwrap() {
            body[key] = value.clone();
        }
        let created = org.create(org.us_unit, body).await;
        assert_validation(&created, pointer, code);
        let edited = org.patch(org.us_unit, &job, fields).await;
        assert_validation(&edited, pointer, code);
    }
    // Nothing was written: the job keeps its title, and no other job exists.
    let stored = org
        .call(&org.owner, "GET", &job_uri(org.us_unit, &job), None)
        .await;
    assert_eq!(stored.json()["title"], "Engineer");
    let listed = org
        .call(&org.owner, "GET", &jobs_uri(org.us_unit), None)
        .await;
    assert_eq!(
        listed.json()["items"].as_array().unwrap().len(),
        1,
        "{}",
        listed.text
    );
    // Line breaks and tabs stay allowed in the descriptions.
    let multiline = "Line one.\r\n\tLine two.\n";
    let ok = org
        .patch(
            org.us_unit,
            &job,
            json!({
                "description": multiline,
                "requirements_json": { "criteria": [{ "name": "A", "description": multiline, "weight": 100 }] },
                "scorecard_template": { "attributes": [{ "name": "B", "description": multiline }] },
            }),
        )
        .await;
    assert_eq!(ok.status, 200, "{}", ok.text);
    assert_eq!(ok.json()["description"], multiline);
}

#[tokio::test]
async fn criteria_weights_sum_to_100_and_the_scorecard_rates_the_jobs_criteria() {
    let org = Org::new().await;
    let criterion = |name: &str, weight: i64| json!({ "name": name, "weight": weight });
    let sum = org
        .create(
            org.us_unit,
            json!({ "title": "T", "requirements_json": { "criteria": [criterion("A", 50), criterion("B", 30)] } }),
        )
        .await;
    assert_validation(
        &sum,
        "/requirements_json/criteria",
        "requirements.weights_sum",
    );
    let range = org
        .create(
            org.us_unit,
            json!({ "title": "T", "requirements_json": { "criteria": [criterion("A", 0), criterion("B", 100)] } }),
        )
        .await;
    assert_validation(
        &range,
        "/requirements_json/criteria/0/weight",
        "criterion.weight_out_of_range",
    );
    // Weights at the ends of `i64` are a validation failure, never an overflow, on create and on
    // edit.
    let job = org.created(org.us_unit, json!({ "title": "T" })).await;
    for weights in [
        [i64::MAX, i64::MAX],
        [i64::MIN, i64::MIN],
        [i64::MAX, 1],
        [i64::MIN, -1],
    ] {
        let requirements =
            json!({ "criteria": [criterion("A", weights[0]), criterion("B", weights[1])] });
        let created = org
            .create(
                org.us_unit,
                json!({ "title": "T", "requirements_json": requirements }),
            )
            .await;
        let edited = org
            .patch(
                org.us_unit,
                &job,
                json!({ "requirements_json": requirements }),
            )
            .await;
        for response in [&created, &edited] {
            let found = codes(response);
            for pointer in [
                "/requirements_json/criteria",
                "/requirements_json/criteria/0/weight",
            ] {
                assert!(
                    found.iter().any(|(p, _)| p == pointer),
                    "{weights:?} {pointer}: {found:?}"
                );
            }
        }
    }
    let many: Vec<Value> = (0..21).map(|n| criterion(&format!("C{n}"), 5)).collect();
    let too_many = org
        .create(
            org.us_unit,
            json!({ "title": "T", "requirements_json": { "criteria": many } }),
        )
        .await;
    assert_validation(
        &too_many,
        "/requirements_json/criteria",
        "requirements.too_many",
    );
    let twenty: Vec<Value> = (0..20).map(|n| criterion(&format!("C{n}"), 5)).collect();
    let ok = org
        .create(
            org.us_unit,
            json!({ "title": "T", "requirements_json": { "criteria": twenty } }),
        )
        .await;
    assert_eq!(ok.status, 201, "{}", ok.text);

    let stranger = uuid::Uuid::new_v4();
    let unknown = org
        .create(
            org.us_unit,
            json!({ "title": "T", "scorecard_template": { "attributes": [{ "name": "X", "criterion_id": stranger }] } }),
        )
        .await;
    assert_validation(
        &unknown,
        "/scorecard_template/attributes/0/criterion_id",
        "scorecard_attribute.unknown_criterion",
    );
    let questions: Vec<Value> = (0..11)
        .map(|n| json!({ "question": format!("Q{n}?"), "disqualifying_answer": "yes" }))
        .collect();
    let too_many_questions = org
        .create(
            org.us_unit,
            json!({ "title": "T", "knockout_questions": questions }),
        )
        .await;
    assert_validation(
        &too_many_questions,
        "/knockout_questions",
        "knockout_questions.too_many",
    );

    // Saved weights are never changed by the API.
    let job = org
        .created(
            org.us_unit,
            json!({ "title": "T", "requirements_json": { "criteria": [criterion("A", 1), criterion("B", 99)] } }),
        )
        .await;
    let weights: Vec<_> = job["requirements_json"]["criteria"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["weight"].clone())
        .collect();
    assert_eq!(weights, vec![json!(1), json!(99)]);
}

#[tokio::test]
async fn openings_are_replaced_while_a_draft() {
    let org = Org::new().await;
    let job = org.created(org.us_unit, json!({ "title": "T" })).await;
    let first = job["openings"][0].clone();
    // Openings are listed in creation order.
    org.app.clock.advance(Duration::from_secs(1));
    let replaced = org
        .put_openings(
            org.us_unit,
            &job,
            json!([
                { "id": first["id"], "target_start_date": "2027-01-04" },
                { "target_start_date": "2027-02-01" },
                {},
            ]),
        )
        .await;
    assert_eq!(replaced.status, 200, "{}", replaced.text);
    let replaced = replaced.json();
    let openings = replaced["openings"].as_array().unwrap();
    assert_eq!(openings.len(), 3);
    assert_eq!(openings[0]["id"], first["id"]);
    assert_eq!(openings[0]["target_start_date"], "2027-01-04");
    assert_eq!(replaced["headcount"]["total"], 3);

    // An unlisted opening is removed.
    let kept = org
        .put_openings(org.us_unit, &job, json!([{ "id": openings[1]["id"] }]))
        .await;
    assert_eq!(kept.status, 200, "{}", kept.text);
    let kept = kept.json();
    assert_eq!(kept["openings"].as_array().unwrap().len(), 1);
    assert_eq!(kept["openings"][0]["id"], openings[1]["id"]);
    assert_eq!(kept["openings"][0]["target_start_date"], Value::Null);

    // 1 to 100 openings.
    let none = org.put_openings(org.us_unit, &job, json!([])).await;
    assert_validation(&none, "", "openings.count");
    let many: Vec<Value> = (0..101).map(|_| json!({})).collect();
    let too_many = org.put_openings(org.us_unit, &job, json!(many)).await;
    assert_validation(&too_many, "", "openings.count");
    let bad_date = org
        .put_openings(
            org.us_unit,
            &job,
            json!([{ "target_start_date": "2027-02-30" }]),
        )
        .await;
    assert_validation(
        &bad_date,
        "/0/target_start_date",
        "opening.target_start_date_invalid",
    );
    // An opening of another job is not one of this job's.
    let other = org.created(org.us_unit, json!({ "title": "Other" })).await;
    let foreign = org
        .put_openings(
            org.us_unit,
            &job,
            json!([{ "id": other["openings"][0]["id"] }]),
        )
        .await;
    assert_validation(&foreign, "/0/id", "opening.unknown_id");
    let other_after = org
        .call(&org.owner, "GET", &job_uri(org.us_unit, &other), None)
        .await
        .json();
    assert_eq!(other_after["openings"], other["openings"]);

    // A filled opening is never removed.
    let filled = &kept["openings"][0];
    jobs_testing::set_opening_status(
        &org.app.pool,
        opening_id(filled),
        OpeningStatus::Filled,
        common::start_time(),
    )
    .await;
    let removing = org.put_openings(org.us_unit, &job, json!([{}])).await;
    assert_validation(&removing, "", "openings.filled_removed");
    let adding = org
        .put_openings(org.us_unit, &job, json!([{ "id": filled["id"] }, {}]))
        .await;
    assert_eq!(adding.status, 200, "{}", adding.text);
    assert_eq!(
        adding.json()["headcount"],
        json!({ "total": 2, "open": 1, "filled": 1, "cancelled": 0 })
    );
}

#[tokio::test]
async fn only_a_draft_changes() {
    let org = Org::new().await;
    for status in JobStatus::ALL
        .iter()
        .copied()
        .filter(|s| *s != JobStatus::Draft)
    {
        let job = org.created(org.us_unit, json!({ "title": "T" })).await;
        jobs_testing::set_job_status(&org.app.pool, job_id(&job), status, common::start_time())
            .await;
        let edit = org
            .patch(org.us_unit, &job, json!({ "title": "Changed" }))
            .await;
        assert_problem(&edit, 409, "job-state-conflict");
        assert!(
            edit.json()["detail"]
                .as_str()
                .unwrap()
                .contains(status.as_str()),
            "{}",
            edit.text
        );
        let openings = org.put_openings(org.us_unit, &job, json!([{}, {}])).await;
        assert_problem(&openings, 409, "job-state-conflict");
        // Nothing changed, and the job still reads.
        let read = org
            .call(&org.owner, "GET", &job_uri(org.us_unit, &job), None)
            .await;
        assert_eq!(read.status, 200, "{}", read.text);
        let read = read.json();
        assert_eq!(read["status"], status.as_str());
        assert_eq!(read["title"], "T");
        assert_eq!(read["openings"].as_array().unwrap().len(), 1);
    }
}

#[tokio::test]
async fn an_interviewer_reads_and_every_write_is_forbidden() {
    let org = Org::new().await;
    let job = org.created(org.us_unit, json!({ "title": "T" })).await;
    let interviewer = org
        .member(
            "interviewer@example.com",
            org.us_unit,
            BusinessUnitRole::Interviewer,
        )
        .await;
    let read = org
        .call(&interviewer, "GET", &job_uri(org.us_unit, &job), None)
        .await;
    assert_eq!(read.status, 200, "{}", read.text);
    let list = org
        .call(&interviewer, "GET", &jobs_uri(org.us_unit), None)
        .await;
    assert_eq!(list.status, 200, "{}", list.text);
    for (method, uri, body) in [
        ("POST", jobs_uri(org.us_unit), json!({ "title": "Mine" })),
        (
            "PATCH",
            job_uri(org.us_unit, &job),
            json!({ "title": "Mine" }),
        ),
        (
            "PUT",
            format!("{}/openings", job_uri(org.us_unit, &job)),
            json!([{}]),
        ),
    ] {
        let response = org.call(&interviewer, method, &uri, Some(body)).await;
        assert_problem(&response, 403, "forbidden");
    }
    // A recruiter of the unit writes; a recruiter of another unit cannot read it.
    let recruiter = org
        .member(
            "recruiter@example.com",
            org.us_unit,
            BusinessUnitRole::Recruiter,
        )
        .await;
    let created = org
        .call(
            &recruiter,
            "POST",
            &jobs_uri(org.us_unit),
            Some(json!({ "title": "Theirs" })),
        )
        .await;
    assert_eq!(created.status, 201, "{}", created.text);
    let elsewhere = org
        .member(
            "elsewhere@example.com",
            org.de_unit,
            BusinessUnitRole::Recruiter,
        )
        .await;
    let denied = org
        .call(&elsewhere, "GET", &job_uri(org.us_unit, &job), None)
        .await;
    assert_problem(&denied, 403, "forbidden");
}

/// A caller without `jobs.manage` is refused before the job's row is locked: while another
/// transaction holds that lock, an edit by an interviewer still returns `403` at once instead of
/// waiting for it.
#[tokio::test]
async fn a_denied_edit_does_not_wait_for_the_job_lock() {
    let org = Org::new().await;
    let job = org.created(org.us_unit, json!({ "title": "T" })).await;
    let interviewer = org
        .member(
            "interviewer@example.com",
            org.us_unit,
            BusinessUnitRole::Interviewer,
        )
        .await;
    let lock = jobs_testing::lock_job(&org.app.pool, job_id(&job)).await;
    for (method, uri, body) in [
        (
            "PATCH",
            job_uri(org.us_unit, &job),
            json!({ "title": "Mine" }),
        ),
        (
            "PUT",
            format!("{}/openings", job_uri(org.us_unit, &job)),
            json!([{}]),
        ),
    ] {
        let response = tokio::time::timeout(
            Duration::from_secs(30),
            org.call(&interviewer, method, &uri, Some(body)),
        )
        .await
        .unwrap_or_else(|_| panic!("{method} {uri} waited for the job lock"));
        assert_problem(&response, 403, "forbidden");
    }
    drop(lock);
    // An unknown job is still `404` for the same caller.
    let unknown = org
        .call(
            &interviewer,
            "PATCH",
            &format!("{}/{}", jobs_uri(org.us_unit), JobId::new()),
            Some(json!({ "title": "Mine" })),
        )
        .await;
    assert_problem(&unknown, 404, "not-found");
}

#[tokio::test]
async fn creating_a_job_records_job_created_with_its_id_only() {
    let org = Org::new().await;
    let job = org
        .created(
            org.us_unit,
            json!({ "title": "Secret Project Lead", "description": "Confidential" }),
        )
        .await;
    // An edit records nothing in this slice.
    let edited = org
        .patch(org.us_unit, &job, json!({ "title": "Renamed" }))
        .await;
    assert_eq!(edited.status, 200, "{}", edited.text);
    let trail = org
        .call(
            &org.owner,
            "GET",
            &format!(
                "/v1/audit-logs?subject_kind=job&subject_id={}",
                job["id"].as_str().unwrap()
            ),
            None,
        )
        .await;
    assert_eq!(trail.status, 200, "{}", trail.text);
    let items = trail.json()["items"].as_array().unwrap().clone();
    assert_eq!(items.len(), 1, "{items:?}");
    let entry = &items[0];
    assert_eq!(entry["action"], "job.created");
    assert_eq!(entry["subject"], json!({ "kind": "job", "id": job["id"] }));
    assert_eq!(entry["business_unit_id"], org.us_unit.to_string());
    assert_eq!(entry["actor"]["kind"], "user");
    assert_eq!(entry["details"], json!({}));
    assert!(!trail.text.contains("Secret") && !trail.text.contains("Confidential"));
}

#[tokio::test]
async fn the_job_profile_lists_the_packs_contract_types_without_a_credential() {
    let app = AuthApp::new().await;
    let expected = [
        (
            "US",
            "us",
            vec![
                "full_time",
                "part_time",
                "temporary",
                "contractor",
                "internship",
            ],
        ),
        (
            "DE",
            "eu",
            vec![
                "permanent",
                "fixed_term",
                "part_time",
                "temporary_agency",
                "freelance",
                "internship",
            ],
        ),
        (
            "BR",
            "br",
            vec!["clt", "pj", "temporary", "internship", "apprentice"],
        ),
        (
            "JP",
            "generic",
            vec![
                "full_time",
                "part_time",
                "temporary",
                "contractor",
                "internship",
            ],
        ),
    ];
    for (country, pack, ids) in expected {
        let response =
            common::get(&app.router, &format!("/v1/countries/{country}/job-profile")).await;
        assert_eq!(response.status, 200, "{}", response.text);
        let body = response.json();
        assert_eq!(body["pack"], pack);
        assert_eq!(body["languages"], json!(["en-US", "pt-BR"]));
        let found: Vec<_> = body["contract_types"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["id"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(found, ids);
        assert!(
            body["contract_types"]
                .as_array()
                .unwrap()
                .iter()
                .all(|c| !c["label"].as_str().unwrap().is_empty())
        );
    }
    let br = common::get(&app.router, "/v1/countries/BR/job-profile")
        .await
        .json();
    assert_eq!(br["contract_types"][0]["label"], "CLT employment");
    for unknown in ["ZZ", "br", "BRA"] {
        let response =
            common::get(&app.router, &format!("/v1/countries/{unknown}/job-profile")).await;
        assert_problem(&response, 404, "not-found");
    }
}
