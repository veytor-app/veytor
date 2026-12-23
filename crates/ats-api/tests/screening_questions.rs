//! ATS-008 S1a: `GET` and `PUT /v1/business-units/{business_unit_id}/jobs/{job_id}/screening-questions`
//! (async screening spec §5.2, §7.4, decision P7).
//!
//! - AC 4: a question about pregnancy is refused in `en-US` and in `pt-BR` with the knockout
//!   finding; a criterion that rewards a protected characteristic is refused at its own pointer;
//!   a `warn` finding is returned and stored.
//! - AC 5: `jobs.read` reads, `jobs.manage` writes; an interviewer and a hiring manager get
//!   `403` on the write; a closed or filled job is `409 job-state-conflict`.
//! - AC 6: the audit row carries the job ID and the number of questions, never a text.

mod common;

use ats_core::auth::OrgRole;
use ats_core::auth::permissions::BusinessUnitRole;
use ats_core::ids::{BusinessUnitId, JobId, OrganizationId};
use ats_core::jobs::JobStatus;
use ats_core::jobs::testing as jobs_testing;
use ats_core::testing;
use serde_json::{Value, json};

use common::{AuthApp, TestResponse, call};

struct Org {
    app: AuthApp,
    id: OrganizationId,
    unit: BusinessUnitId,
    other_unit: BusinessUnitId,
    owner: String,
}

impl Org {
    async fn new(slug: &str) -> Self {
        Self::with_app(slug, AuthApp::new().await).await
    }

    async fn with_app(slug: &str, app: AuthApp) -> Self {
        let (id, unit) = testing::create_organization(&app.pool, slug).await;
        let other_unit = testing::create_business_unit(&app.pool, id, "Other unit").await;
        let owner_id =
            testing::insert_user(&app.pool, id, "owner@example.com", OrgRole::Owner, None).await;
        let owner = common::session_for(&app.pool, id, owner_id).await;
        Self {
            app,
            id,
            unit,
            other_unit,
            owner,
        }
    }

    async fn member(&self, email: &str, unit: BusinessUnitId, role: BusinessUnitRole) -> String {
        let user =
            testing::insert_user(&self.app.pool, self.id, email, OrgRole::Member, None).await;
        testing::insert_membership(&self.app.pool, self.id, user, unit, role).await;
        common::session_for(&self.app.pool, self.id, user).await
    }

    async fn job(&self, unit: BusinessUnitId, body: Value) -> String {
        let response = call(
            &self.app.router,
            "POST",
            &format!("/v1/business-units/{unit}/jobs"),
            &self.owner,
            Some(body),
        )
        .await;
        assert_eq!(response.status, 201, "{}", response.text);
        response.json()["id"].as_str().unwrap().to_owned()
    }

    async fn us_job(&self) -> String {
        self.job(self.unit, json!({ "title": "Cook" })).await
    }

    async fn br_job(&self) -> String {
        self.job(
            self.unit,
            json!({ "title": "Cook", "language": "pt-BR", "location_country_code": "BR", "currency": "BRL" }),
        )
        .await
    }

    async fn put(&self, token: &str, job: &str, body: Value) -> TestResponse {
        call(
            &self.app.router,
            "PUT",
            &uri(self.unit, job),
            token,
            Some(body),
        )
        .await
    }

    async fn get(&self, token: &str, job: &str) -> TestResponse {
        call(&self.app.router, "GET", &uri(self.unit, job), token, None).await
    }
}

fn uri(unit: BusinessUnitId, job: &str) -> String {
    format!("/v1/business-units/{unit}/jobs/{job}/screening-questions")
}

fn question(text: &str) -> Value {
    json!({ "text": text, "criteria": [{ "text": "Names a concrete project" }] })
}

