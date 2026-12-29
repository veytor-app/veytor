//! ATS-003 S3: the approval gate, the openings operations, and the permission rules of job
//! requisitions spec §7.2, §7.4, and §7.5.
//!
//! - AC 2: `jobs.approve` is held by owners, admins, and hiring managers, and appears in the
//!   role matrix a user reads.
//! - AC 3: an API key never approves or rejects, an organization-wide admin key included.
//! - AC 4: separation of duties: the submitter gets `403 self-approval-not-allowed`, another
//!   hiring manager approves, and an owner may approve their own submission, recorded as
//!   `self_approved`.
//! - AC 6: the openings state machine, as a property over arbitrary sequences of operations,
//!   against a reference model.
//! - AC 7: two concurrent approvals, and an approval racing a withdrawal, produce exactly one
//!   success and one `409 job-state-conflict`.
//! - AC 1: the readiness check, the audit rows, and the approvals list.

mod common;

use ats_core::auth::OrgRole;
use ats_core::auth::permissions::{ApiKeyGrant, BusinessUnitRole};
use ats_core::ids::{ApiKeyId, BusinessUnitId, JobId, OrganizationId};
use ats_core::jobs::testing as jobs_testing;
use ats_core::testing;
use proptest::prelude::*;
use proptest::test_runner::{Config, TestRunner};
use serde_json::{Value, json};
use uuid::Uuid;

use common::{AuthApp, TestResponse, call};

struct Org {
    app: AuthApp,
    id: OrganizationId,
    /// A `US` unit, paid in `USD`.
    unit: BusinessUnitId,
    owner: String,
    owner_id: ats_core::ids::UserId,
}

impl Org {
    async fn new() -> Self {
        Self::on(AuthApp::new().await).await
    }

    async fn on(app: AuthApp) -> Self {
        common::assert_rls_applies(&app.pool).await;
        let (id, unit) = testing::create_organization(&app.pool, "acme").await;
        let owner_id =
            testing::insert_user(&app.pool, id, "owner@example.com", OrgRole::Owner, None).await;
        let owner = common::session_for(&app.pool, id, owner_id).await;
        Self {
            app,
            id,
            unit,
            owner,
            owner_id,
        }
    }

    /// A signed-in member with `role` in the unit.
    async fn member(&self, email: &str, role: BusinessUnitRole) -> String {
        let user =
            testing::insert_user(&self.app.pool, self.id, email, OrgRole::Member, None).await;
        testing::insert_membership(&self.app.pool, self.id, user, self.unit, role).await;
        common::session_for(&self.app.pool, self.id, user).await
    }

    /// A signed-in organization admin.
    async fn admin(&self, email: &str) -> String {
        let user = testing::insert_user(&self.app.pool, self.id, email, OrgRole::Admin, None).await;
        common::session_for(&self.app.pool, self.id, user).await
    }

    /// An API key with `grant`, as it is presented in `Authorization: Bearer`.
    async fn key(&self, name: &str, grant: ApiKeyGrant) -> String {
        let token = ats_core::auth::api_keys::ApiKeyToken::generate();
        let presented = token.expose().to_owned();
        let mut tx = testing::tenant_tx(&self.app.pool, self.id).await;
        ats_core::repo::api_keys::create(
            &mut tx,
            &ats_core::repo::api_keys::NewApiKey {
                id: ApiKeyId::new(),
                token: &token,
                name,
                grant,
                created_by: self.owner_id,
                now: common::start_time(),
                expires_at: None,
            },
        )
        .await
        .expect("create key");
        tx.commit().await.unwrap();
        presented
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

    async fn call_key(
        &self,
        key: &str,
        method: &str,
        uri: &str,
        body: Option<Value>,
    ) -> TestResponse {
        let mut request = common::session_request(method, uri, None, body.as_ref());
        request.headers_mut().insert(
            "authorization",
            axum::http::HeaderValue::from_str(&format!("Bearer {key}")).unwrap(),
        );
        common::send(&self.app.router, request).await
    }

    /// A job with everything it needs to be submitted, created by `token`.
    async fn ready_job(&self, token: &str, title: &str, openings: usize) -> Value {
        let mut body = ready_body(title);
        body["openings"] = json!(vec![json!({}); openings]);
        let response = self
            .call(token, "POST", &jobs_uri(self.unit), Some(body))
            .await;
        assert_eq!(response.status, 201, "{}", response.text);
        response.json()
    }

    async fn get(&self, job: &Value) -> Value {
        let response = self
            .call(&self.owner, "GET", &job_uri(self.unit, job), None)
            .await;
        assert_eq!(response.status, 200, "{}", response.text);
        response.json()
    }

    async fn approvals(&self, job: &Value) -> Vec<Value> {
        let response = self
            .call(
                &self.owner,
                "GET",
                &format!("{}/approvals", job_uri(self.unit, job)),
                None,
            )
            .await;
        assert_eq!(response.status, 200, "{}", response.text);
        response.json()["items"].as_array().unwrap().clone()
    }

    /// `POST …/{operation}` as `token`.
    async fn op(
        &self,
        token: &str,
        job: &Value,
        operation: &str,
        body: Option<Value>,
    ) -> TestResponse {
        self.call(
            token,
            "POST",
            &format!("{}/{operation}", job_uri(self.unit, job)),
            body,
        )
        .await
    }

    async fn audit(&self, job: &Value) -> Vec<Value> {
        let response = self
            .call(
                &self.owner,
                "GET",
                &format!(
                    "/v1/audit-logs?subject_kind=job&subject_id={}&limit=100",
                    job["id"].as_str().unwrap()
                ),
                None,
            )
            .await;
        assert_eq!(response.status, 200, "{}", response.text);
        // The test clock stands still, so the trail's order among equal times is arbitrary:
        // sort by action name.
        let mut items = response.json()["items"].as_array().unwrap().clone();
        items.sort_by_key(|entry| entry["action"].as_str().unwrap().to_owned());
        items
    }
}

/// The content of a job that can be submitted: a US job in a state without a pay transparency
/// law.
async fn reevaluations(org: &Org, job: &Value) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM underway.task WHERE task_queue_name = 'fit.reevaluate_job'
           AND input -> 'step_input' ->> 'job_id' = $1",
    )
    .bind(job["id"].as_str().unwrap())
    .fetch_one(&org.app.pool)
    .await
    .expect("read the queue")
}