fn findings(response: &TestResponse) -> Vec<(String, String)> {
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

async fn stored(org: &Org) -> Vec<String> {
    testing::snapshot(&org.app.pool, "screening_question_sets").await
}

#[tokio::test]
async fn a_set_is_saved_read_and_replaced() {
    let org = Org::new("sq-a").await;
    let job = org.us_job().await;
    let missing = org.get(&org.owner, &job).await;
    assert_eq!(missing.status, 404, "{}", missing.text);

    let keep = uuid::Uuid::new_v4().to_string();
    let saved = org
        .put(
            &org.owner,
            &job,
            json!({ "questions": [
                { "id": keep, "text": "  Tell us about a project you led. ",
                  "criteria": [{ "text": "Names the goal" }, { "text": "Says what they did" }],
                  "follow_up": "Could you give an example?" },
                question("What drew you to this role?"),
            ] }),
        )
        .await;
    assert_eq!(saved.status, 200, "{}", saved.text);
    let body = saved.json();
    assert_eq!(body["job_id"], job);
    let questions = body["questions"].as_array().unwrap();
    assert_eq!(questions.len(), 2);
    assert_eq!(questions[0]["id"], keep);
    assert_eq!(questions[0]["text"], "Tell us about a project you led.");
    assert_eq!(questions[0]["criteria"].as_array().unwrap().len(), 2);
    assert_eq!(questions[0]["follow_up"], "Could you give an example?");
    assert_eq!(questions[1]["follow_up"], Value::Null);
    assert!(questions[1]["id"].as_str().is_some());
    assert!(questions[1]["criteria"][0]["id"].as_str().is_some());
    assert_eq!(body["compliance"]["blocking"], false);
    assert_eq!(body["compliance"]["findings"], json!([]));

    let read = org.get(&org.owner, &job).await;
    assert_eq!(read.status, 200, "{}", read.text);
    assert_eq!(read.json(), body);

    // The second save replaces the first: still one set per job.
    let replaced = org
        .put(
            &org.owner,
            &job,
            json!({ "questions": [question("One question only?")] }),
        )
        .await;
    assert_eq!(replaced.status, 200, "{}", replaced.text);
    assert_eq!(replaced.json()["id"], body["id"]);
    assert_eq!(replaced.json()["questions"].as_array().unwrap().len(), 1);
    assert_eq!(stored(&org).await.len(), 1);
}

#[tokio::test]
async fn a_question_about_pregnancy_is_refused_in_both_languages() {
    let org = Org::new("sq-preg").await;
    let us = org.us_job().await;
    let br = org.br_job().await;
    let pregnancy_pt =
        include_str!("../../ats-core/src/country_packs/generic/job_vectors.pt-BR.tsv")
            .lines()
            .find_map(|line| {
                let mut fields = line.split('\t');
                (fields.next() == Some("generic.knockout.pregnancy"))
                    .then(|| fields.next().unwrap())
            })
            .expect("Portuguese pregnancy vector");
    for (job, text, pointer) in [
        (&us, "Are you pregnant?", "/questions/0/text"),
        (&br, pregnancy_pt, "/questions/0/text"),
    ] {
        let response = org
            .put(&org.owner, job, json!({ "questions": [question(text)] }))
            .await;
        let found = findings(&response);
        assert_eq!(
            found,
            [(
                pointer.to_owned(),
                "compliance.generic.knockout.pregnancy".to_owned()
            )],
            "{text}"
        );
        assert!(
            !response.text.contains(text),
            "the text is never echoed: {}",
            response.text
        );
        assert!(!response.text.contains("pregnant"), "{}", response.text);
    }
    assert!(stored(&org).await.is_empty());
}

#[tokio::test]
async fn a_criterion_that_rewards_a_protected_characteristic_is_refused_at_its_pointer() {
    let org = Org::new("sq-crit").await;
    let job = org.us_job().await;
    let response = org
        .put(
            &org.owner,
            &job,
            json!({ "questions": [
                question("What is your experience?"),
                { "text": "Why this role?", "criteria": [{ "text": "Mentions a team" }, { "text": "Men preferred" }] },
            ] }),
        )
        .await;
    assert_eq!(
        findings(&response),
        [(
            "/questions/1/criteria/1/text".to_owned(),
            "compliance.generic.sex.preference".to_owned()
        )]
    );
    // The follow-up is checked like the question.
    let response = org
        .put(
            &org.owner,
            &job,
            json!({ "questions": [{
                "text": "Why this role?",
                "criteria": [{ "text": "Mentions a team" }],
                "follow_up": "Are you planning to become pregnant?",
            }] }),
        )
        .await;
    assert_eq!(
        findings(&response),
        [(
            "/questions/0/follow_up".to_owned(),
            "compliance.generic.knockout.pregnancy".to_owned()
        )]
    );
    assert!(stored(&org).await.is_empty());
}

#[tokio::test]
async fn a_warning_is_stored_and_returned() {
    let org = Org::new("sq-warn").await;
    let job = org.us_job().await;
    let response = org
        .put(
            &org.owner,
            &job,
            json!({ "questions": [{
                "text": "Tell us about your last role.",
                "criteria": [{ "text": "Younger than 30" }],
            }] }),
        )
        .await;
    assert_eq!(response.status, 200, "{}", response.text);
    let compliance = &response.json()["compliance"];
    assert_eq!(compliance["blocking"], false);
    let found = compliance["findings"].as_array().unwrap();
    assert!(!found.is_empty(), "{compliance}");
    assert_eq!(found[0]["severity"], "warn");
    assert_eq!(found[0]["pointer"], "/questions/0/criteria/0/text");
    assert_eq!(stored(&org).await.len(), 1);
    // A read computes the same findings.
    assert_eq!(
        org.get(&org.owner, &job).await.json()["compliance"],
        *compliance
    );
}

#[tokio::test]
async fn invalid_sets_are_rejected_with_codes() {
    let org = Org::new("sq-invalid").await;
    let job = org.us_job().await;
    let eleven: Vec<Value> = (0..11)
        .map(|i| question(&format!("Question {i}?")))
        .collect();
    let cases = [
        (json!({ "questions": [] }), "/questions", "questions.count"),
        (
            json!({ "questions": eleven }),
            "/questions",
            "questions.count",
        ),
        (
            json!({ "questions": [question("")] }),
            "/questions/0/text",
            "question.invalid_length",
        ),
        (
            json!({ "questions": [{ "text": "Why?", "criteria": [] }] }),
            "/questions/0/criteria",
            "criteria.count",
        ),
        (
            json!({ "questions": [{ "text": "Why?", "criteria": [{ "text": "x".repeat(201) }] }] }),
            "/questions/0/criteria/0/text",
            "criterion.invalid_length",
        ),
        (
            json!({ "questions": [{ "text": "Why?", "criteria": [{ "text": "x" }], "follow_up": "f".repeat(301) }] }),
            "/questions/0/follow_up",
            "follow_up.invalid_length",
        ),
    ];
    for (body, pointer, code) in cases {
        let response = org.put(&org.owner, &job, body).await;
        assert_eq!(findings(&response), [(pointer.to_owned(), code.to_owned())]);
    }
    for body in [
        json!({}),
        json!({ "questions": [{ "text": "Why?", "criteria": [{ "text": "x", "weight": 1 }] }] }),
        json!({ "questions": [], "extra": true }),
    ] {
        assert_eq!(org.put(&org.owner, &job, body).await.status, 422);
    }
    assert!(stored(&org).await.is_empty());
}

#[tokio::test]
async fn only_jobs_manage_writes_and_jobs_read_reads() {
    let org = Org::new("sq-roles").await;
    let job = org.us_job().await;
    let recruiter = org
        .member("rec@example.com", org.unit, BusinessUnitRole::Recruiter)
        .await;
    let manager = org
        .member("hm@example.com", org.unit, BusinessUnitRole::HiringManager)
        .await;
    let interviewer = org
        .member("iv@example.com", org.unit, BusinessUnitRole::Interviewer)
        .await;
    let elsewhere = org
        .member(
            "el@example.com",
            org.other_unit,
            BusinessUnitRole::Recruiter,
        )
        .await;
    let body = json!({ "questions": [question("Why this role?")] });

    for (who, token) in [("hiring manager", &manager), ("interviewer", &interviewer)] {
        let denied = org.put(token, &job, body.clone()).await;
        assert_eq!(denied.status, 403, "{who}: {}", denied.text);
        assert_eq!(
            org.get(token, &job).await.status,
            404,
            "{who} reads: no set yet"
        );
    }
    assert!(stored(&org).await.is_empty());
    assert_eq!(org.put(&recruiter, &job, body.clone()).await.status, 200);
    for token in [&manager, &interviewer, &recruiter] {
        assert_eq!(org.get(token, &job).await.status, 200);
    }
    // A member of another unit does not see this unit at all.
    assert_eq!(org.get(&elsewhere, &job).await.status, 403);
    assert_eq!(org.put(&elsewhere, &job, body.clone()).await.status, 403);
    // No credential: 401.
    let anonymous = common::send(
        &org.app.router,
        common::session_request("GET", &uri(org.unit, &job), None, None),
    )
    .await;
    assert_eq!(anonymous.status, 401);
}

#[tokio::test]
async fn a_closed_or_filled_job_takes_no_new_questions() {
    let org = Org::new("sq-state").await;
    let job = org.us_job().await;
    let id = JobId::from_uuid(job.parse().unwrap());
    let body = json!({ "questions": [question("Why this role?")] });
    for status in [
        JobStatus::Draft,
        JobStatus::PendingApproval,
        JobStatus::Open,
    ] {
        jobs_testing::set_job_status(&org.app.pool, id, status, common::start_time()).await;
        assert_eq!(
            org.put(&org.owner, &job, body.clone()).await.status,
            200,
            "{status:?}"
        );
    }
    let before = stored(&org).await;
    for status in [JobStatus::Closed, JobStatus::Filled] {
        jobs_testing::set_job_status(&org.app.pool, id, status, common::start_time()).await;
        let refused = org
            .put(
                &org.owner,
                &job,
                json!({ "questions": [question("Another?")] }),
            )
            .await;
        assert_eq!(refused.status, 409, "{status:?}: {}", refused.text);
        assert_eq!(
            refused.json()["type"],
            "urn:talvoro:problem:job-state-conflict"
        );
        assert_eq!(
            org.get(&org.owner, &job).await.status,
            200,
            "a closed job's set stays readable"
        );
    }
    assert_eq!(stored(&org).await, before);
}

#[tokio::test]
async fn another_units_or_organizations_job_is_not_found() {
    let org = Org::new("sq-scope").await;
    let other = Org::new("sq-scope-other").await;
    let job = org.us_job().await;
    let body = json!({ "questions": [question("Why this role?")] });
    // A job of this organization named in another unit's path; a job of another organization.
    for (unit, token) in [(org.other_unit, &org.owner)] {
        let path = uri(unit, &job);
        let response = call(&org.app.router, "PUT", &path, token, Some(body.clone())).await;
        assert_eq!(response.status, 404, "{}", response.text);
        assert_eq!(
            call(&org.app.router, "GET", &path, token, None)
                .await
                .status,
            404
        );
    }
    let foreign = call(
        &other.app.router,
        "PUT",
        &uri(other.unit, &job),
        &other.owner,
        Some(body.clone()),
    )
    .await;
    assert_eq!(foreign.status, 404, "{}", foreign.text);
    let malformed = org.put(&org.owner, "not-a-uuid", body).await;
    assert_eq!(malformed.status, 404);
    assert!(stored(&org).await.is_empty());
}

#[tokio::test]
async fn keys_write_with_jobs_manage_in_their_unit() {
    let org = Org::with_app("sq-keys", AuthApp::with_repeatable_read(None).await).await;
    let job = org.us_job().await;
    let body = json!({ "questions": [question("Why this role?")] });
    let make = |grant: Value| {
        let (router, owner) = (org.app.router.clone(), org.owner.clone());
        async move {
            call(
                &router,
                "POST",
                "/v1/api-keys",
                &owner,
                Some(json!({ "name": format!("k {}", uuid::Uuid::new_v4().simple()), "grant": grant })),
            )
            .await
            .json()["key"]
                .as_str()
                .unwrap()
                .to_owned()
        }
    };
    let admin = make(json!({ "role": "admin" })).await;
    let recruiter = make(json!({ "role": "recruiter", "business_unit_id": org.unit })).await;
    let interviewer = make(json!({ "role": "interviewer", "business_unit_id": org.unit })).await;
    let other_unit = make(json!({ "role": "recruiter", "business_unit_id": org.other_unit })).await;
    let send = |key: String, method: &'static str, body: Option<Value>| {
        let router = org.app.router.clone();
        let path = uri(org.unit, &job);
        async move {
            let builder = axum::http::Request::builder()
                .method(method)
                .uri(path)
                .header("authorization", format!("Bearer {key}"));
            let request = match body {
                Some(body) => builder
                    .header("content-type", "application/json")
                    .body(axum::body::Body::from(body.to_string()))
                    .unwrap(),
                None => builder.body(axum::body::Body::empty()).unwrap(),
            };
            common::send(&router, common::from_peer(request, common::PEER)).await
        }
    };
    assert_eq!(
        send(interviewer.clone(), "PUT", Some(body.clone()))
            .await
            .status,
        403
    );
    assert_eq!(
        send(other_unit.clone(), "PUT", Some(body.clone()))
            .await
            .status,
        404
    );
    assert!(stored(&org).await.is_empty());
    assert_eq!(send(recruiter, "PUT", Some(body.clone())).await.status, 200);
    assert_eq!(send(admin, "PUT", Some(body.clone())).await.status, 200);
    assert_eq!(send(interviewer, "GET", None).await.status, 200);
}

#[tokio::test]
async fn the_audit_row_has_the_job_and_the_count_and_no_text() {
    let org = Org::new("sq-audit").await;
    let job = org.us_job().await;
    let secret_question = "CANARY-question-text about the road";
    let response = org
        .put(
            &org.owner,
            &job,
            json!({ "questions": [
                { "text": secret_question, "criteria": [{ "text": "CANARY-criterion" }], "follow_up": "CANARY-follow-up" },
                question("Second?"),
            ] }),
        )
        .await;
    assert_eq!(response.status, 200, "{}", response.text);
    let rows: Vec<Value> = testing::snapshot(&org.app.pool, "audit_logs")
        .await
        .iter()
        .map(|row| serde_json::from_str::<Value>(row).unwrap())
        .filter(|row| row["action"] == "screening.questions_updated")
        .collect();
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row["subject"], json!({ "kind": "job", "id": job }));
    assert_eq!(row["details"], json!({ "job_id": job, "questions": 2 }));
    assert_eq!(row["business_unit_id"], org.unit.to_string());
    assert!(!row.to_string().contains("CANARY"), "{row}");
}

async fn recruiter_key(org: &Org) -> (ats_core::ids::ApiKeyId, String) {
    let response = call(
        &org.app.router,
        "POST",
        "/v1/api-keys",
        &org.owner,
        Some(json!({"name": "Screening integration", "grant": {"role": "recruiter", "business_unit_id": org.unit}})),
    ).await;
    assert_eq!(response.status, 201, "{}", response.text);
    let body = response.json();
    (
        ats_core::ids::ApiKeyId::from_uuid(
            body["api_key"]["id"].as_str().unwrap().parse().unwrap(),
        ),
        body["key"].as_str().unwrap().to_owned(),
    )
}