/// An application of `job` whose candidate has a resume waiting for its parse.
async fn insert_parsed_applicant(org: &Org, job: &Value) {
    let base = format!("/v1/business-units/{}", org.unit);
    let candidate = org
        .call(
            &org.owner,
            "POST",
            &format!("{base}/candidates"),
            Some(json!({ "full_name": "Ana Souza", "email": "ana@example.com" })),
        )
        .await;
    assert_eq!(candidate.status, 201, "{}", candidate.text);
    let candidate = candidate.json()["id"].as_str().unwrap().to_owned();
    let application = org
        .call(
            &org.owner,
            "POST",
            &format!("{}/applications", job_uri(org.unit, job)),
            Some(json!({ "candidate_id": candidate })),
        )
        .await;
    assert_eq!(application.status, 201, "{}", application.text);
    let document = uuid::Uuid::new_v4();
    for statement in [
        "INSERT INTO candidate_documents (id, organization_id, business_unit_id, candidate_id,
             kind, object_key, content_kind, size_bytes, sha256, created_at, channel,
             review_status)
         VALUES ($1, $2, $3, $4::uuid, 'resume', 'org/' || $2 || '/resumes/' || $1, 'pdf', 10,
             encode(sha256(convert_to($1::text, 'UTF8')), 'hex'), now(), 'staff_upload',
             'accepted')",
        "INSERT INTO resume_parses (id, organization_id, business_unit_id, candidate_id,
             document_id, status, extractor, parser_version, received_on, created_at)
         VALUES (gen_random_uuid(), $2, $3, $4::uuid, $1, 'pending', 'pdf_text', 'rp1',
             current_date, now())",
    ] {
        let mut tx = org.app.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query(statement)
            .bind(document)
            .bind(org.id.as_uuid())
            .bind(org.unit.as_uuid())
            .bind(&candidate)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
}