async fn put_with_key(org: &Org, job: &str, key: &str) -> TestResponse {
    let request = axum::http::Request::builder()
        .method("PUT")
        .uri(uri(org.unit, job))
        .header("authorization", format!("Bearer {key}"))
        .header("content-type", "application/json")
        .body(axum::body::Body::from(
            json!({"questions": [question("Why this role?")]}).to_string(),
        ))
        .unwrap();
    common::send(&org.app.router, common::from_peer(request, common::PEER)).await
}

#[tokio::test]
async fn an_archive_that_wins_the_organization_lock_hides_the_unit_on_put() {
    use ats_core::repo;
    use std::time::Duration;

    for key in [false, true] {
        let org = Org::with_app("sq-archive", AuthApp::with_repeatable_read(None).await).await;
        let job = org.us_job().await;
        let token = if key {
            recruiter_key(&org).await.1
        } else {
            org.member("rec@example.com", org.unit, BusinessUnitRole::Recruiter)
                .await
        };
        let before = testing::snapshot(&org.app.pool, "audit_logs").await;
        let mut held = testing::tenant_tx(&org.app.pool, org.id).await;
        repo::organizations::lock(&mut held).await.unwrap();
        let pid = testing::backend_pid(&mut held).await;
        let request = async {
            if key {
                put_with_key(&org, &job, &token).await
            } else {
                org.put(
                    &token,
                    &job,
                    json!({"questions": [question("Why this role?")]}),
                )
                .await
            }
        };
        let archive = async {
            testing::until_someone_waits_on(&org.app.pool, pid).await;
            assert!(
                repo::business_units::archive(&mut held, org.unit, common::start_time())
                    .await
                    .unwrap()
            );
            held.commit().await.unwrap();
        };
        let (late, ()) = tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(request, archive)
        })
        .await
        .expect("request waited for the organization");
        assert_eq!(late.status, 404, "{}", late.text);
        assert_eq!(testing::snapshot(&org.app.pool, "audit_logs").await, before);
        assert!(stored(&org).await.is_empty());

        let owner = org
            .put(
                &org.owner,
                &job,
                json!({"questions": [question("Why this role?")]}),
            )
            .await;
        assert_eq!(owner.status, 200, "{}", owner.text);
    }
}

#[tokio::test]
async fn a_key_revoked_while_put_waits_records_no_activity_or_write() {
    use ats_core::repo;
    use std::time::Duration;

    let org = Org::new("sq-key-late").await;
    let job = org.us_job().await;
    let (id, key) = recruiter_key(&org).await;
    let before = testing::snapshot(&org.app.pool, "audit_logs").await;
    let mut held = testing::tenant_tx(&org.app.pool, org.id).await;
    repo::organizations::lock(&mut held).await.unwrap();
    let pid = testing::backend_pid(&mut held).await;
    let revoke = async {
        testing::until_someone_waits_on(&org.app.pool, pid).await;
        assert!(
            repo::api_keys::revoke(&mut held, id, common::start_time())
                .await
                .unwrap()
        );
        held.commit().await.unwrap();
    };
    let (late, ()) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(put_with_key(&org, &job, &key), revoke)
    })
    .await
    .expect("key request waited for the organization");
    assert_eq!(late.status, 401, "{}", late.text);
    assert!(stored(&org).await.is_empty());
    assert_eq!(testing::snapshot(&org.app.pool, "audit_logs").await, before);
    let mut tx = testing::tenant_tx(&org.app.pool, org.id).await;
    assert_eq!(
        repo::api_keys::get(&mut tx, id)
            .await
            .unwrap()
            .unwrap()
            .last_used_at,
        None
    );
    tx.commit().await.unwrap();

    let (fresh_id, fresh_key) = recruiter_key(&org).await;
    let accepted = put_with_key(&org, &job, &fresh_key).await;
    assert_eq!(accepted.status, 200, "{}", accepted.text);
    let mut tx = testing::tenant_tx(&org.app.pool, org.id).await;
    assert_eq!(
        repo::api_keys::get(&mut tx, fresh_id)
            .await
            .unwrap()
            .unwrap()
            .last_used_at,
        Some(common::start_time())
    );
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn a_session_expiring_while_put_waits_does_not_extend_activity() {
    use ats_core::repo;
    use std::time::Duration;

    let org = Org::new("sq-session-late").await;
    let job = org.us_job().await;
    let recruiter = testing::insert_user(
        &org.app.pool,
        org.id,
        "rec@example.com",
        OrgRole::Member,
        None,
    )
    .await;
    testing::insert_membership(
        &org.app.pool,
        org.id,
        recruiter,
        org.unit,
        BusinessUnitRole::Recruiter,
    )
    .await;
    let start = common::start_time();
    let token = testing::insert_session(&org.app.pool, org.id, recruiter, start).await;
    let principal = ats_core::auth::sessions::resolve(&org.app.pool, &token, start)
        .await
        .unwrap()
        .unwrap();
    let mut held = testing::tenant_tx(&org.app.pool, org.id).await;
    let times = repo::sessions::share_times(&mut held, principal.0.session_id())
        .await
        .unwrap()
        .unwrap();
    held.commit().await.unwrap();
    let mut held = testing::tenant_tx(&org.app.pool, org.id).await;
    repo::organizations::lock(&mut held).await.unwrap();
    let pid = testing::backend_pid(&mut held).await;
    let expiry = times.idle_expires_at;
    let before = testing::snapshot(&org.app.pool, "sessions").await;
    let audits = testing::snapshot(&org.app.pool, "audit_logs").await;
    org.app.clock.set(
        expiry
            .checked_sub(jiff::SignedDuration::from_secs(1))
            .unwrap(),
    );
    let release = async {
        testing::until_someone_waits_on(&org.app.pool, pid).await;
        org.app.clock.set(expiry);
        held.commit().await.unwrap();
    };
    let body = json!({"questions": [question("Why this role?")]});
    let (late, ()) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(org.put(token.cookie_value(), &job, body.clone()), release)
    })
    .await
    .expect("session request waited for the organization");
    assert_eq!(late.status, 401, "{}", late.text);
    assert!(stored(&org).await.is_empty());
    assert_eq!(testing::snapshot(&org.app.pool, "audit_logs").await, audits);
    assert_eq!(testing::snapshot(&org.app.pool, "sessions").await, before);

    let fresh = testing::insert_session(
        &org.app.pool,
        org.id,
        recruiter,
        expiry
            .checked_sub(jiff::SignedDuration::from_secs(120))
            .unwrap(),
    )
    .await;
    let accepted = org.put(fresh.cookie_value(), &job, body).await;
    assert_eq!(accepted.status, 200, "{}", accepted.text);
    let principal = ats_core::auth::sessions::resolve(&org.app.pool, &fresh, expiry)
        .await
        .unwrap()
        .unwrap();
    let mut tx = testing::tenant_tx(&org.app.pool, org.id).await;
    assert_eq!(
        repo::sessions::share_times(&mut tx, principal.0.session_id())
            .await
            .unwrap()
            .unwrap()
            .last_seen_at,
        expiry
    );
    tx.commit().await.unwrap();
}