fn ready_body(title: &str) -> Value {
    json!({
        "title": title,
        "description": "Build and run the services.",
        "contract_type": "full_time",
        "location_subdivision_code": "US-TX",
        "requirements_json": { "criteria": [
            { "name": "Rust", "description": "Production services.", "weight": 60, "must_have": true },
            { "name": "SQL", "description": "", "weight": 40, "must_have": false },
        ] },
    })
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

fn pending_id(job: &Value) -> Value {
    job["pending_approval"]["id"].clone()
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

fn codes(response: &TestResponse) -> Vec<(String, String)> {
    response.json()["errors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["pointer"].as_str().unwrap().to_owned(),
                e["code"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

#[tokio::test]
async fn a_job_is_submitted_approved_and_opened_by_two_people() {
    let org = Org::new().await;
    let recruiter = org
        .member("recruiter@example.com", BusinessUnitRole::Recruiter)
        .await;
    let manager = org
        .member("manager@example.com", BusinessUnitRole::HiringManager)
        .await;
    let job = org.ready_job(&recruiter, "Platform Engineer", 2).await;

    let submitted = org.op(&recruiter, &job, "submit", None).await;
    assert_eq!(submitted.status, 200, "{}", submitted.text);
    let submitted = submitted.json();
    assert_eq!(submitted["status"], "pending_approval");
    assert_eq!(
        submitted["pending_approval"]["submitted_by"]["kind"],
        "user"
    );

    // While pending, nothing changes but through the workflow.
    let edit = org
        .call(
            &recruiter,
            "PATCH",
            &job_uri(org.unit, &job),
            Some(json!({ "title": "Renamed" })),
        )
        .await;
    assert_problem(&edit, 409, "job-state-conflict");
    let submit_again = org.op(&recruiter, &job, "submit", None).await;
    assert_problem(&submit_again, 409, "job-state-conflict");
    assert!(
        submit_again.json()["detail"]
            .as_str()
            .unwrap()
            .contains("pending_approval")
    );

    let approved = org
        .op(
            &manager,
            &job,
            "approve",
            Some(json!({ "approval_id": pending_id(&submitted), "comment": "Go ahead." })),
        )
        .await;
    assert_eq!(approved.status, 200, "{}", approved.text);
    let approved = approved.json();
    assert_eq!(approved["status"], "open");
    assert!(approved["pending_approval"].is_null());
    assert!(approved["opened_at"].is_string());
    assert_eq!(approved["headcount"]["open"], 2);
    // A job with no resume to score needs no job queue to open.
    assert_eq!(reevaluations(&org, &job).await, 0);

    let approvals = org.approvals(&job).await;
    assert_eq!(approvals.len(), 1);
    let approval = &approvals[0];
    assert_eq!(approval["decision"], "approved");
    assert_eq!(approval["headcount"], 2);
    assert_eq!(approval["comment"], "Go ahead.");
    assert_eq!(approval["self_approved"], false);
    assert_eq!(approval["decided_by"]["kind"], "user");
    assert!(
        approval["rules_version"]
            .as_str()
            .unwrap()
            .starts_with("jr1-")
    );
    assert_eq!(approval["id"], pending_id(&submitted));

    // The audit trail: IDs and closed values only, never the comment or any job text.
    let trail = org.audit(&job).await;
    let actions: Vec<&str> = trail
        .iter()
        .map(|e| e["action"].as_str().unwrap())
        .collect();
    assert_eq!(actions, ["job.approved", "job.created", "job.submitted"]);
    assert_eq!(trail[2]["details"]["headcount"], 2);
    assert_eq!(trail[2]["details"]["approval_id"], pending_id(&submitted));
    assert_eq!(trail[0]["details"]["self_approved"], false);
    let text = serde_json::to_string(&trail).unwrap();
    assert!(!text.contains("Go ahead") && !text.contains("Platform Engineer"));
}

#[tokio::test]
async fn approval_rechecks_readiness_under_the_current_rules() {
    use ats_core::country_packs::{CountryPackRegistry, PayTransparencyRule, RangeRequired};
    use ats_core::jobs::guardrail::RuleSets;
    use ats_core::jobs::workflow::{self, Approver, Context, WorkflowError};

    let org = Org::new().await;
    let job = org.ready_job(&org.owner, "Platform Engineer", 1).await;
    let submitted = org.op(&org.owner, &job, "submit", None).await;
    assert_eq!(submitted.status, 200, "{}", submitted.text);
    let approval_id = serde_json::from_value(pending_id(&submitted.json())).unwrap();

    let country = ats_core::country_packs::CountryCode::parse("US").unwrap();
    let pack = CountryPackRegistry::for_country(country);
    let rules = RuleSets {
        phrases: vec![CountryPackRegistry::baseline_job_rules(), pack.job_rules()],
        pay: PayTransparencyRule {
            range_required: RangeRequired::Always,
            range_required_rule: Some("us.pay.range_required"),
            ..pack.pay_transparency(country)
        },
        rules_version: "test-require-salary",
    };

    let mut tx = testing::tenant_tx(&org.app.pool, org.id).await;
    let error = workflow::testing::approve_with_rules(
        &mut tx,
        &Context {
            unit: org.unit,
            by: ats_core::repo::candidates::CreatedBy::User(org.owner_id),
            trace_id: None,
            now: common::start_time(),
            confirmed: None,
            indexing: Default::default(),
        },
        job_id(&job),
        approval_id,
        Approver {
            user_id: org.owner_id,
            owner: true,
        },
        &rules,
    )
    .await
    .unwrap_err();
    let WorkflowError::NotReady(issues) = error else {
        panic!("expected the updated rule to block approval, got {error:?}");
    };
    assert_eq!(issues.len(), 1);
    assert_eq!(issues[0].pointer, "/salary_min_cents");
    assert_eq!(issues[0].code, "compliance.us.pay.range_required");
    tx.commit().await.unwrap();

    assert_eq!(org.get(&job).await["status"], "pending_approval");
    let approvals = org.approvals(&job).await;
    assert_eq!(approvals.len(), 1);
    assert!(approvals[0]["decision"].is_null());
    assert!(
        org.audit(&job)
            .await
            .iter()
            .all(|entry| entry["action"] != "job.approved")
    );
}

#[tokio::test]
async fn an_incomplete_job_lists_everything_it_lacks_at_once() {
    let org = Org::new().await;
    let job = org
        .call(
            &org.owner,
            "POST",
            &jobs_uri(org.unit),
            Some(json!({ "title": "Bare", "workplace_type": "remote" })),
        )
        .await
        .json();
    let response = org.op(&org.owner, &job, "submit", None).await;
    assert_problem(&response, 422, "job-not-ready");
    let found = codes(&response);
    for expected in [
        ("/description", "job.description_required"),
        ("/contract_type", "job.contract_type_required"),
        ("/requirements_json/criteria", "job.criteria_required"),
        // A remote US job needs a range, whatever its subdivision.
        ("/salary_min_cents", "compliance.us.pay.range_required"),
    ] {
        assert!(
            found.contains(&(expected.0.to_owned(), expected.1.to_owned())),
            "{expected:?} in {found:?}"
        );
    }
    // Nothing changed: still a draft, no approval.
    assert_eq!(org.get(&job).await["status"], "draft");
    assert!(org.approvals(&job).await.is_empty());

    // A `block` finding in the text stops a submission, with the rule's code and the field.
    let job = org.ready_job(&org.owner, "Sales", 1).await;
    let edit = org
        .call(
            &org.owner,
            "PATCH",
            &job_uri(org.unit, &job),
            Some(json!({ "description": "Men only." })),
        )
        .await;
    assert_eq!(edit.status, 200, "{}", edit.text);
    let blocked = org.op(&org.owner, &job, "submit", None).await;
    assert_problem(&blocked, 422, "job-not-ready");
    let found = codes(&blocked);
    assert!(
        found
            .iter()
            .any(|(pointer, code)| pointer == "/description" && code.starts_with("compliance.")),
        "{found:?}"
    );
    assert!(!blocked.text.contains("Men only"), "{}", blocked.text);
}

#[tokio::test]
async fn a_rejection_needs_a_comment_and_returns_the_job_to_draft_with_it() {
    let org = Org::new().await;
    let recruiter = org
        .member("recruiter@example.com", BusinessUnitRole::Recruiter)
        .await;
    let manager = org
        .member("manager@example.com", BusinessUnitRole::HiringManager)
        .await;
    let job = org.ready_job(&recruiter, "Analyst", 1).await;
    let pending = org.op(&recruiter, &job, "submit", None).await.json();
    let approval = pending_id(&pending);

    for body in [
        json!({ "approval_id": approval }),
        json!({ "approval_id": approval, "comment": "   " }),
    ] {
        let response = org.op(&manager, &job, "reject", Some(body)).await;
        assert_problem(&response, 422, "validation-failed");
        // A missing member is a malformed body; a blank one names the comment.
        let errors = response.json()["errors"].clone();
        let pointer = errors[0]["pointer"].as_str().unwrap().to_owned();
        assert!(pointer.is_empty() || pointer == "/comment", "{errors}");
    }
    let too_long = org
        .op(
            &manager,
            &job,
            "reject",
            Some(json!({ "approval_id": approval, "comment": "x".repeat(1001) })),
        )
        .await;
    assert_problem(&too_long, 422, "validation-failed");
    // Still pending after the refusals.
    assert_eq!(org.get(&job).await["status"], "pending_approval");

    // A rejection of an approval that is not the pending one, or of a job that is not pending.
    let wrong = org
        .op(
            &manager,
            &job,
            "reject",
            Some(json!({ "approval_id": uuid::Uuid::new_v4(), "comment": "No." })),
        )
        .await;
    assert_problem(&wrong, 409, "job-state-conflict");

    let rejected = org
        .op(
            &manager,
            &job,
            "reject",
            Some(json!({ "approval_id": approval, "comment": "Needs a salary range." })),
        )
        .await;
    assert_eq!(rejected.status, 200, "{}", rejected.text);
    let rejected = rejected.json();
    assert_eq!(rejected["status"], "draft");
    assert!(rejected["pending_approval"].is_null());
    let approvals = org.approvals(&job).await;
    assert_eq!(approvals[0]["decision"], "rejected");
    assert_eq!(approvals[0]["comment"], "Needs a salary range.");
    // The same approval cannot be decided again.
    let again = org
        .op(
            &manager,
            &job,
            "reject",
            Some(json!({ "approval_id": approval, "comment": "Again." })),
        )
        .await;
    assert_problem(&again, 409, "job-state-conflict");

    // After rejection, a later submission appears first and the earlier decision survives.
    org.app.clock.advance(std::time::Duration::from_secs(1));
    let submitted = org.op(&recruiter, &job, "submit", None).await.json();
    assert_ne!(pending_id(&submitted), approval);
    let approved = org
        .op(
            &manager,
            &job,
            "approve",
            Some(json!({ "approval_id": pending_id(&submitted) })),
        )
        .await;
    assert_eq!(approved.status, 200, "{}", approved.text);
    let approvals = org.approvals(&job).await;
    assert_eq!(approvals.len(), 2);
    assert_eq!(approvals[0]["decision"], "approved");
    assert_eq!(approvals[1]["decision"], "rejected");
}

#[tokio::test]
async fn a_withdrawal_marks_the_approval_withdrawn() {
    let org = Org::new().await;
    let recruiter = org
        .member("recruiter@example.com", BusinessUnitRole::Recruiter)
        .await;
    let job = org.ready_job(&recruiter, "Analyst", 1).await;
    let withdrawn = org.op(&recruiter, &job, "withdraw", None).await;
    assert_problem(&withdrawn, 409, "job-state-conflict");
    org.op(&recruiter, &job, "submit", None).await;
    let withdrawn = org.op(&recruiter, &job, "withdraw", None).await;
    assert_eq!(withdrawn.status, 200, "{}", withdrawn.text);
    assert_eq!(withdrawn.json()["status"], "draft");
    let approvals = org.approvals(&job).await;
    assert_eq!(approvals[0]["decision"], "withdrawn");
    assert_eq!(approvals[0]["decided_by"]["kind"], "user");
    let trail = org.audit(&job).await;
    assert!(trail.iter().any(|entry| entry["action"] == "job.withdrawn"));
}

#[tokio::test]
async fn separation_of_duties_lets_an_owner_but_nobody_else_approve_their_own_submission() {
    let org = Org::new().await;
    let manager_a = org
        .member("manager-a@example.com", BusinessUnitRole::HiringManager)
        .await;
    let admin = org.admin("admin@example.com").await;

    // An admin submits and may not approve: another approver may.
    let job = org.ready_job(&admin, "Designer", 1).await;
    let submitted = org.op(&admin, &job, "submit", None).await.json();
    let own = org
        .op(
            &admin,
            &job,
            "approve",
            Some(json!({ "approval_id": pending_id(&submitted) })),
        )
        .await;
    assert_problem(&own, 403, "self-approval-not-allowed");
    assert_eq!(org.get(&job).await["status"], "pending_approval");
    let other = org
        .op(
            &manager_a,
            &job,
            "approve",
            Some(json!({ "approval_id": pending_id(&submitted) })),
        )
        .await;
    assert_eq!(other.status, 200, "{}", other.text);
    assert_eq!(org.approvals(&job).await[0]["self_approved"], false);

    // An owner approves their own submission, and it is recorded.
    let job = org.ready_job(&org.owner, "Writer", 1).await;
    let submitted = org.op(&org.owner, &job, "submit", None).await.json();
    let approved = org
        .op(
            &org.owner,
            &job,
            "approve",
            Some(json!({ "approval_id": pending_id(&submitted) })),
        )
        .await;
    assert_eq!(approved.status, 200, "{}", approved.text);
    assert_eq!(org.approvals(&job).await[0]["self_approved"], true);
    let trail = org.audit(&job).await;
    let approved = trail
        .iter()
        .find(|entry| entry["action"] == "job.approved")
        .expect("job.approved");
    assert_eq!(approved["details"]["self_approved"], true);
}

#[tokio::test]
async fn an_api_key_never_approves_or_rejects() {
    let org = Org::new().await;
    let manager = org
        .member("manager@example.com", BusinessUnitRole::HiringManager)
        .await;
    let admin_key = org.key("admin key", ApiKeyGrant::OrganizationAdmin).await;
    let manager_key = org
        .key(
            "manager key",
            ApiKeyGrant::BusinessUnit {
                business_unit_id: org.unit,
                role: BusinessUnitRole::HiringManager,
            },
        )
        .await;
    let recruiter_key = org
        .key(
            "recruiter key",
            ApiKeyGrant::BusinessUnit {
                business_unit_id: org.unit,
                role: BusinessUnitRole::Recruiter,
            },
        )
        .await;

    // A key with `jobs.manage` creates and submits a job: its principal is recorded as a key.
    let created = org
        .call_key(
            &admin_key,
            "POST",
            &jobs_uri(org.unit),
            Some(ready_body("Key job")),
        )
        .await;
    assert_eq!(created.status, 201, "{}", created.text);
    let job = created.json();
    let submitted = org
        .call_key(
            &admin_key,
            "POST",
            &format!("{}/submit", job_uri(org.unit, &job)),
            None,
        )
        .await;
    assert_eq!(submitted.status, 200, "{}", submitted.text);
    let submitted = submitted.json();
    assert_eq!(
        submitted["pending_approval"]["submitted_by"]["kind"],
        "api_key"
    );

    for key in [&admin_key, &manager_key, &recruiter_key] {
        for (operation, body) in [
            ("approve", json!({ "approval_id": pending_id(&submitted) })),
            (
                "reject",
                json!({ "approval_id": pending_id(&submitted), "comment": "No." }),
            ),
        ] {
            let response = org
                .call_key(
                    key,
                    "POST",
                    &format!("{}/{operation}", job_uri(org.unit, &job)),
                    Some(body),
                )
                .await;
            assert_problem(&response, 403, "forbidden");
        }
    }
    assert_eq!(org.get(&job).await["status"], "pending_approval");

    // A person approves what a key submitted: nobody submitted it as a user, so no exception
    // is needed, and the record names the key as the submitter.
    let approved = org
        .op(
            &manager,
            &job,
            "approve",
            Some(json!({ "approval_id": pending_id(&submitted) })),
        )
        .await;
    assert_eq!(approved.status, 200, "{}", approved.text);
    let approvals = org.approvals(&job).await;
    assert_eq!(approvals[0]["submitted_by"]["kind"], "api_key");
    assert_eq!(approvals[0]["decided_by"]["kind"], "user");
    assert_eq!(approvals[0]["self_approved"], false);
}

#[tokio::test]
async fn jobs_approve_is_in_the_role_matrix_users_read() {
    let org = Org::new().await;
    let roles = org.call(&org.owner, "GET", "/v1/roles", None).await;
    assert_eq!(roles.status, 200, "{}", roles.text);
    let text = roles.text;
    assert!(text.contains("jobs.approve"), "{text}");
    let body: Value = serde_json::from_str(&text).unwrap();
    let rows = body["permissions"].as_array().expect("permissions");
    let row = rows
        .iter()
        .find(|row| row["id"] == "jobs.approve")
        .unwrap_or_else(|| panic!("a jobs.approve row in {text}"));
    let rendered = row.to_string();
    assert!(rendered.contains("hiring_manager"), "{rendered}");
    assert!(!rendered.contains("recruiter"), "{rendered}");
    // No key grant lists it.
    let grants = row["api_key_grants"].as_array().expect("api key grants");
    assert!(grants.is_empty(), "{rendered}");
    // An interviewer and a recruiter are refused before anything else.
    let recruiter = org
        .member("recruiter@example.com", BusinessUnitRole::Recruiter)
        .await;
    let job = org.ready_job(&recruiter, "Analyst", 1).await;
    let submitted = org.op(&recruiter, &job, "submit", None).await.json();
    let refused = org
        .op(
            &recruiter,
            &job,
            "approve",
            Some(json!({ "approval_id": pending_id(&submitted) })),
        )
        .await;
    assert_problem(&refused, 403, "forbidden");
    let interviewer = org
        .member("interviewer@example.com", BusinessUnitRole::Interviewer)
        .await;
    for (operation, body) in [("submit", None), ("close", None)] {
        let response = org.op(&interviewer, &job, operation, body).await;
        assert_problem(&response, 403, "forbidden");
    }
}

#[tokio::test]
async fn withdrawal_can_target_an_approval_and_preserves_empty_requests() {
    let org = Org::new().await;
    let job = org.ready_job(&org.owner, "Platform Engineer", 1).await;
    let first = org.op(&org.owner, &job, "submit", None).await;
    assert_eq!(first.status, 200, "{}", first.text);
    let old_approval = pending_id(&first.json());
    assert!(old_approval.is_string());

    let legacy = org.op(&org.owner, &job, "withdraw", None).await;
    assert_eq!(legacy.status, 200, "{}", legacy.text);
    assert_eq!(legacy.json()["status"], "draft");

    let second = org.op(&org.owner, &job, "submit", None).await;
    assert_eq!(second.status, 200, "{}", second.text);
    let current_approval = pending_id(&second.json());
    assert!(current_approval.is_string());
    assert_ne!(current_approval, old_approval);
    let job_before = org.get(&job).await;
    let history_before = org.approvals(&job).await;
    let audit_before = org.audit(&job).await;

    let stale = org
        .op(
            &org.owner,
            &job,
            "withdraw",
            Some(json!({ "approval_id": old_approval })),
        )
        .await;
    assert_problem(&stale, 409, "job-state-conflict");
    for invalid in [
        Value::Null,
        json!({}),
        json!({ "approval_id": null }),
        json!({ "approval_id": "not-a-uuid" }),
        json!([current_approval]),
    ] {
        let response = org.op(&org.owner, &job, "withdraw", Some(invalid)).await;
        assert_problem(&response, 422, "validation-failed");
    }

    let uri = format!("{}/withdraw", job_uri(org.unit, &job));
    let request = common::session_request("POST", &uri, Some(&org.owner), None);
    let (mut parts, _) = request.into_parts();
    let json_type = axum::http::HeaderValue::from_static("application/json");
    parts
        .headers
        .insert(axum::http::header::CONTENT_TYPE, json_type.clone());
    let malformed = axum::http::Request::from_parts(parts, axum::body::Body::from("{"));
    assert_problem(
        &common::send(&org.app.router, malformed).await,
        400,
        "malformed-request",
    );

    let request = common::session_request("POST", &uri, Some(&org.owner), None);
    let (parts, _) = request.into_parts();
    let without_type = axum::http::Request::from_parts(parts, axum::body::Body::from("{}"));
    assert_problem(
        &common::send(&org.app.router, without_type).await,
        415,
        "unsupported-media-type",
    );

    assert_eq!(org.get(&job).await, job_before);
    assert_eq!(org.approvals(&job).await, history_before);
    assert_eq!(org.audit(&job).await, audit_before);

    let matching = org
        .op(
            &org.owner,
            &job,
            "withdraw",
            Some(json!({ "approval_id": current_approval })),
        )
        .await;
    assert_eq!(matching.status, 200, "{}", matching.text);
    assert_eq!(matching.json()["status"], "draft");
    let entry = org
        .approvals(&job)
        .await
        .into_iter()
        .find(|entry| entry["id"] == current_approval)
        .expect("the targeted approval remains in history");
    assert_eq!(entry["decision"], "withdrawn");

    // A Content-Type header alone does not make a zero-length body a supplied request.
    let third = org.op(&org.owner, &job, "submit", None).await;
    assert_eq!(third.status, 200, "{}", third.text);
    let mut empty = common::session_request("POST", &uri, Some(&org.owner), None);
    empty
        .headers_mut()
        .insert(axum::http::header::CONTENT_TYPE, json_type);
    let response = common::send(&org.app.router, empty).await;
    assert_eq!(response.status, 200, "{}", response.text);
    assert_eq!(response.json()["status"], "draft");
}

#[tokio::test]
async fn staff_reads_keep_the_pending_approval_from_the_same_snapshot_as_the_job() {
    use ats_core::jobs::workflow::{self, Context};
    use ats_core::repo::candidates::CreatedBy;

    let org = Org::new().await;
    let job = org.ready_job(&org.owner, "Platform Engineer", 1).await;
    for path in [job_uri(org.unit, &job), jobs_uri(org.unit)] {
        let submitted = org.op(&org.owner, &job, "submit", None).await;
        assert_eq!(submitted.status, 200, "{}", submitted.text);
        let approval = pending_id(&submitted.json());
        assert!(approval.is_string());

        let mut writer = testing::tenant_tx(&org.app.pool, org.id).await;
        // Let staff read the pending job, then pause the read at its openings.
        testing::execute_plain(
            &mut writer,
            "LOCK TABLE job_openings IN ACCESS EXCLUSIVE MODE",
        )
        .await;
        let pid = testing::backend_pid(&mut writer).await;
        let router = org.app.router.clone();
        let token = org.owner.clone();
        let is_list = path == jobs_uri(org.unit);
        let mut read = tokio::spawn(async move {
            let response = call(&router, "GET", &path, &token, None).await;
            (response.status, response.text)
        });
        testing::until_waiters_on_or_done(&org.app.pool, pid, 1, &mut read).await;

        workflow::withdraw(
            &mut writer,
            &Context {
                unit: org.unit,
                by: CreatedBy::User(org.owner_id),
                trace_id: None,
                now: common::start_time(),
                confirmed: None,
                indexing: Default::default(),
            },
            job_id(&job),
            None,
        )
        .await
        .unwrap();
        writer.commit().await.unwrap();

        let (status, body) = read.await.unwrap();
        assert_eq!(status, 200, "{body}");
        let response: Value = serde_json::from_str(&body).unwrap();
        let item = if is_list {
            &response["items"][0]
        } else {
            &response
        };
        assert_eq!(item["status"], "pending_approval");
        assert_eq!(pending_id(item), approval);
        let current = org.get(&job).await;
        assert_eq!(current["status"], "draft");
        assert!(current["pending_approval"].is_null());
    }
}

/// Spec §7.4, "Races": every transition is a conditional change of the current status.
#[tokio::test]
async fn racing_decisions_have_exactly_one_winner() {
    assert_racing_decisions(Org::new().await).await;
}

#[tokio::test]
async fn racing_decisions_have_exactly_one_winner_with_a_repeatable_read_default() {
    let app = AuthApp::with_repeatable_read(None).await;
    let default: String = sqlx::query_scalar("SHOW default_transaction_isolation")
        .fetch_one(&app.pool)
        .await
        .unwrap();
    assert_eq!(default, "repeatable read");
    assert_racing_decisions(Org::on(app).await).await;
}

async fn assert_racing_decisions(org: Org) {
    let manager_a = org
        .member("manager-a@example.com", BusinessUnitRole::HiringManager)
        .await;
    let manager_b = org
        .member("manager-b@example.com", BusinessUnitRole::HiringManager)
        .await;
    let recruiter = org
        .member("recruiter@example.com", BusinessUnitRole::Recruiter)
        .await;

    for case in ["approve-approve", "approve-withdraw", "approve-reject"] {
        let job = org.ready_job(&recruiter, case, 1).await;
        let submitted = org.op(&recruiter, &job, "submit", None).await.json();
        let approval = pending_id(&submitted);
        // Hold the job's row lock, start both requests, and release it once both wait: they
        // then run one after the other, whatever the order.
        let mut lock = jobs_testing::lock_job(&org.app.pool, job_id(&job)).await;
        let pid = lock.backend_pid().await;
        let approve = |token: String| {
            let router = org.app.router.clone();
            let uri = format!("{}/approve", job_uri(org.unit, &job));
            let body = json!({ "approval_id": approval });
            tokio::spawn(async move {
                common::send(
                    &router,
                    common::session_request("POST", &uri, Some(&token), Some(&body)),
                )
                .await
            })
        };
        let first = approve(manager_a.clone());
        let second: tokio::task::JoinHandle<TestResponse> = match case {
            "approve-approve" => approve(manager_b.clone()),
            "approve-withdraw" => {
                let router = org.app.router.clone();
                let uri = format!("{}/withdraw", job_uri(org.unit, &job));
                let token = recruiter.clone();
                tokio::spawn(async move {
                    common::send(
                        &router,
                        common::session_request("POST", &uri, Some(&token), None),
                    )
                    .await
                })
            }
            _ => {
                let router = org.app.router.clone();
                let uri = format!("{}/reject", job_uri(org.unit, &job));
                let token = manager_b.clone();
                let body = json!({ "approval_id": approval, "comment": "No." });
                tokio::spawn(async move {
                    common::send(
                        &router,
                        common::session_request("POST", &uri, Some(&token), Some(&body)),
                    )
                    .await
                })
            }
        };
        testing::until_waiters_on(&org.app.pool, pid, 2).await;
        drop(lock);
        let (first, second) = (first.await.unwrap(), second.await.unwrap());
        let statuses = [first.status.as_u16(), second.status.as_u16()];
        assert_eq!(
            statuses.iter().filter(|s| **s == 200).count(),
            1,
            "{case}: {statuses:?} {} {}",
            first.text,
            second.text
        );
        let loser = if first.status == 200 { &second } else { &first };
        assert_problem(loser, 409, "job-state-conflict");
        // Exactly one approval row, decided once.
        let approvals = org.approvals(&job).await;
        assert_eq!(approvals.len(), 1, "{case}");
        assert!(approvals[0]["decision"].is_string(), "{case}");
        let status = org.get(&job).await["status"].as_str().unwrap().to_owned();
        let decision = approvals[0]["decision"].as_str().unwrap();
        match decision {
            "approved" => assert_eq!(status, "open", "{case}"),
            _ => assert_eq!(status, "draft", "{case}"),
        }
    }
}

#[tokio::test]
async fn openings_fill_cancel_and_reopen_and_the_job_follows_them() {
    let org = Org::new().await;
    let job = org.ready_job(&org.owner, "Support", 2).await;
    let opening = |job: &Value, n: usize| job["openings"][n]["id"].as_str().unwrap().to_owned();
    let (a, b) = (opening(&job, 0), opening(&job, 1));
    let opening_op = |id: String, operation: &'static str| {
        let uri = format!("{}/openings/{id}/{operation}", job_uri(org.unit, &job));
        let owner = org.owner.clone();
        let router = org.app.router.clone();
        async move {
            common::send(
                &router,
                common::session_request("POST", &uri, Some(&owner), None),
            )
            .await
        }
    };

    // Not while the job is a draft or pending.
    let early = opening_op(a.clone(), "fill").await;
    assert_problem(&early, 409, "job-state-conflict");
    org.op(&org.owner, &job, "submit", None).await;
    let early = opening_op(a.clone(), "cancel").await;
    assert_problem(&early, 409, "job-state-conflict");
    let pending = org.get(&job).await;
    let approved = org
        .op(
            &org.owner,
            &job,
            "approve",
            Some(json!({ "approval_id": pending_id(&pending) })),
        )
        .await;
    assert_eq!(approved.status, 200, "{}", approved.text);

    insert_parsed_applicant(&org, &job).await;

    // An unknown opening, and an opening of another job, are `404`.
    let unknown = opening_op(uuid::Uuid::new_v4().to_string(), "fill").await;
    assert_problem(&unknown, 404, "not-found");
    let not_a_uuid = opening_op("nope".to_owned(), "fill").await;
    assert_problem(&not_a_uuid, 404, "not-found");

    let filled = opening_op(a.clone(), "fill").await;
    assert_eq!(filled.status, 200, "{}", filled.text);
    assert_eq!(filled.json()["status"], "open");
    assert_eq!(filled.json()["headcount"]["filled"], 1);
    // A filled opening cannot be filled or cancelled again; an open one cannot be reopened.
    assert_problem(
        &opening_op(a.clone(), "fill").await,
        409,
        "job-state-conflict",
    );
    assert_problem(
        &opening_op(a.clone(), "cancel").await,
        409,
        "job-state-conflict",
    );
    assert_problem(
        &opening_op(b.clone(), "reopen").await,
        409,
        "job-state-conflict",
    );

    // The last open opening is cancelled: another is filled, so the job is `filled`.
    let cancelled = opening_op(b.clone(), "cancel").await;
    assert_eq!(cancelled.status, 200, "{}", cancelled.text);
    let body = cancelled.json();
    assert_eq!(body["status"], "filled");
    assert!(body["filled_at"].is_string());
    assert_eq!(body["headcount"]["cancelled"], 1);
    // A cancelled opening is never reopened.
    assert_problem(
        &opening_op(b.clone(), "reopen").await,
        409,
        "job-state-conflict",
    );

    // A hire that fell through: the filled opening reopens and the job is open again.
    let reopened = opening_op(a.clone(), "reopen").await;
    assert_eq!(reopened.status, 200, "{}", reopened.text);
    let body = reopened.json();
    assert_eq!(body["status"], "open");
    assert!(body["filled_at"].is_null());
    // Opening it again with a resume to score asks for its applications to be scored.
    assert_eq!(reevaluations(&org, &job).await, 1);

    // Cancelling the only open opening of a job with nothing filled closes it.
    let closed = opening_op(a.clone(), "cancel").await;
    assert_eq!(closed.json()["status"], "closed");
    assert!(closed.json()["closed_at"].is_string());
    // Closed is final.
    for operation in ["submit", "withdraw", "unpublish", "close"] {
        let response = org.op(&org.owner, &job, operation, None).await;
        assert_problem(&response, 409, "job-state-conflict");
    }
    assert_problem(&opening_op(a, "reopen").await, 409, "job-state-conflict");

    let trail = org.audit(&job).await;
    let actions: Vec<&str> = trail
        .iter()
        .map(|e| e["action"].as_str().unwrap())
        .collect();
    assert_eq!(
        actions,
        [
            "job.approved",
            "job.closed",
            "job.created",
            "job.filled",
            "job.opening_cancelled",
            "job.opening_cancelled",
            "job.opening_filled",
            "job.opening_reopened",
            "job.submitted",
        ]
    );
}

#[tokio::test]
async fn unpublish_and_close_move_the_job_and_its_openings() {
    let org = Org::new().await;
    let job = org.ready_job(&org.owner, "Support", 2).await;
    // Neither applies to a draft, but a draft can be closed.
    assert_problem(
        &org.op(&org.owner, &job, "unpublish", None).await,
        409,
        "job-state-conflict",
    );
    let pending = org.op(&org.owner, &job, "submit", None).await.json();
    // A pending job can be neither unpublished nor closed: it is withdrawn or decided.
    for operation in ["unpublish", "close"] {
        assert_problem(
            &org.op(&org.owner, &job, operation, None).await,
            409,
            "job-state-conflict",
        );
    }
    org.op(
        &org.owner,
        &job,
        "approve",
        Some(json!({ "approval_id": pending_id(&pending) })),
    )
    .await;

    let unpublished = org.op(&org.owner, &job, "unpublish", None).await;
    assert_eq!(unpublished.status, 200, "{}", unpublished.text);
    let body = unpublished.json();
    assert_eq!(body["status"], "draft");
    assert_eq!(body["headcount"]["open"], 2);
    assert!(body["opened_at"].is_string(), "the latest approval stays");

    // It is approved again, as a new submission.
    let pending = org.op(&org.owner, &job, "submit", None).await.json();
    let approved = org
        .op(
            &org.owner,
            &job,
            "approve",
            Some(json!({ "approval_id": pending_id(&pending) })),
        )
        .await;
    assert_eq!(approved.status, 200, "{}", approved.text);
    assert_eq!(org.approvals(&job).await.len(), 2);

    let closed = org.op(&org.owner, &job, "close", None).await;
    assert_eq!(closed.status, 200, "{}", closed.text);
    let body = closed.json();
    assert_eq!(body["status"], "closed");
    assert!(body["closed_at"].is_string());
    assert_eq!(body["headcount"]["cancelled"], 2);
    assert_eq!(body["headcount"]["open"], 0);
    let trail = org.audit(&job).await;
    let last = trail
        .iter()
        .find(|entry| entry["action"] == "job.closed")
        .expect("job.closed");
    assert_eq!(
        last["details"],
        json!({ "previous_status": "open", "cancelled_openings": 2 })
    );
    assert!(
        trail
            .iter()
            .any(|entry| entry["action"] == "job.unpublished")
    );

    // A draft is closed without ever being approved.
    let draft = org.ready_job(&org.owner, "Never opened", 1).await;
    let closed = org.op(&org.owner, &draft, "close", None).await;
    assert_eq!(closed.status, 200, "{}", closed.text);
    assert_eq!(closed.json()["status"], "closed");
    assert_eq!(closed.json()["headcount"]["cancelled"], 1);
}

/// Where one operation of the state machine property can start.
#[derive(Debug, Clone, Copy)]
enum Op {
    Submit,
    Withdraw,
    Approve,
    Reject,
    Unpublish,
    Close,
    Fill(usize),
    Cancel(usize),
    Reopen(usize),
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        Just(Op::Submit),
        Just(Op::Withdraw),
        Just(Op::Approve),
        Just(Op::Reject),
        Just(Op::Unpublish),
        Just(Op::Close),
        (0usize..5).prop_map(Op::Fill),
        (0usize..5).prop_map(Op::Cancel),
        (0usize..5).prop_map(Op::Reopen),
    ]
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum J {
    Draft,
    Pending,
    Open,
    Closed,
    Filled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum O {
    Open,
    Filled,
    Cancelled,
}

/// The reference model of spec §7.4 and §7.5, written from the tables, not from the module.
#[derive(Debug, Clone)]
struct Model {
    status: J,
    openings: Vec<O>,
    approved_once: bool,
}

impl Model {
    fn follow(&mut self) {
        if matches!(self.status, J::Open | J::Filled) {
            self.status = if self.openings.contains(&O::Open) {
                J::Open
            } else if self.openings.contains(&O::Filled) {
                J::Filled
            } else {
                J::Closed
            };
        }
    }

    /// Applies `op`; whether it is allowed.
    fn apply(&mut self, op: Op) -> bool {
        match op {
            Op::Submit if self.status == J::Draft => self.status = J::Pending,
            Op::Withdraw | Op::Reject if self.status == J::Pending => self.status = J::Draft,
            Op::Approve if self.status == J::Pending => {
                self.status = J::Open;
                self.approved_once = true;
            }
            Op::Unpublish if self.status == J::Open => self.status = J::Draft,
            Op::Close if matches!(self.status, J::Draft | J::Open) => {
                self.status = J::Closed;
                for opening in &mut self.openings {
                    if *opening == O::Open {
                        *opening = O::Cancelled;
                    }
                }
            }
            Op::Fill(i) | Op::Cancel(i)
                if self.status == J::Open && self.openings.get(i) == Some(&O::Open) =>
            {
                self.openings[i] = if matches!(op, Op::Fill(_)) {
                    O::Filled
                } else {
                    O::Cancelled
                };
                self.follow();
            }
            Op::Reopen(i)
                if matches!(self.status, J::Open | J::Filled)
                    && self.openings.get(i) == Some(&O::Filled) =>
            {
                self.openings[i] = O::Open;
                self.follow();
            }
            _ => return false,
        }
        true
    }
}

fn status_of(text: &str) -> J {
    match text {
        "draft" => J::Draft,
        "pending_approval" => J::Pending,
        "open" => J::Open,
        "closed" => J::Closed,
        "filled" => J::Filled,
        other => panic!("status {other}"),
    }
}

fn opening_status(text: &str) -> O {
    match text {
        "open" => O::Open,
        "filled" => O::Filled,
        "cancelled" => O::Cancelled,
        other => panic!("opening status {other}"),
    }
}

/// Spec §9 S3 criterion 6: for arbitrary sequences of operations on jobs of 1 to 5 openings,
/// the API's results match the reference model, and after every step the invariants hold.
async fn run_sequence(org: &Org, openings: usize, ops: Vec<Op>) {
    let job = org.ready_job(&org.owner, "Sequence", openings).await;
    let opening_ids: Vec<String> = job["openings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["id"].as_str().unwrap().to_owned())
        .collect();
    let mut model = Model {
        status: J::Draft,
        openings: vec![O::Open; openings],
        approved_once: false,
    };
    let mut ever_cancelled: Vec<usize> = Vec::new();
    for (step, op) in ops.into_iter().enumerate() {
        let before = org.get(&job).await;
        let allowed = model.apply(op);
        // The approval to decide: the pending one, or a stranger's when there is none.
        let approval = if before["pending_approval"].is_null() {
            json!(uuid::Uuid::new_v4())
        } else {
            before["pending_approval"]["id"].clone()
        };
        let response = match op {
            Op::Submit => org.op(&org.owner, &job, "submit", None).await,
            Op::Withdraw => org.op(&org.owner, &job, "withdraw", None).await,
            Op::Approve => {
                org.op(
                    &org.owner,
                    &job,
                    "approve",
                    Some(json!({ "approval_id": approval })),
                )
                .await
            }
            Op::Reject => {
                org.op(
                    &org.owner,
                    &job,
                    "reject",
                    Some(json!({ "approval_id": approval, "comment": "No." })),
                )
                .await
            }
            Op::Unpublish => org.op(&org.owner, &job, "unpublish", None).await,
            Op::Close => org.op(&org.owner, &job, "close", None).await,
            Op::Fill(i) | Op::Cancel(i) | Op::Reopen(i) => {
                let name = match op {
                    Op::Fill(_) => "fill",
                    Op::Cancel(_) => "cancel",
                    _ => "reopen",
                };
                let id = opening_ids
                    .get(i)
                    .cloned()
                    .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
                org.call(
                    &org.owner,
                    "POST",
                    &format!("{}/openings/{id}/{name}", job_uri(org.unit, &job)),
                    None,
                )
                .await
            }
        };
        let what = format!("step {step} {op:?}: {} {}", response.status, response.text);
        let unknown_opening =
            matches!(op, Op::Fill(i) | Op::Cancel(i) | Op::Reopen(i) if i >= openings);
        if unknown_opening {
            assert_problem(&response, 404, "not-found");
        } else if allowed {
            assert_eq!(response.status, 200, "{what}");
        } else {
            assert_problem(&response, 409, "job-state-conflict");
        }
        let after = org.get(&job).await;
        if !allowed {
            assert_eq!(after, before, "a refused operation changed the job: {what}");
        }
        // The model and the API agree.
        assert_eq!(
            status_of(after["status"].as_str().unwrap()),
            model.status,
            "{what}"
        );
        let stored: Vec<O> = after["openings"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| opening_status(o["status"].as_str().unwrap()))
            .collect();
        assert_eq!(stored, model.openings, "{what}");
        // The invariants.
        let count = |status| stored.iter().filter(|s| **s == status).count();
        if model.status == J::Open {
            assert!(
                count(O::Open) >= 1,
                "an open job has an open opening: {what}"
            );
        }
        if model.status == J::Filled {
            assert_eq!(count(O::Open), 0, "{what}");
            assert!(count(O::Filled) >= 1, "{what}");
            assert!(
                model.approved_once,
                "a job is filled only after an approval: {what}"
            );
        }
        assert_eq!(
            after["filled_at"].is_string(),
            model.status == J::Filled,
            "filled_at is set exactly while filled: {what}"
        );
        assert_eq!(
            after["closed_at"].is_string(),
            model.status == J::Closed,
            "closed_at is set exactly while closed: {what}"
        );
        for &i in &ever_cancelled {
            assert_eq!(
                stored[i],
                O::Cancelled,
                "a cancelled opening never reopens: {what}"
            );
        }
        for (i, status) in stored.iter().enumerate() {
            if *status == O::Cancelled && !ever_cancelled.contains(&i) {
                ever_cancelled.push(i);
            }
        }
        if matches!(
            before["status"].as_str(),
            Some("draft" | "pending_approval")
        ) && !matches!(op, Op::Close)
        {
            let before_openings: Vec<&Value> = before["openings"]
                .as_array()
                .unwrap()
                .iter()
                .map(|o| &o["status"])
                .collect();
            let after_openings: Vec<&Value> = after["openings"]
                .as_array()
                .unwrap()
                .iter()
                .map(|o| &o["status"])
                .collect();
            if !matches!(op, Op::Approve) {
                assert_eq!(
                    before_openings, after_openings,
                    "openings of a draft or pending job change only through PUT and close: {what}"
                );
            }
        }
        let approvals = org.approvals(&job).await;
        let pending = approvals.iter().filter(|a| a["decision"].is_null()).count();
        assert_eq!(
            pending,
            usize::from(model.status == J::Pending),
            "at most one pending approval, exactly while pending: {what}"
        );
    }
}

#[test]
fn the_openings_state_machine_matches_its_reference_model() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let org = runtime.block_on(Org::new());
    let mut runner = TestRunner::new(Config {
        cases: 24,
        failure_persistence: None,
        ..Config::default()
    });
    let result = runner.run(
        &(1usize..=5, prop::collection::vec(op(), 1..=24)),
        |(openings, ops)| {
            runtime.block_on(run_sequence(&org, openings, ops));
            Ok(())
        },
    );
    if let Err(err) = result {
        panic!("{err}");
    }
}

/// Runs one two-ID statement in `organization`, so that a test can name its people and set up
/// records the API never writes.
async fn execute(org: &Org, organization: OrganizationId, sql: &str, first: Uuid, second: Uuid) {
    let mut tx = testing::tenant_tx(&org.app.pool, organization).await;
    let changed = testing::try_execute(&mut tx, sql, first, second)
        .await
        .expect("statement");
    assert_eq!(changed, 1, "{sql}");
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn the_history_names_who_submitted_and_who_decided() {
    const RENAME_USER: &str =
        "UPDATE users SET display_name = 'Robin Recruiter' WHERE id = $1 AND $2::uuid IS NOT NULL";
    const DEACTIVATE_USER: &str =
        "UPDATE users SET status = 'deactivated' WHERE id = $1 AND $2::uuid IS NOT NULL";
    const REVOKE_KEY: &str =
        "UPDATE api_keys SET revoked_at = now() WHERE name = 'Hiring integration'
             AND organization_id = $1 AND $2::uuid IS NOT NULL";

    let org = Org::new().await;
    let recruiter_id = testing::insert_user(
        &org.app.pool,
        org.id,
        "robin@example.com",
        OrgRole::Member,
        None,
    )
    .await;
    testing::insert_membership(
        &org.app.pool,
        org.id,
        recruiter_id,
        org.unit,
        BusinessUnitRole::Recruiter,
    )
    .await;
    let recruiter = common::session_for(&org.app.pool, org.id, recruiter_id).await;
    execute(
        &org,
        org.id,
        RENAME_USER,
        recruiter_id.as_uuid(),
        recruiter_id.as_uuid(),
    )
    .await;
    let reader = org
        .member("reader@example.com", BusinessUnitRole::Recruiter)
        .await;
    let key = org
        .key("Hiring integration", ApiKeyGrant::OrganizationAdmin)
        .await;

    let job = org.ready_job(&recruiter, "Analyst", 1).await;
    let submit = format!("{}/submit", job_uri(org.unit, &job));
    let withdraw = format!("{}/withdraw", job_uri(org.unit, &job));
    assert_eq!(
        org.call_key(&key, "POST", &submit, None).await.status,
        200,
        "the key submits"
    );
    assert_eq!(
        org.call_key(&key, "POST", &withdraw, None).await.status,
        200
    );
    // Submissions of one instant order by ID, which is random.
    org.app.clock.advance(std::time::Duration::from_secs(1));
    assert_eq!(org.op(&recruiter, &job, "submit", None).await.status, 200);

    execute(
        &org,
        org.id,
        DEACTIVATE_USER,
        recruiter_id.as_uuid(),
        recruiter_id.as_uuid(),
    )
    .await;
    execute(&org, org.id, REVOKE_KEY, org.id.as_uuid(), org.id.as_uuid()).await;

    // A reader of the job who may not list users reads the names, and no email address.
    let response = org
        .call(
            &reader,
            "GET",
            &format!("{}/approvals", job_uri(org.unit, &job)),
            None,
        )
        .await;
    assert_eq!(response.status, 200, "{}", response.text);
    assert!(!response.text.contains('@'), "{}", response.text);
    let items = response.json()["items"].clone();
    assert_eq!(items[0]["submitted_by_name"], "Robin Recruiter");
    assert!(items[0]["decided_by"].is_null());
    assert!(
        items[0]
            .as_object()
            .unwrap()
            .contains_key("decided_by_name")
    );
    assert!(items[0]["decided_by_name"].is_null());
    assert_eq!(items[1]["submitted_by_name"], "Hiring integration");
    assert_eq!(items[1]["decided_by_name"], "Hiring integration");

    // IDs of another organization's user and key, which the API never writes, give no name.
    let (other, _) = testing::create_organization(&org.app.pool, "globex").await;
    let other_user = testing::insert_user(
        &org.app.pool,
        other,
        "other@example.com",
        OrgRole::Owner,
        None,
    )
    .await;
    let other_key = ApiKeyId::new();
    let token = ats_core::auth::api_keys::ApiKeyToken::generate();
    let mut tx = testing::tenant_tx(&org.app.pool, other).await;
    ats_core::repo::api_keys::create(
        &mut tx,
        &ats_core::repo::api_keys::NewApiKey {
            id: other_key,
            token: &token,
            name: "Globex key",
            grant: ApiKeyGrant::OrganizationAdmin,
            created_by: other_user,
            now: common::start_time(),
            expires_at: None,
        },
    )
    .await
    .expect("create key");
    tx.commit().await.unwrap();

    let approval = |index: usize| Uuid::parse_str(items[index]["id"].as_str().unwrap()).unwrap();
    execute(
        &org,
        org.id,
        "UPDATE job_approvals SET submitted_by = jsonb_build_object('kind', 'user', 'id', $2)
         WHERE id = $1",
        approval(0),
        other_user.as_uuid(),
    )
    .await;
    execute(
        &org,
        org.id,
        "UPDATE job_approvals SET submitted_by = jsonb_build_object('kind', 'api_key', 'id', $2),
             decided_by = jsonb_build_object('kind', 'api_key', 'id', $2)
         WHERE id = $1",
        approval(1),
        other_key.as_uuid(),
    )
    .await;
    let approvals = org.approvals(&job).await;
    assert!(approvals[0]["submitted_by_name"].is_null());
    assert!(approvals[1]["submitted_by_name"].is_null());
    assert!(approvals[1]["decided_by_name"].is_null());
}
