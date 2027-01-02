//! ATS-015 S1: the offers API, the human approval gate, and the dispatch lock (offers spec §7.2 to
//! §7.5 and §7.13 to §7.16). Races use two requests on two connections; no test waits on a clock.

mod common;
#[path = "../../ats-core/tests/email_support/mod.rs"]
mod email_support;

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ats_core::ai::ManualClock;
use ats_core::auth::OrgRole;
use ats_core::auth::permissions::{ApiKeyGrant, BusinessUnitRole};
use ats_core::db::DbError;
use ats_core::email::{
    BoxFuture, EmailError, EmailSender, Mailbox, OutboundEmail, RecordingEmailSender, SentEmail,
    SmtpSender,
};
use ats_core::ids::{
    ApiKeyId, ApplicationId, BusinessUnitId, CandidateId, JobId, JobOfferId, JobOpeningId,
    OrganizationId, PipelineStageId, UserId,
};
use ats_core::jobs::workflow;
use ats_core::offers::delivery::{self, Outcome, Settings};
use ats_core::offers::links::{OfferLink, OfferLinkKey};
use ats_core::offers::recovery;
use ats_core::offers::{self, Context, OfferError};
use ats_core::pipeline::applications::{ApplicationError, Move, MoveItem, move_stage};
use ats_core::queue::{OfferEmailInput, OfferEmailQueue};
use ats_core::repo;
use ats_core::repo::candidates::CreatedBy;
use ats_core::tenancy::TenantTx;
use ats_core::testing;
use ats_core::testing::mailpit::Mailpit;
use ats_workers::offers::OfferEmailProducer;
use ats_workers::stage_entry::{StageEntryJob, StageEntrySettings};
use jiff::SignedDuration;
use proptest::prelude::*;
use proptest::test_runner::{Config, TestRunner};
use serde_json::{Value, json};

use common::{AuthApp, TestResponse, call};
use email_support::{Captured, Fixture, MockResend};

struct Person {
    id: UserId,
    token: String,
}

struct World {
    /// Shared with the other organizations of the same database.
    app: std::sync::Arc<AuthApp>,
    org: OrganizationId,
    /// A `US` unit, paid in `USD`.
    unit: BusinessUnitId,
    owner: Person,
    recruiter: Person,
    manager: Person,
    job: Value,
    candidates: std::sync::atomic::AtomicUsize,
}

/// A candidate's application with the opening an offer would reserve.
struct Applied {
    candidate: String,
    application: String,
}

fn text(value: &Value) -> String {
    value.as_str().expect("a string").to_owned()
}

#[track_caller]
fn assert_status(response: &TestResponse, status: u16) -> Value {
    assert_eq!(response.status.as_u16(), status, "{}", response.text);
    response.json()
}

#[track_caller]
fn assert_problem(response: &TestResponse, status: u16, problem: &str) -> Value {
    let body = assert_status(response, status);
    assert_eq!(
        body["type"],
        format!("urn:talvoro:problem:{problem}"),
        "{body}"
    );
    body
}

#[track_caller]
fn assert_code(response: &TestResponse, code: &str) {
    let body = response.json();
    assert!(
        body["errors"]
            .as_array()
            .is_some_and(|errors| errors.iter().any(|error| error["code"] == code)),
        "{code}: {body}"
    );
}

impl World {
    async fn new() -> Self {
        Self::on(AuthApp::new().await).await
    }

    async fn on(app: AuthApp) -> Self {
        common::assert_rls_applies(&app.pool).await;
        Self::organization(std::sync::Arc::new(app), "offers").await
    }

    /// An organization of its own in `app`'s database.
    async fn organization(app: std::sync::Arc<AuthApp>, slug: &str) -> Self {
        let (org, unit) = testing::create_organization(&app.pool, slug).await;
        let owner = person(&app, org, "owner@example.com", OrgRole::Owner).await;
        let recruiter = member(
            &app,
            org,
            unit,
            "rec@example.com",
            BusinessUnitRole::Recruiter,
        )
        .await;
        let manager = member(
            &app,
            org,
            unit,
            "manager@example.com",
            BusinessUnitRole::HiringManager,
        )
        .await;
        let mut world = Self {
            app,
            org,
            unit,
            owner,
            recruiter,
            manager,
            job: Value::Null,
            candidates: Default::default(),
        };
        world.job = world.open_job(3).await;
        world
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

    async fn key(&self, name: &str, created_by: UserId) -> String {
        let token = ats_core::auth::api_keys::ApiKeyToken::generate();
        let presented = token.expose().to_owned();
        let mut tx = testing::tenant_tx(&self.app.pool, self.org).await;
        ats_core::repo::api_keys::create(
            &mut tx,
            &ats_core::repo::api_keys::NewApiKey {
                id: ApiKeyId::new(),
                token: &token,
                name,
                grant: ApiKeyGrant::OrganizationAdmin,
                created_by,
                now: common::start_time(),
                expires_at: None,
            },
        )
        .await
        .expect("create key");
        tx.commit().await.unwrap();
        presented
    }

    fn base(&self) -> String {
        format!("/v1/business-units/{}", self.unit)
    }

    fn job_uri(&self) -> String {
        format!("{}/jobs/{}", self.base(), text(&self.job["id"]))
    }

    fn opening(&self, index: usize) -> String {
        text(&self.job["openings"][index]["id"])
    }

    async fn open_job(&self, openings: usize) -> Value {
        let jobs = format!("{}/jobs", self.base());
        let body = json!({
            "title": "Backend Engineer",
            "description": "Build and run the services.",
            "contract_type": "full_time",
            "location_subdivision_code": "US-TX",
            "openings": vec![json!({}); openings],
            "requirements_json": { "criteria": [
                { "name": "Rust", "description": "Services.", "weight": 100, "must_have": true },
            ] },
        });
        let owner = &self.owner.token;
        let job = assert_status(&self.call(owner, "POST", &jobs, Some(body)).await, 201);
        let uri = format!("{jobs}/{}", text(&job["id"]));
        let submitted = assert_status(
            &self
                .call(owner, "POST", &format!("{uri}/submit"), None)
                .await,
            200,
        );
        let approval = json!({ "approval_id": submitted["pending_approval"]["id"] });
        assert_status(
            &self
                .call(owner, "POST", &format!("{uri}/approve"), Some(approval))
                .await,
            200,
        )
    }

    async fn apply_with(&self, mut candidate: Value) -> Applied {
        let number = self
            .candidates
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        candidate["full_name"] = json!(format!("Candidate {number}"));
        let owner = &self.owner.token;
        let created = assert_status(
            &self
                .call(
                    owner,
                    "POST",
                    &format!("{}/candidates", self.base()),
                    Some(candidate),
                )
                .await,
            201,
        );
        self.apply_existing(text(&created["id"])).await
    }

    /// Applies an existing candidate to the current job.
    async fn apply_existing(&self, candidate: String) -> Applied {
        let applications = format!("{}/applications", self.job_uri());
        let application = assert_status(
            &self
                .call(
                    &self.owner.token,
                    "POST",
                    &applications,
                    Some(json!({ "candidate_id": candidate })),
                )
                .await,
            201,
        );
        Applied {
            candidate,
            application: text(&application["id"]),
        }
    }

    async fn apply(&self) -> Applied {
        let number = self.candidates.load(std::sync::atomic::Ordering::Relaxed);
        self.apply_with(json!({ "email": format!("c{number}@example.com") }))
            .await
    }

    fn offers_of(&self, applied: &Applied) -> String {
        format!(
            "{}/applications/{}/offers",
            self.base(),
            applied.application
        )
    }

    fn offer_uri(&self, offer: &Value) -> String {
        format!("{}/offers/{}", self.base(), text(&offer["id"]))
    }

    fn draft_body(&self, opening: usize, approvers: &[UserId]) -> Value {
        json!({
            "job_opening_id": self.opening(opening),
            "start_date": "2099-01-05",
            "base_salary_cents": 12_000_000,
            "approver_user_ids": approvers,
        })
    }

    async fn draft(&self, applied: &Applied, opening: usize, approvers: &[UserId]) -> Value {
        let body = self.draft_body(opening, approvers);
        assert_status(
            &self
                .call(
                    &self.recruiter.token,
                    "POST",
                    &self.offers_of(applied),
                    Some(body),
                )
                .await,
            201,
        )
    }

    async fn op(
        &self,
        token: &str,
        offer: &Value,
        operation: &str,
        body: Option<Value>,
    ) -> TestResponse {
        let uri = format!("{}/{operation}", self.offer_uri(offer));
        self.call(token, "POST", &uri, body).await
    }

    async fn get(&self, offer: &Value) -> Value {
        assert_status(
            &self
                .call(&self.recruiter.token, "GET", &self.offer_uri(offer), None)
                .await,
            200,
        )
    }

    /// Submits as the recruiter and returns the pending offer.
    async fn submit(&self, offer: &Value) -> Value {
        assert_status(
            &self.op(&self.recruiter.token, offer, "submit", None).await,
            200,
        )
    }

    async fn pending(&self, applied: &Applied, opening: usize, approvers: &[UserId]) -> Value {
        let draft = self.draft(applied, opening, approvers).await;
        self.submit(&draft).await
    }

    async fn approve(&self, token: &str, offer: &Value) -> TestResponse {
        self.op(token, offer, "approve", Some(approval(offer)))
            .await
    }

    fn context<'a>(
        &self,
        keys: &'a ats_core::candidates::identity::DigestKeys,
        actor: CreatedBy,
    ) -> Context<'a> {
        Context {
            unit: self.unit,
            actor,
            keys,
            trace_id: None,
            now: common::start_time(),
        }
    }

    /// The staff export of a candidate and, with `portal`, their own.
    async fn exports(&self, candidate: &str, portal: bool) -> Vec<TestResponse> {
        let path = format!("{}/candidates/{candidate}/export", self.base());
        let staff = self.call(&self.owner.token, "POST", &path, None).await;
        assert_status(&staff, 200);
        let mut exports = vec![staff];
        if portal {
            // A session proves the key held now, so each export signs in again.
            let id = ats_core::ids::CandidateId::from_uuid(candidate.parse().unwrap());
            let email = testing::system_scalar(
                &self.app.pool,
                &format!("SELECT email FROM candidates WHERE id = '{id}'"),
            )
            .await;
            let evidence = format!("{}@ats.veytor.test", uuid::Uuid::new_v4());
            let now = common::start_time();
            let (session, token) = if email.is_some() {
                testing::insert_portal_session(
                    &self.app.pool,
                    self.org,
                    self.unit,
                    id,
                    &evidence,
                    now,
                )
                .await
            } else {
                testing::insert_phone_portal_session(
                    &self.app.pool,
                    self.org,
                    self.unit,
                    id,
                    &evidence,
                    now,
                )
                .await
            };
            let mut request = common::portal::unbound_portal_request(
                "GET",
                "/v1/portal/export",
                Some(token.cookie_value()),
                None,
                common::PEER,
            );
            request.headers_mut().insert(
                "veytor-portal-session-reference",
                session.to_string().parse().unwrap(),
            );
            let own = common::send(&self.app.router, request).await;
            assert_status(&own, 200);
            exports.push(own);
        }
        exports
    }

    /// The test-only send of the next slice's route: the same core transition.
    async fn send(&self, offer: &Value, actor: CreatedBy) -> Result<(), OfferError> {
        let keys = testing::digest_keys();
        let mut tx = testing::tenant_tx(&self.app.pool, self.org).await;
        let ctx = self.context(&keys, actor);
        let id = JobOfferId::from_uuid(text(&offer["id"]).parse().unwrap());
        offers::send(&mut tx, &ctx, id, None, &emails(&self.app.pool).await).await?;
        tx.commit().await.unwrap();
        Ok(())
    }

    async fn stages(&self) -> Vec<Value> {
        let uri = format!("{}/stages", self.job_uri());
        let body = assert_status(&self.call(&self.owner.token, "GET", &uri, None).await, 200);
        body["items"].as_array().expect("stages").clone()
    }

    async fn stage(&self, category: &str) -> String {
        text(
            &self
                .stages()
                .await
                .iter()
                .find(|stage| stage["category"] == category)
                .expect("stage")["id"],
        )
    }

    async fn application(&self, applied: &Applied) -> Value {
        let uri = format!("{}/applications/{}", self.base(), applied.application);
        assert_status(&self.call(&self.owner.token, "GET", &uri, None).await, 200)
    }

    async fn move_to(&self, applied: &Applied, category: &str) -> TestResponse {
        let current = self.application(applied).await;
        let body = json!({
            "from_stage_id": current["stage_id"],
            "to_stage_id": self.stage(category).await,
            "expected_revision": current["revision"],
        });
        let uri = format!(
            "{}/applications/{}/move-stage",
            self.base(),
            applied.application
        );
        self.call(&self.owner.token, "POST", &uri, Some(body)).await
    }
}

async fn emails(pool: &sqlx::PgPool) -> OfferEmailProducer {
    OfferEmailProducer::build(pool.clone()).await.unwrap()
}

fn approval(offer: &Value) -> Value {
    json!({ "revision": offer["revision"], "recipient_tag": offer["recipient"]["tag"] })
}

async fn person(app: &AuthApp, org: OrganizationId, email: &str, role: OrgRole) -> Person {
    let id = testing::insert_user(&app.pool, org, email, role, None).await;
    Person {
        id,
        token: common::session_for(&app.pool, org, id).await,
    }
}

async fn member(
    app: &AuthApp,
    org: OrganizationId,
    unit: BusinessUnitId,
    email: &str,
    role: BusinessUnitRole,
) -> Person {
    let person = person(app, org, email, OrgRole::Member).await;
    testing::insert_membership(&app.pool, org, person.id, unit, role).await;
    person
}

#[tokio::test]
async fn an_offer_is_drafted_submitted_approved_and_only_then_sent() {
    let world = World::new().await;
    let applied = world.apply().await;
    let draft = world.draft(&applied, 0, &[world.manager.id]).await;
    assert_eq!(draft["status"], "draft");
    assert_eq!(draft["revision"], 1);
    assert_eq!(draft["currency"], "USD");
    assert_eq!(draft["salary_period"], "year");
    assert!(draft["recipient"]["tag"].is_null());
    assert_eq!(
        draft["pay_findings"][0]["code"],
        "offer.pay.job_has_no_range"
    );
    assert!(
        world
            .send(&draft, CreatedBy::User(world.recruiter.id))
            .await
            .is_err()
    );

    let pending = world.submit(&draft).await;
    assert_eq!(pending["status"], "pending_approver");
    assert_eq!(pending["revision"], 1);
    let letter = text(&pending["rendered_letter"]);
    assert!(letter.contains("USD 120,000.00 per year"), "{letter}");
    assert!(letter.contains("January 5, 2099"), "{letter}");
    assert_eq!(text(&pending["letter_sha256"]).len(), 64);
    assert!(
        world
            .send(&pending, CreatedBy::User(world.recruiter.id))
            .await
            .is_err()
    );

    // A person signs off: never an API key.
    let key = world.key("integration", world.owner.id).await;
    let uri = format!("{}/approve", world.offer_uri(&pending));
    assert_problem(
        &world
            .call_key(&key, "POST", &uri, Some(approval(&pending)))
            .await,
        403,
        "forbidden",
    );
    let approved = assert_status(&world.approve(&world.manager.token, &pending).await, 200);
    assert_eq!(approved["status"], "approved");
    assert_eq!(approved["approvers"][0]["decision"], "approved");
    assert_eq!(approved["approvers"][0]["self_approved"], false);

    world
        .send(&approved, CreatedBy::User(world.recruiter.id))
        .await
        .expect("send");
    let sent = world.get(&approved).await;
    assert_eq!(sent["status"], "sent_to_candidate");
    let actions = testing::system_scalar(
        &world.app.pool,
        "SELECT string_agg(action, ',') FROM audit_logs",
    )
    .await
    .unwrap();
    for action in ["offer.created", "offer.submitted", "offer.approved"] {
        assert!(actions.contains(action), "{action}: {actions}");
    }
}

#[tokio::test]
async fn submitting_lists_every_problem_and_the_letter_shows_every_term() {
    let world = World::new().await;
    let applied = world.apply().await;
    let empty = assert_status(
        &world
            .call(
                &world.recruiter.token,
                "POST",
                &world.offers_of(&applied),
                Some(json!({ "job_opening_id": world.opening(0) })),
            )
            .await,
        201,
    );
    let response = world
        .op(&world.recruiter.token, &empty, "submit", None)
        .await;
    assert_problem(&response, 422, "offer-not-ready");
    for code in [
        "offer.start_date_required",
        "offer.base_salary_required",
        "offer.approvers_required",
    ] {
        assert_code(&response, code);
    }

    let uri = world.offer_uri(&empty);
    let patch = |body: Value| world.call(&world.recruiter.token, "PATCH", &uri, Some(body));
    let filled = json!({
        "start_date": "2099-01-05", "base_salary_cents": 100_000,
        "sign_on_bonus_cents": 5_000, "variable_pay_target_cents": 7_000,
        "additional_terms": "Equity.", "approver_user_ids": [world.manager.id],
    });
    // The untouched default letter follows the terms.
    let offer = assert_status(&patch(filled).await, 200);
    let body = text(&offer["letter_body"]);
    let terms = [
        "{base_salary}",
        "{start_date}",
        "{sign_on_bonus}",
        "{variable_pay_target}",
        "{additional_terms}",
    ];
    for term in terms {
        assert!(body.contains(term), "{term}");
        assert_status(
            &patch(json!({ "letter_body": body.replace(term, "") })).await,
            200,
        );
        let response = world
            .op(&world.recruiter.token, &offer, "submit", None)
            .await;
        assert_problem(&response, 422, "offer-not-ready");
        assert_code(&response, "offer.term_missing_from_letter");
    }
    assert_status(
        &patch(json!({ "letter_body": body, "sign_on_bonus_cents": null })).await,
        200,
    );
    let response = world
        .op(&world.recruiter.token, &offer, "submit", None)
        .await;
    assert_code(&response, "offer.placeholder_without_value");
    let response = patch(json!({ "letter_body": "{salary}" })).await;
    assert_problem(&response, 422, "validation-failed");
    assert_code(&response, "offer.unknown_placeholder");
    assert_code(
        &patch(json!({ "approver_user_ids": [world.recruiter.id] })).await,
        "offer.approver_not_eligible",
    );
}

#[tokio::test]
async fn a_changed_term_is_a_new_revision_with_a_new_digest() {
    let world = World::new().await;
    let applied = world.apply().await;
    let mut body = world.draft_body(0, &[world.manager.id]);
    body["sign_on_bonus_cents"] = json!(1_000);
    let draft = assert_status(
        &world
            .call(
                &world.recruiter.token,
                "POST",
                &world.offers_of(&applied),
                Some(body),
            )
            .await,
        201,
    );
    let first = world.submit(&draft).await;
    assert_status(&world.approve(&world.manager.token, &first).await, 200);
    assert_status(
        &world
            .op(&world.recruiter.token, &first, "reopen", None)
            .await,
        200,
    );
    let uri = world.offer_uri(&draft);
    assert_status(
        &world
            .call(
                &world.recruiter.token,
                "PATCH",
                &uri,
                Some(json!({ "sign_on_bonus_cents": 2_000 })),
            )
            .await,
        200,
    );
    let second = world.submit(&draft).await;
    assert_eq!(second["revision"], 2);
    assert_ne!(second["letter_sha256"], first["letter_sha256"]);
    assert_eq!(second["approvers"][0]["decision"], Value::Null);
    assert_eq!(second["approvals_history"][0]["revision"], 1);
    // The earlier approval does not count.
    assert!(
        world
            .send(&second, CreatedBy::User(world.recruiter.id))
            .await
            .is_err()
    );
    assert_problem(
        &world.approve(&world.manager.token, &first).await,
        409,
        "offer-state-conflict",
    );
}

#[tokio::test]
async fn nobody_but_an_owner_approves_what_they_or_their_key_submitted() {
    let world = World::new().await;
    let admin = person(&world.app, world.org, "admin@example.com", OrgRole::Admin).await;
    let applied = world.apply().await;
    let draft = world.draft(&applied, 0, &[admin.id]).await;
    let response = world.op(&admin.token, &draft, "submit", None).await;
    assert_problem(&response, 422, "offer-not-ready");
    assert_code(&response, "offer.self_approver_not_allowed");
    // Through their own key it is the same person.
    let key = world.key("admin-key", admin.id).await;
    let submit = format!("{}/submit", world.offer_uri(&draft));
    let response = world.call_key(&key, "POST", &submit, None).await;
    assert_code(&response, "offer.self_approver_not_allowed");

    // An owner may, and it is recorded; an owner whose role was lowered since may not.
    let other = person(&world.app, world.org, "second@example.com", OrgRole::Owner).await;
    let owner_key = world.key("owner-key", world.owner.id).await;
    let second_key = world.key("second-key", other.id).await;
    let applied_two = world.apply().await;
    for (applied, person, key, opening) in [
        (&applied_two, &world.owner, &owner_key, 1),
        (&world.apply().await, &other, &second_key, 2),
    ] {
        let draft = world.draft(applied, opening, &[person.id]).await;
        let submit = format!("{}/submit", world.offer_uri(&draft));
        let pending = assert_status(&world.call_key(key, "POST", &submit, None).await, 200);
        assert_eq!(pending["submitted_by"]["created_by"], json!(person.id));
        if person.id == world.owner.id {
            let approved = assert_status(&world.approve(&person.token, &pending).await, 200);
            assert_eq!(approved["approvers"][0]["self_approved"], true);
        } else {
            testing::system_execute(
                &world.app.pool,
                &format!(
                    "UPDATE users SET org_role = 'admin' WHERE id = '{}'",
                    person.id
                ),
            )
            .await;
            assert_problem(
                &world.approve(&person.token, &pending).await,
                403,
                "self-approval-not-allowed",
            );
        }
    }
}

#[tokio::test]
async fn an_approval_binds_the_recipient_the_approver_read() {
    let world = World::new().await;
    let second = member(
        &world.app,
        world.org,
        world.unit,
        "second@example.com",
        BusinessUnitRole::HiringManager,
    )
    .await;
    for (opening, without_email) in [(0, false), (1, true)] {
        let applied = if without_email {
            world.apply_with(json!({ "phone": "+15125550100" })).await
        } else {
            world.apply().await
        };
        let change = if without_email {
            json!({ "phone": "+15125550199" })
        } else {
            json!({ "email": "moved@example.com" })
        };
        let candidate = format!("{}/candidates/{}", world.base(), applied.candidate);
        let offer = world
            .pending(&applied, opening, &[world.manager.id, second.id])
            .await;
        assert_eq!(offer["recipient"]["has_email"], !without_email);
        assert_status(&world.approve(&world.manager.token, &offer).await, 200);
        assert_status(
            &world
                .call(&world.owner.token, "PATCH", &candidate, Some(change))
                .await,
            200,
        );
        assert_problem(
            &world.approve(&second.token, &offer).await,
            409,
            "offer-recipient-changed",
        );
        let current = world.get(&offer).await;
        assert_eq!(current["status"], "pending_approver");
        assert_eq!(current["recipient"]["changed_since_submission"], true);

        assert_status(
            &world
                .op(&world.recruiter.token, &offer, "recall", None)
                .await,
            200,
        );
        let again = world.submit(&offer).await;
        assert_ne!(again["recipient"]["tag"], offer["recipient"]["tag"]);
        // A tag of another revision is refused.
        let stale =
            json!({ "revision": again["revision"], "recipient_tag": offer["recipient"]["tag"] });
        assert_problem(
            &world
                .op(&world.manager.token, &again, "approve", Some(stale))
                .await,
            409,
            "offer-recipient-changed",
        );
        // Nor is a tag of another offer.
        let neighbour = world.apply().await;
        let neighbour = world
            .pending(&neighbour, 2, &[world.manager.id, second.id])
            .await;
        let foreign = json!({
            "revision": again["revision"],
            "recipient_tag": neighbour["recipient"]["tag"],
        });
        assert_problem(
            &world
                .op(&world.manager.token, &again, "approve", Some(foreign))
                .await,
            409,
            "offer-recipient-changed",
        );
        assert_status(
            &world
                .op(&world.recruiter.token, &neighbour, "withdraw", None)
                .await,
            200,
        );
        assert_status(&world.approve(&world.manager.token, &again).await, 200);
        let approved = assert_status(&world.approve(&second.token, &again).await, 200);
        assert_eq!(approved["status"], "approved");

        // A change after the last approval: only a user sends to it.
        let back = if without_email {
            json!({ "phone": "+15125550100" })
        } else {
            json!({ "email": "back@example.com" })
        };
        assert_status(
            &world
                .call(&world.owner.token, "PATCH", &candidate, Some(back))
                .await,
            200,
        );
        assert!(matches!(
            world
                .send(&approved, CreatedBy::ApiKey(ApiKeyId::new()))
                .await,
            Err(OfferError::RecipientChangeNeedsUser)
        ));
        world
            .send(&approved, CreatedBy::User(world.recruiter.id))
            .await
            .expect("a user sends");
    }
}

#[tokio::test]
async fn racing_decisions_have_exactly_one_winner() {
    let world = World::on(AuthApp::with_repeatable_read(None).await).await;
    let reject = |offer: &Value| json!({ "revision": offer["revision"], "comment": "No." });
    for race in 0..3 {
        let applied = world.apply().await;
        let offer = world.pending(&applied, race, &[world.manager.id]).await;
        let manager = &world.manager.token;
        let (left, right) = match race {
            0 => tokio::join!(
                world.approve(manager, &offer),
                world.approve(manager, &offer)
            ),
            1 => tokio::join!(
                world.approve(manager, &offer),
                world.op(&world.recruiter.token, &offer, "recall", None)
            ),
            _ => tokio::join!(
                world.approve(manager, &offer),
                world.op(manager, &offer, "reject", Some(reject(&offer)))
            ),
        };
        let mut statuses = [left.status.as_u16(), right.status.as_u16()];
        statuses.sort_unstable();
        assert_eq!(statuses, [200, 409], "{race}: {} {}", left.text, right.text);
        assert_status(
            &world
                .op(&world.recruiter.token, &offer, "withdraw", None)
                .await,
            200,
        );
    }
}

#[tokio::test]
async fn an_approver_sees_and_decides_only_while_they_hold_the_permission() {
    let world = World::new().await;
    let other_unit = testing::create_business_unit(&world.app.pool, world.org, "Other").await;
    testing::insert_membership(
        &world.app.pool,
        world.org,
        world.manager.id,
        other_unit,
        BusinessUnitRole::HiringManager,
    )
    .await;
    let applied = world.apply().await;
    let offer = world.pending(&applied, 0, &[world.manager.id]).await;
    let mine = "/v1/me/offer-approvals";
    let listed = assert_status(
        &world.call(&world.manager.token, "GET", mine, None).await,
        200,
    );
    assert_eq!(listed["items"][0]["id"], offer["id"]);
    let key = world.key("reader", world.owner.id).await;
    assert_problem(
        &world.call_key(&key, "GET", mine, None).await,
        403,
        "forbidden",
    );

    // Lowered in this unit only, the pending row stays and the offer is gone.
    testing::system_execute(
        &world.app.pool,
        &format!(
            "UPDATE business_unit_memberships SET role = 'interviewer'
             WHERE user_id = '{}' AND business_unit_id = '{}'",
            world.manager.id, world.unit
        ),
    )
    .await;
    let listed = assert_status(
        &world.call(&world.manager.token, "GET", mine, None).await,
        200,
    );
    assert_eq!(listed["items"], json!([]));
    assert_problem(
        &world.approve(&world.manager.token, &offer).await,
        403,
        "not-an-approver",
    );
    // A user who was never named.
    assert_problem(
        &world.approve(&world.owner.token, &offer).await,
        403,
        "not-an-approver",
    );
}

#[tokio::test]
async fn an_approver_loses_a_unit_with_its_membership_or_its_permission() {
    let mut world = World::new().await;
    let first_unit = world.unit;
    let other_unit = testing::create_business_unit(&world.app.pool, world.org, "Other").await;
    testing::system_execute(
        &world.app.pool,
        &format!("UPDATE business_units SET country_code = 'US' WHERE id = '{other_unit}'"),
    )
    .await;
    for (user, role) in [
        (world.manager.id, BusinessUnitRole::HiringManager),
        (world.recruiter.id, BusinessUnitRole::Recruiter),
    ] {
        testing::insert_membership(&world.app.pool, world.org, user, other_unit, role).await;
    }
    let applied = world.apply().await;
    let first = world.pending(&applied, 0, &[world.manager.id]).await;
    world.unit = other_unit;
    world.job = world.open_job(1).await;
    let applied = world.apply().await;
    let second = world.pending(&applied, 0, &[world.manager.id]).await;

    let mine = "/v1/me/offer-approvals";
    let listed = |world: &World| {
        let token = world.manager.token.clone();
        let router = world.app.router.clone();
        async move {
            let response = call(&router, "GET", mine, &token, None).await;
            let body = assert_status(&response, 200);
            let mut ids: Vec<String> = body["items"]
                .as_array()
                .expect("items")
                .iter()
                .map(|item| text(&item["id"]))
                .collect();
            ids.sort();
            ids
        }
    };
    let mut both = vec![text(&first["id"]), text(&second["id"])];
    both.sort();
    assert_eq!(listed(&world).await, both);

    // The permission is lowered in one unit: only the other unit's offer remains.
    let membership = format!(
        "user_id = '{}' AND business_unit_id = '{first_unit}'",
        world.manager.id
    );
    testing::system_execute(
        &world.app.pool,
        &format!("UPDATE business_unit_memberships SET role = 'interviewer' WHERE {membership}"),
    )
    .await;
    assert_eq!(listed(&world).await, [text(&second["id"])]);

    // Only the membership is removed; the account stays active.
    testing::system_execute(
        &world.app.pool,
        &format!(
            "DELETE FROM business_unit_memberships
             WHERE user_id = '{}' AND business_unit_id = '{other_unit}'",
            world.manager.id
        ),
    )
    .await;
    assert_eq!(listed(&world).await, Vec::<String>::new());
    assert_problem(
        &world.approve(&world.manager.token, &second).await,
        403,
        "forbidden",
    );
}

/// ADR 0003 §1: a list across units leaves an archived unit out unless the caller manages units.
#[tokio::test]
async fn an_archived_units_offers_leave_the_approvals_of_a_member() {
    let mut world = World::new().await;
    let first_unit = world.unit;
    let other_unit = testing::create_business_unit(&world.app.pool, world.org, "Other").await;
    testing::system_execute(
        &world.app.pool,
        &format!("UPDATE business_units SET country_code = 'US' WHERE id = '{other_unit}'"),
    )
    .await;
    for (user, role) in [
        (world.manager.id, BusinessUnitRole::HiringManager),
        (world.recruiter.id, BusinessUnitRole::Recruiter),
    ] {
        testing::insert_membership(&world.app.pool, world.org, user, other_unit, role).await;
    }
    let approvers = [world.manager.id, world.owner.id];
    let applied = world.apply().await;
    let first = world.pending(&applied, 0, &approvers).await;
    world.unit = other_unit;
    world.job = world.open_job(1).await;
    let applied = world.apply().await;
    let second = world.pending(&applied, 0, &approvers).await;
    world.unit = first_unit;

    let listed = async |token: &str| {
        let response = world
            .call(token, "GET", "/v1/me/offer-approvals", None)
            .await;
        let mut ids: Vec<String> = assert_status(&response, 200)["items"]
            .as_array()
            .expect("items")
            .iter()
            .map(|item| text(&item["id"]))
            .collect();
        ids.sort();
        ids
    };
    let mut both = vec![text(&first["id"]), text(&second["id"])];
    both.sort();
    let unit = format!("/v1/business-units/{other_unit}");
    let (member, owner) = (&world.manager.token, &world.owner.token);
    assert_eq!(listed(member).await, both);

    let archive = format!("{unit}/archive");
    assert_status(&world.call(owner, "POST", &archive, None).await, 200);
    assert_eq!(listed(member).await, [text(&first["id"])]);
    assert_eq!(listed(owner).await, both);

    let unarchive = format!("{unit}/unarchive");
    assert_status(&world.call(owner, "POST", &unarchive, None).await, 200);
    assert_eq!(listed(member).await, both);
}

/// Spec §7.5: the letter names the unit as public job pages do, never by its internal name.
#[tokio::test]
async fn the_letter_shows_the_public_name_of_the_unit() {
    let world = World::new().await;
    let count = |sql: String| {
        let pool = world.app.pool.clone();
        async move { testing::system_scalar(&pool, &sql).await.expect("a value") }
    };
    let organization = count(format!(
        "SELECT name FROM organizations WHERE id = '{}'",
        world.org
    ))
    .await;
    testing::system_execute(
        &world.app.pool,
        &format!(
            "UPDATE business_units SET name = 'internal-canary' WHERE id = '{}'",
            world.unit
        ),
    )
    .await;
    for (opening, branding, shown) in [
        (0, "{}", organization.as_str()),
        (1, r#"{"display_name": ""}"#, organization.as_str()),
        (2, r#"{"display_name": "Acme Talent"}"#, "Acme Talent"),
    ] {
        testing::system_execute(
            &world.app.pool,
            &format!(
                "UPDATE business_units SET branding_config = '{branding}' WHERE id = '{}'",
                world.unit
            ),
        )
        .await;
        let applied = world.apply().await;
        let mut body = world.draft_body(opening, &[world.manager.id]);
        body["letter_body"] =
            json!("Join {business_unit_name}. Pay {base_salary} from {start_date}.");
        let uri = world.offers_of(&applied);
        let recruiter = &world.recruiter.token;
        let draft = assert_status(&world.call(recruiter, "POST", &uri, Some(body)).await, 201);
        let pending = world.submit(&draft).await;
        let letter = text(&pending["rendered_letter"]);
        assert!(letter.starts_with(&format!("Join {shown}.")), "{letter}");
        assert!(!letter.contains("internal-canary"), "{letter}");
    }
}

impl World {
    async fn spam_selection(&self, applications: &[&Applied]) -> (String, Value) {
        let ids: Vec<_> = applications
            .iter()
            .map(|applied| uuid::Uuid::parse_str(&applied.application).unwrap())
            .collect();
        let cluster = common::insert_spam_cluster(&self.app.pool, self.org, &ids).await;
        let uri = format!("{}/spam-clusters/{cluster}", self.base());
        let page = assert_status(&self.call(&self.owner.token, "GET", &uri, None).await, 200);
        let reject: Vec<_> = page["members"]
            .as_array()
            .unwrap()
            .iter()
            .map(|member| {
                json!({
                    "application_id": member["application_id"],
                    "from_stage_id": member["current_stage"]["id"],
                    "expected_revision": member["revision"],
                })
            })
            .collect();
        (
            format!("{uri}/review"),
            json!({
                "decision": "confirm_spam", "revision": page["cluster"]["revision"], "reject": reject
            }),
        )
    }

    async fn review_state(&self) -> Vec<String> {
        let mut rows = self.answer_state().await;
        for table in [
            "spam_clusters",
            "spam_cluster_members",
            "spam_cluster_reviews",
            "pipeline_events",
        ] {
            rows.extend(testing::snapshot(&self.app.pool, table).await);
        }
        let queued = testing::pipeline::queued_stage_entry_jobs(&self.app.pool).await;
        rows.push(format!("{queued:?}"));
        rows
    }
}

#[tokio::test]
async fn mixed_spam_refusal_reports_all_stale_and_held_members_without_writes() {
    let world = World::new().await;
    let offered = world.apply().await;
    let moved = world.apply().await;
    let rejected = world.apply().await;
    let untouched = world.apply().await;
    let (uri, selection) = world
        .spam_selection(&[&moved, &offered, &rejected, &untouched])
        .await;
    let offer = world.pending(&offered, 0, &[world.manager.id]).await;
    let moved_now = assert_status(&world.move_to(&moved, "hired").await, 200);
    let rejected_now = assert_status(&world.move_to(&rejected, "rejected").await, 200);
    let before = world.review_state().await;
    let response = world
        .call(&world.owner.token, "POST", &uri, Some(selection))
        .await;
    let body = assert_problem(&response, 409, "stage-conflict");
    let items = body["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    for (applied, current) in [(&moved, moved_now), (&rejected, rejected_now)] {
        assert!(
            items.contains(&json!({"application_id": applied.application,
            "current_stage_id": current["stage_id"], "revision": current["revision"]}))
        );
    }
    assert_eq!(
        body["offers"],
        json!([{"application_id": offered.application, "offer_id": offer["id"]}])
    );
    assert_eq!(world.review_state().await, before);
    assert_eq!(
        world
            .scalar("SELECT status FROM spam_clusters")
            .await
            .as_deref(),
        Some("open")
    );
}

#[tokio::test]
async fn a_member_with_a_live_offer_refuses_the_whole_spam_review() {
    let world = World::new().await;
    let offered = world.apply().await;
    let offer = world.pending(&offered, 0, &[world.manager.id]).await;
    let other = world.apply().await;
    let (uri, selection) = world.spam_selection(&[&offered, &other]).await;
    let response = world
        .call(&world.owner.token, "POST", &uri, Some(selection))
        .await;
    let body = assert_problem(&response, 409, "offer-live");
    assert_eq!(body["offers"].as_array().unwrap().len(), 1, "{body}");
    assert_eq!(body["offers"][0]["offer_id"], offer["id"]);
    assert_eq!(world.application(&other).await["revision"], 0);
}

#[tokio::test]
async fn a_live_offer_and_the_rejected_stage_exclude_each_other() {
    let world = World::new().await;
    let applied = world.apply().await;
    let offer = world.pending(&applied, 0, &[world.manager.id]).await;
    let response = world.move_to(&applied, "rejected").await;
    let body = assert_problem(&response, 409, "offer-live");
    assert_eq!(body["offer_id"], offer["id"]);

    // A bulk move is all or nothing and names every refused item.
    let others = [world.apply().await, world.apply().await];
    let rejected = world.stage("rejected").await;
    let mut items = Vec::new();
    for applied in [&applied, &others[0], &others[1]] {
        let current = world.application(applied).await;
        items.push(json!({
            "application_id": applied.application,
            "from_stage_id": current["stage_id"],
            "expected_revision": current["revision"],
        }));
    }
    let bulk = format!("{}/applications/move-stage", world.job_uri());
    let response = world
        .call(
            &world.owner.token,
            "POST",
            &bulk,
            Some(json!({ "to_stage_id": rejected, "items": items })),
        )
        .await;
    let body = assert_problem(&response, 409, "offer-live");
    assert_eq!(body["offers"].as_array().unwrap().len(), 1, "{body}");
    assert_eq!(body["offers"][0]["offer_id"], offer["id"]);
    assert_eq!(world.application(&others[0]).await["revision"], 0);

    // A stale revision with the right stage moves nothing.
    let other = &others[0];
    let current = world.application(other).await;
    let uri = format!(
        "{}/applications/{}/move-stage",
        world.base(),
        other.application
    );
    let response = world
        .call(
            &world.owner.token,
            "POST",
            &uri,
            Some(json!({
                "from_stage_id": current["stage_id"],
                "to_stage_id": rejected,
                "expected_revision": 7,
            })),
        )
        .await;
    let body = assert_problem(&response, 409, "stage-conflict");
    assert_eq!(body["revision"], 0);
    let moved = assert_status(&world.move_to(other, "rejected").await, 200);
    assert_eq!(moved["revision"], 1);

    // A rejected application gets no offer and submits none.
    let response = world
        .call(
            &world.recruiter.token,
            "POST",
            &world.offers_of(other),
            Some(world.draft_body(1, &[world.manager.id])),
        )
        .await;
    assert_problem(&response, 409, "offer-state-conflict");
    let drafted = world.draft(&others[1], 1, &[world.manager.id]).await;
    assert_status(&world.move_to(&others[1], "rejected").await, 200);
    assert_problem(
        &world
            .op(&world.recruiter.token, &drafted, "submit", None)
            .await,
        409,
        "offer-state-conflict",
    );
    assert_status(
        &world
            .op(&world.recruiter.token, &drafted, "withdraw", None)
            .await,
        200,
    );
}

#[tokio::test]
async fn a_live_offer_holds_its_opening_and_its_job() {
    let world = World::new().await;
    let applied = world.apply().await;
    let offer = world.pending(&applied, 0, &[world.manager.id]).await;
    let owner = &world.owner.token;
    let job = world.job_uri();
    let held = [
        format!("{job}/openings/{}/fill", world.opening(0)),
        format!("{job}/openings/{}/cancel", world.opening(0)),
        format!("{job}/unpublish"),
        format!("{job}/close"),
    ];
    for uri in &held {
        assert_problem(
            &world.call(owner, "POST", uri, None).await,
            409,
            "job-state-conflict",
        );
    }
    // Another offer cannot reserve the same opening.
    let second = world.apply().await;
    let draft = world.draft(&second, 0, &[world.manager.id]).await;
    assert_problem(
        &world
            .op(&world.recruiter.token, &draft, "submit", None)
            .await,
        409,
        "job-state-conflict",
    );
    // One live offer per application.
    let response = world
        .call(
            &world.recruiter.token,
            "POST",
            &world.offers_of(&applied),
            Some(world.draft_body(1, &[])),
        )
        .await;
    let body = assert_problem(&response, 409, "offer-exists");
    assert_eq!(body["offer_id"], offer["id"]);
    assert_status(
        &world
            .op(&world.recruiter.token, &offer, "withdraw", None)
            .await,
        200,
    );
    assert_status(&world.call(owner, "POST", &held[1], None).await, 200);
}

/// Withdrawing frees an opening for the job's transitions, but its row stays with the offer.
#[tokio::test]
async fn an_opening_named_by_a_withdrawn_offer_cannot_be_removed_and_says_so() {
    let world = World::new().await;
    let applied = world.apply().await;
    let draft = world.draft(&applied, 0, &[]).await;
    assert_status(
        &world
            .op(&world.recruiter.token, &draft, "withdraw", None)
            .await,
        200,
    );
    testing::system_execute(&world.app.pool, "UPDATE jobs SET status = 'draft'").await;
    let response = world
        .call(
            &world.owner.token,
            "PUT",
            &format!("{}/openings", world.job_uri()),
            Some(json!([{ "id": world.opening(1) }])),
        )
        .await;
    let problem = assert_problem(&response, 409, "job-state-conflict");
    assert_eq!(
        problem["detail"],
        "An offer names the opening, so it cannot be removed."
    );
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum OfferOp {
    Submit,
    Send,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Transition {
    Fill,
    Cancel,
    Unpublish,
    Close,
    Reject,
}

/// One offer operation and one job-side transition on the same application and opening.
struct Race {
    world: World,
    applied: Applied,
    offer: Value,
    rejected: Value,
}

/// Long enough that a held transaction never times its waiter out before it commits.
const HELD: std::time::Duration = std::time::Duration::from_secs(30);

impl Race {
    async fn arrange(mut world: World, op: OfferOp) -> Self {
        world.job = world.open_job(2).await;
        let applied = world.apply().await;
        let mut offer = world.draft(&applied, 0, &[world.manager.id]).await;
        if op == OfferOp::Send {
            let pending = world.submit(&offer).await;
            offer = assert_status(&world.approve(&world.manager.token, &pending).await, 200);
        }
        let current = world.application(&applied).await;
        let rejected = json!({
            "from_stage_id": current["stage_id"],
            "to_stage_id": world.stage("rejected").await,
            "expected_revision": current["revision"],
        });
        Self {
            world,
            applied,
            offer,
            rejected,
        }
    }

    fn offer_id(&self) -> JobOfferId {
        JobOfferId::from_uuid(text(&self.offer["id"]).parse().unwrap())
    }

    /// Runs `op` in `tx`, which stays open and keeps its locks.
    async fn offer_op(&self, tx: &mut TenantTx, op: OfferOp) -> Result<(), OfferError> {
        let keys = testing::digest_keys();
        let ctx = self
            .world
            .context(&keys, CreatedBy::User(self.world.recruiter.id));
        match op {
            OfferOp::Submit => {
                offers::submit(
                    tx,
                    &ctx,
                    self.offer_id(),
                    &emails(&self.world.app.pool).await,
                )
                .await
            }
            OfferOp::Send => {
                offers::send(
                    tx,
                    &ctx,
                    self.offer_id(),
                    None,
                    &emails(&self.world.app.pool).await,
                )
                .await
            }
        }
    }

    /// Runs `transition` through the core in `tx`, which stays open and keeps its locks, also
    /// when the transition is refused. Returns whether it was accepted.
    async fn transition_in(&self, tx: &mut TenantTx, transition: Transition) -> bool {
        let world = &self.world;
        let job = JobId::from_uuid(text(&world.job["id"]).parse().unwrap());
        let opening = JobOpeningId::from_uuid(world.opening(0).parse().unwrap());
        let ctx = workflow::Context {
            unit: world.unit,
            by: CreatedBy::User(world.owner.id),
            trace_id: None,
            now: common::start_time(),
            confirmed: None,
            indexing: Default::default(),
        };
        let result = match transition {
            Transition::Fill => workflow::openings::fill(tx, &ctx, job, opening).await,
            Transition::Cancel => workflow::openings::cancel(tx, &ctx, job, opening).await,
            Transition::Unpublish => workflow::unpublish(tx, &ctx, job).await,
            Transition::Close => workflow::close(tx, &ctx, job).await,
            Transition::Reject => return self.reject_in(tx).await,
        };
        match result {
            Ok(_) => true,
            Err(workflow::WorkflowError::OfferHoldsOpening) => false,
            Err(error) => panic!("{transition:?}: {error:?}"),
        }
    }

    async fn reject_in(&self, tx: &mut TenantTx) -> bool {
        let world = &self.world;
        let queue = StageEntryJob::build(
            world.app.pool.clone(),
            StageEntrySettings {
                assessments: None,
                keys: ats_core::testing::digest_keys(),
                sender: None,
                clock: world.app.clock.clone(),
                public_origin: None,
                lock_timeout: HELD,
                send_deadline: HELD,
            },
        )
        .await
        .expect("queue");
        let id = |value: &Value| text(value).parse::<uuid::Uuid>().unwrap();
        let movement = Move {
            job: None,
            to_stage: PipelineStageId::from_uuid(id(&self.rejected["to_stage_id"])),
            items: vec![MoveItem {
                application: ApplicationId::from_uuid(self.applied.application.parse().unwrap()),
                from_stage: PipelineStageId::from_uuid(id(&self.rejected["from_stage_id"])),
                expected_revision: self.rejected["expected_revision"].as_i64().unwrap(),
            }],
            moved_by: CreatedBy::User(world.owner.id).into(),
            trace_id: None,
            at: common::start_time(),
            candidate_message_provenance: None,
        };
        match move_stage(tx, world.unit, movement, &queue).await {
            Ok(_) => true,
            Err(ApplicationError::OfferLive(_)) => false,
            Err(error) => panic!("{error:?}"),
        }
    }

    /// The transition as the API takes it.
    async fn transition(&self, transition: Transition) -> TestResponse {
        let world = &self.world;
        let job = world.job_uri();
        let opening = world.opening(0);
        let (uri, body) = match transition {
            Transition::Fill => (format!("{job}/openings/{opening}/fill"), None),
            Transition::Cancel => (format!("{job}/openings/{opening}/cancel"), None),
            Transition::Unpublish => (format!("{job}/unpublish"), None),
            Transition::Close => (format!("{job}/close"), None),
            Transition::Reject => (
                format!(
                    "{}/applications/{}/move-stage",
                    world.base(),
                    self.applied.application
                ),
                Some(self.rejected.clone()),
            ),
        };
        world.call(&world.owner.token, "POST", &uri, body).await
    }

    async fn held_tx(&self) -> (TenantTx, i32) {
        let mut tx = testing::guarded_tenant_tx(&self.world.app.pool, self.world.org, HELD).await;
        let pid = testing::backend_pid(&mut tx).await;
        (tx, pid)
    }

    /// The offer operation commits first and the transition waits for it.
    async fn offer_first(&self, op: OfferOp, transition: Transition) {
        let (mut held, pid) = self.held_tx().await;
        self.offer_op(&mut held, op).await.expect("the offer");
        let pool = &self.world.app.pool;
        let (response, ()) = tokio::join!(self.transition(transition), async {
            testing::until_waiters_on(pool, pid, 1).await;
            held.commit().await.unwrap();
        });
        let problem = match transition {
            Transition::Reject => "offer-live",
            _ => "job-state-conflict",
        };
        assert_problem(&response, 409, problem);
    }

    /// The transition ends first and the offer operation waits for it. An approved offer
    /// already holds its opening, so a send wins in this order too.
    async fn transition_first(&self, op: OfferOp, transition: Transition) {
        let (mut held, pid) = self.held_tx().await;
        let accepted = self.transition_in(&mut held, transition).await;
        assert_eq!(accepted, op == OfferOp::Submit, "{op:?} {transition:?}");
        let pool = &self.world.app.pool;
        let commit = async {
            testing::until_waiters_on(pool, pid, 1).await;
            held.commit().await.unwrap();
        };
        match op {
            OfferOp::Submit => {
                let world = &self.world;
                let submit = world.op(&world.recruiter.token, &self.offer, "submit", None);
                let (response, ()) = tokio::join!(submit, commit);
                let problem = match transition {
                    Transition::Reject => "offer-state-conflict",
                    _ => "job-state-conflict",
                };
                assert_problem(&response, 409, problem);
            }
            OfferOp::Send => {
                let (mut tx, _) = self.held_tx().await;
                let (sent, ()) = tokio::join!(self.offer_op(&mut tx, op), commit);
                sent.expect("the send");
                tx.commit().await.unwrap();
            }
        }
    }
}

/// ADR 0015 A1: submit and first dispatch against each job-side transition and against a move
/// to `rejected`, in both orders, on two connections. The first transaction stays open until
/// the second waits for it, and exactly one succeeds.
#[tokio::test]
async fn an_offer_operation_and_a_job_side_transition_commit_exactly_one() {
    let mut world = World::on(AuthApp::with_repeatable_read(None).await).await;
    for op in [OfferOp::Submit, OfferOp::Send] {
        for transition in [
            Transition::Fill,
            Transition::Cancel,
            Transition::Unpublish,
            Transition::Close,
            Transition::Reject,
        ] {
            for offer_wins in [true, false] {
                let race = Race::arrange(world, op).await;
                if offer_wins {
                    race.offer_first(op, transition).await;
                } else {
                    race.transition_first(op, transition).await;
                }
                // Release the candidate's offer before the next case.
                let live = &race.world;
                live.op(&live.recruiter.token, &race.offer, "withdraw", None)
                    .await;
                world = race.world;
            }
        }
    }

    // A waiter that outlasts its lock timeout gets the retryable 503, in either direction.
    let race = Race::arrange(world, OfferOp::Submit).await;
    let (mut held, _) = race.held_tx().await;
    race.offer_op(&mut held, OfferOp::Submit)
        .await
        .expect("submit");
    let response = race.transition(Transition::Close).await;
    assert_problem(&response, 503, "service-unavailable");
    assert!(response.headers.contains_key("retry-after"));
    held.commit().await.unwrap();

    let race = Race::arrange(race.world, OfferOp::Submit).await;
    let (mut held, _) = race.held_tx().await;
    assert!(race.transition_in(&mut held, Transition::Close).await);
    let world = &race.world;
    let response = world
        .op(&world.recruiter.token, &race.offer, "submit", None)
        .await;
    assert_problem(&response, 503, "service-unavailable");
    assert!(response.headers.contains_key("retry-after"));
    held.commit().await.unwrap();
}

#[tokio::test]
async fn the_database_refuses_a_sent_offer_without_an_approval() {
    let world = World::new().await;
    let applied = world.apply().await;
    let offer = world.pending(&applied, 0, &[world.manager.id]).await;
    let id: uuid::Uuid = text(&offer["id"]).parse().unwrap();
    for erased in ["NULL", "now()"] {
        let mut tx = testing::tenant_tx(&world.app.pool, world.org).await;
        let error = testing::try_execute(
            &mut tx,
            &format!(
                "UPDATE job_offers SET status = 'sent_to_candidate', sent_at = now(),
                     expires_at = now(), link_version = 1, provenance_email_sha256 = 'x',
                     erased_at = {erased} WHERE id = $1 AND organization_id = $2"
            ),
            id,
            world.org.as_uuid(),
        )
        .await
        .expect_err("refused");
        assert!(error.starts_with("23514"), "{error}");
    }
}

/// Candidate data from S1 (spec §7.13 and §7.16): only a sent offer is exported, and erasure
/// withdraws the live ones and leaves no text, pay, or digest of an offer that was not accepted.
#[tokio::test]
async fn only_a_sent_offer_is_exported_and_erasure_clears_every_offer() {
    for contact in [
        json!({ "email": "data@example.com", "country_code": "BR" }),
        json!({ "phone": "+15125550100", "country_code": "BR" }),
        json!({ "linkedin_url": "https://www.linkedin.com/in/data-canary", "country_code": "BR" }),
    ] {
        let mut world = World::new().await;
        let states = ["draft", "pending", "approved", "sent", "withdrawn"];
        let mut applied = world.apply_with(contact.clone()).await;
        let candidate = applied.candidate.clone();
        let mut digests = Vec::new();
        let mut sent_job = None;
        for (index, state) in states.into_iter().enumerate() {
            if index > 0 {
                world.job = world.open_job(1).await;
                applied = world.apply_existing(candidate.clone()).await;
            }
            if state == "sent" {
                sent_job = Some(world.job.clone());
            }
            let mut body = world.draft_body(0, &[world.manager.id]);
            body["base_salary_cents"] = json!(13_111_100 + index);
            body["additional_terms"] = json!(format!("canary-{state}"));
            let uri = world.offers_of(&applied);
            let recruiter = &world.recruiter.token;
            let offer = assert_status(&world.call(recruiter, "POST", &uri, Some(body)).await, 201);
            if state == "draft" {
                continue;
            }
            if state == "withdrawn" {
                assert_status(&world.op(recruiter, &offer, "withdraw", None).await, 200);
                continue;
            }
            let pending = world.submit(&offer).await;
            digests.push(text(&pending["letter_sha256"]));
            if state == "pending" {
                continue;
            }
            let mut decision = approval(&pending);
            decision["comment"] = json!("canary-comment");
            let approved = assert_status(
                &world
                    .op(&world.manager.token, &pending, "approve", Some(decision))
                    .await,
                200,
            );
            if state == "sent" {
                world
                    .send(&approved, CreatedBy::User(world.recruiter.id))
                    .await
                    .expect("send");
            }
        }

        // A candidate with only a LinkedIn URL has no way into the portal.
        let portal = contact.get("linkedin_url").is_none();
        for export in world.exports(&candidate, portal).await {
            for (index, state) in states.into_iter().enumerate() {
                let pay = (13_111_100 + index).to_string();
                assert_eq!(export.text.contains(&pay), state == "sent", "{state} pay");
                let letter = format!("canary-{state}");
                assert_eq!(
                    export.text.contains(&letter),
                    state == "sent",
                    "{state} letter"
                );
            }
            assert!(!export.text.contains("canary-comment"));
            assert_eq!(export.json()["offers_status"], "complete");
        }

        // Sent to an address the candidate no longer holds, the offer is withheld.
        let (change, back) = match (contact.get("email"), contact.get("phone")) {
            (Some(email), _) => (
                json!({ "email": "elsewhere@example.com" }),
                json!({ "email": email }),
            ),
            (None, Some(phone)) => (
                json!({ "phone": "+15125550199" }),
                json!({ "phone": phone }),
            ),
            (None, None) => (
                json!({ "linkedin_url": "https://www.linkedin.com/in/elsewhere" }),
                json!({ "linkedin_url": contact["linkedin_url"] }),
            ),
        };
        let uri = format!("{}/candidates/{candidate}", world.base());
        for (body, listed, status) in [(change, 0, "partial"), (back, 1, "complete")] {
            let owner = &world.owner.token;
            assert_status(&world.call(owner, "PATCH", &uri, Some(body)).await, 200);
            // The clock is fixed, so this round's requests are told apart by clearing the others.
            let requests = format!("FROM privacy_requests WHERE candidate_id = '{candidate}'");
            testing::system_scalar(
                &world.app.pool,
                &format!(
                    "WITH cleared AS (UPDATE privacy_requests SET completeness = NULL
                     WHERE candidate_id = '{candidate}' RETURNING 1) SELECT count(*)::text FROM cleared"
                ),
            )
            .await;
            for export in world.exports(&candidate, portal).await {
                let body = export.json();
                assert_eq!(body["offers"].as_array().unwrap().len(), listed, "{body}");
                assert_eq!(body["offers_status"], status);
                // A withheld offer makes the whole answer partial, without a count of it.
                assert_eq!(body["status"], status, "{body}");
                assert_eq!(body["omitted"], json!([]), "{body}");
                assert_eq!(export.text.contains("canary-sent"), listed == 1);
                assert_eq!(export.text.contains("13111103"), listed == 1);
            }
            let recorded = testing::system_scalar(
                &world.app.pool,
                &format!("SELECT string_agg(DISTINCT completeness, ',') {requests}"),
            )
            .await;
            assert_eq!(recorded.as_deref(), Some(status));
        }

        // Another application's offer waits for the opening the sent offer holds.
        world.job = sent_job.expect("the sent offer's job");
        let waiting = world.apply().await;
        let waiting = world.draft(&waiting, 0, &[world.manager.id]).await;
        assert_problem(
            &world
                .op(&world.recruiter.token, &waiting, "submit", None)
                .await,
            409,
            "job-state-conflict",
        );

        let path = format!("{}/candidates/{candidate}/erasure", world.base());
        let body = json!({ "confirm": true });
        let erased = world
            .call(&world.owner.token, "POST", &path, Some(body))
            .await;
        assert_status(&erased, 200);
        // The unit's Country Pack holds the records, so the erasure waits for the hold to end.
        assert_eq!(erased.json()["status"], "scheduled");
        // The waiting candidate stays active, so the sweep's retention step keeps their draft.
        testing::system_execute(
            &world.app.pool,
            &format!(
                "UPDATE candidates SET last_activity_at = last_activity_at + interval '2 years'
                 WHERE id <> '{candidate}'"
            ),
        )
        .await;
        world
            .app
            .clock
            .advance(std::time::Duration::from_secs(366 * 24 * 3600));
        let erasure = ats_core::privacy::erasure::Erasure::new(
            world.app.pool.clone(),
            testing::digest_keys(),
        );
        let swept = ats_core::privacy::sweep::sweep_organization(
            &erasure,
            world.org,
            ats_core::ai::Clock::now(world.app.clock.as_ref()),
        )
        .await
        .expect("sweep");
        assert_eq!(swept.scheduled_erasures, 1);

        let offers = testing::snapshot(&world.app.pool, "job_offers").await;
        assert_eq!(offers.len(), states.len() + 1);
        let approvals = testing::snapshot(&world.app.pool, "offer_approvals").await;
        let audit = testing::snapshot(&world.app.pool, "audit_logs").await;
        let stored = [offers.join("\n"), approvals.join("\n"), audit.join("\n")].join("\n");
        for canary in ["canary-", "Candidate 0", "1311110"] {
            let row = stored.lines().find(|row| row.contains(canary));
            assert!(row.is_none(), "{canary}: {row:?}");
        }
        for digest in &digests {
            assert!(!stored.contains(digest), "a snapshot digest survived");
        }
        let count = |sql| testing::system_scalar(&world.app.pool, sql);
        assert_eq!(
            count(
                "SELECT count(*)::text FROM job_offers
                 WHERE status = 'withdrawn' AND erased_at IS NOT NULL"
            )
            .await
            .as_deref(),
            Some("5")
        );
        assert_eq!(
            count(
                "SELECT count(*)::text FROM job_offers WHERE withdrawn_reason = 'candidate_erased'"
            )
            .await
            .as_deref(),
            Some("4")
        );
        assert_eq!(
            count("SELECT count(*)::text FROM offer_approvals WHERE decision IS NULL")
                .await
                .as_deref(),
            Some("0")
        );

        // Erasure freed the opening. The sessions of a year ago have expired, so the core
        // submits.
        let keys = testing::digest_keys();
        let mut tx = testing::tenant_tx(&world.app.pool, world.org).await;
        let ctx = world.context(&keys, CreatedBy::User(world.recruiter.id));
        let id = JobOfferId::from_uuid(text(&waiting["id"]).parse().unwrap());
        offers::submit(&mut tx, &ctx, id, &emails(&world.app.pool).await)
            .await
            .expect("the opening is free");
        tx.commit().await.unwrap();
    }
}

/// A candidate without an email (spec §7.16): every operation of the gate works.
#[tokio::test]
async fn a_candidate_without_an_email_goes_through_the_whole_gate() {
    let world = World::new().await;
    for (opening, contact) in [
        json!({ "phone": "+15125550100" }),
        json!({ "linkedin_url": "https://www.linkedin.com/in/no-email" }),
    ]
    .into_iter()
    .enumerate()
    {
        let applied = world.apply_with(contact.clone()).await;
        let draft = world.draft(&applied, opening, &[world.manager.id]).await;
        let uri = world.offer_uri(&draft);
        let edit = json!({ "base_salary_cents": 12_500_000 });
        let recruiter = &world.recruiter.token;
        assert_status(&world.call(recruiter, "PATCH", &uri, Some(edit)).await, 200);
        let pending = world.submit(&draft).await;
        assert_eq!(pending["recipient"]["has_email"], false);
        assert_status(&world.op(recruiter, &pending, "recall", None).await, 200);
        let again = world.submit(&draft).await;
        let approved = assert_status(&world.approve(&world.manager.token, &again).await, 200);
        assert_eq!(approved["status"], "approved");
        let withdrawn = assert_status(&world.op(recruiter, &approved, "withdraw", None).await, 200);
        assert_eq!(withdrawn["status"], "withdrawn");
    }
}

#[derive(Debug, Clone, Copy)]
enum Step {
    Edit,
    Submit,
    Recall,
    Approve(u8),
    Reject(u8),
    Reopen,
    Withdraw,
    Send,
    /// Through the emailed link.
    Accept,
    Decline,
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        1 => Just(Step::Edit),
        3 => Just(Step::Submit),
        1 => Just(Step::Recall),
        4 => (0..5u8).prop_map(Step::Approve),
        1 => (0..5u8).prop_map(Step::Reject),
        1 => Just(Step::Reopen),
        1 => Just(Step::Withdraw),
        3 => Just(Step::Send),
        2 => Just(Step::Accept),
        1 => Just(Step::Decline),
    ]
}

/// The dispatch lock (spec §7.3): whatever the order of operations and whoever performs them, an
/// offer is sent only when every approver of its current revision approved that revision, and
/// what was sent is the snapshot they approved.
#[test]
fn no_interleaving_sends_an_offer_its_approvers_did_not_approve() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let world = runtime.block_on(World::new());
    let second = runtime.block_on(member(
        &world.app,
        world.org,
        world.unit,
        "second@example.com",
        BusinessUnitRole::HiringManager,
    ));
    let key = runtime.block_on(world.key("integration", world.owner.id));
    let mut runner = TestRunner::new(Config {
        cases: 16,
        failure_persistence: None,
        ..Config::default()
    });
    runner
        .run(&prop::collection::vec(step(), 1..24), |steps| {
            runtime.block_on(async {
                let applied = world.apply().await;
                let offer = world
                    .draft(&applied, 0, &[world.manager.id, second.id])
                    .await;
                // The two approvers, the submitter, an owner who was not named, and a key.
                let actors = [
                    &world.manager.token,
                    &second.token,
                    &world.recruiter.token,
                    &world.owner.token,
                ];
                for step in steps {
                    let current = world.get(&offer).await;
                    let recruiter = &world.recruiter.token;
                    let decide = |who: u8, operation: &'static str, body: Value| {
                        let uri = format!("{}/{operation}", world.offer_uri(&offer));
                        let world = &world;
                        let key = &key;
                        async move {
                            match actors.get(usize::from(who)) {
                                Some(token) => world.call(token, "POST", &uri, Some(body)).await,
                                None => world.call_key(key, "POST", &uri, Some(body)).await,
                            }
                        }
                    };
                    match step {
                        Step::Edit => {
                            let uri = world.offer_uri(&offer);
                            let body = json!({ "base_salary_cents": 12_000_001 });
                            world.call(recruiter, "PATCH", &uri, Some(body)).await;
                        }
                        Step::Submit => {
                            world.op(recruiter, &offer, "submit", None).await;
                        }
                        Step::Recall => {
                            world.op(recruiter, &offer, "recall", None).await;
                        }
                        Step::Approve(who) => {
                            let body = json!({
                                "revision": current["revision"],
                                "recipient_tag": current["recipient"]["tag"].as_str().unwrap_or(""),
                            });
                            decide(who, "approve", body).await;
                        }
                        Step::Reject(who) => {
                            let body = json!({ "revision": current["revision"], "comment": "No." });
                            decide(who, "reject", body).await;
                        }
                        Step::Reopen => {
                            world.op(recruiter, &offer, "reopen", None).await;
                        }
                        Step::Withdraw => {
                            world.op(recruiter, &offer, "withdraw", None).await;
                        }
                        Step::Accept | Step::Decline => {
                            let version = world.column(&offer, "link_version").await.unwrap();
                            let link = link_of(&offer, version.parse().unwrap());
                            let token = link.token(&OfferLinkKey::new(LINK_KEY));
                            let read = world.read_offer(&token).await;
                            let response = if matches!(step, Step::Accept) {
                                let state = read.json();
                                world.answer(&token, "accept", &signature(&state)).await
                            } else {
                                world.answer(&token, "decline", &refusal()).await
                            };
                            // A retried accept also answers 200 and changes nothing.
                            let retried =
                                matches!(step, Step::Accept) && current["status"] == "accepted";
                            prop_assert_eq!(
                                response.status == 200,
                                current["status"] == "sent_to_candidate" || retried,
                                "{}",
                                response.text
                            );
                        }
                        Step::Send => {
                            let sent = world
                                .send(&offer, CreatedBy::User(world.recruiter.id))
                                .await
                                .is_ok();
                            prop_assert_eq!(sent, current["status"] == "approved");
                        }
                    }
                    let after = world.get(&offer).await;
                    if ["approved", "sent_to_candidate", "accepted", "declined"]
                        .contains(&after["status"].as_str().unwrap())
                    {
                        let approvers = after["approvers"].as_array().unwrap();
                        prop_assert_eq!(approvers.len(), 2);
                        for approver in approvers {
                            prop_assert_eq!(&approver["decision"], "approved");
                            prop_assert_eq!(&approver["revision"], &after["revision"]);
                        }
                        let differing = testing::system_scalar(
                            &world.app.pool,
                            &format!(
                                "SELECT count(*)::text FROM offer_approvals a JOIN job_offers o
                                   ON o.id = a.offer_id AND o.revision = a.revision
                                 WHERE o.id = '{}'
                                   AND a.letter_sha256 IS DISTINCT FROM o.letter_sha256",
                                after["id"].as_str().unwrap()
                            ),
                        )
                        .await;
                        prop_assert_eq!(differing.as_deref(), Some("0"));
                    }
                }
                // Free the opening for the next case.
                testing::system_execute(
                    &world.app.pool,
                    "UPDATE job_openings SET status = 'open', filled_at = NULL WHERE status = 'filled'",
                )
                .await;
                world
                    .op(&world.recruiter.token, &offer, "withdraw", None)
                    .await;
                Ok(())
            })
        })
        .unwrap();
}

// Sending, sharing, and the emails of an offer (spec §7.6, §7.8, §7.16).

/// The key the test router derives its links with.
const LINK_KEY: [u8; 32] = [0x42; 32];

struct Mail {
    world: World,
    sender: Arc<RecordingEmailSender>,
}

impl Mail {
    async fn new() -> Self {
        let sender = Arc::new(RecordingEmailSender::new());
        // The router keeps no sender, so this one records what the deliveries send and no more.
        let world = World::new().await;
        Self { world, sender }
    }

    async fn deliver(&self, email: &str) -> Outcome {
        self.world.deliver_with(self.sender.clone(), email).await
    }
}

impl World {
    async fn deliver_with(&self, sender: Arc<dyn EmailSender>, email: &str) -> Outcome {
        self.deliver_on(sender, email, Arc::new(Instant::now)).await
    }

    async fn deliver_on(
        &self,
        sender: Arc<dyn EmailSender>,
        email: &str,
        monotonic: Arc<dyn Fn() -> Instant + Send + Sync>,
    ) -> Outcome {
        let settings = Settings {
            sender,
            public_origin: common::ORIGIN.to_owned(),
            link_key: OfferLinkKey::new(LINK_KEY),
            digest_keys: testing::digest_keys(),
            lock_timeout: std::time::Duration::from_secs(5),
            monotonic,
            clock: self.app.clock.clone(),
        };
        let input = OfferEmailInput {
            organization_id: self.org.as_uuid(),
            email_id: email.parse().unwrap(),
        };
        delivery::deliver(&self.app.pool, &settings, input)
            .await
            .expect("deliver")
    }

    async fn scalar(&self, sql: &str) -> Option<String> {
        testing::system_scalar(&self.app.pool, sql).await
    }

    /// The newest email row of `kind` for the offer.
    async fn email(&self, offer: &Value, kind: &str) -> String {
        let id = text(&offer["id"]);
        self.scalar(&format!(
            "SELECT id::text FROM offer_emails WHERE offer_id = '{id}' AND kind = '{kind}'
             ORDER BY link_version DESC NULLS LAST LIMIT 1"
        ))
        .await
        .expect("an email row")
    }

    async fn email_state(&self, email: &str) -> String {
        self.scalar(&format!(
            "SELECT concat_ws(':', status, skip_reason) FROM offer_emails WHERE id = '{email}'"
        ))
        .await
        .expect("an email row")
    }

    /// Everything a refused dispatch must leave as it was.
    async fn dispatch_state(&self) -> Vec<String> {
        let mut rows = Vec::new();
        for table in [
            "job_offers",
            "offer_emails",
            "link_share_grants",
            "audit_logs",
        ] {
            rows.extend(testing::snapshot(&self.app.pool, table).await);
        }
        rows
    }

    async fn approved(&self, applied: &Applied, opening: usize) -> Value {
        let pending = self.pending(applied, opening, &[self.manager.id]).await;
        assert_status(&self.approve(&self.manager.token, &pending).await, 200)
    }

    async fn dispatch(&self, token: &str, offer: &Value, operation: &str) -> TestResponse {
        self.op(token, offer, operation, Some(json!({}))).await
    }

    async fn change_contact(&self, token: &str, applied: &Applied, body: Value) {
        let uri = format!("{}/candidates/{}", self.base(), applied.candidate);
        assert_status(&self.call(token, "PATCH", &uri, Some(body)).await, 200);
    }

    async fn audit(&self, action: &str) -> Vec<String> {
        testing::snapshot(&self.app.pool, "audit_logs")
            .await
            .into_iter()
            .filter(|row| row.contains(&format!("\"{action}\"")))
            .collect()
    }
}

/// The token of the link in an email body or a shared URL.
fn link_token(text: &str) -> &str {
    let prefix = format!("{}/offer/open#token=", common::ORIGIN);
    let rest = text.split_once(&prefix).expect("an offer link").1;
    rest.split_whitespace().next().expect("a token")
}

fn link_of(offer: &Value, link_version: i32) -> OfferLink {
    OfferLink {
        offer_id: JobOfferId::from_uuid(text(&offer["id"]).parse().unwrap()),
        link_version,
    }
}

#[tokio::test]
async fn a_send_emails_a_link_that_only_the_delivery_derives() {
    let Mail { world, sender } = &Mail::new().await;
    let applied = world.apply().await;
    let pending = world.pending(&applied, 0, &[world.manager.id]).await;

    let request = world.email(&pending, "approval_request").await;
    assert_eq!(
        world.deliver_with(sender.clone(), &request).await,
        Outcome::Sent
    );
    let asked = &sender.sent()[0].email;
    assert_eq!(asked.to()[0].address(), "manager@example.com");
    let offer_page = format!("{}/offers?offer={}", common::ORIGIN, text(&pending["id"]));
    assert!(
        asked.text_body().contains(&offer_page),
        "{}",
        asked.text_body()
    );

    let approved = assert_status(&world.approve(&world.manager.token, &pending).await, 200);
    let recruiter = &world.recruiter.token;
    let sent = assert_status(&world.dispatch(recruiter, &approved, "send").await, 200);
    assert_eq!(sent["status"], "sent_to_candidate");
    assert_eq!(sent["link_delivery"], "email");
    assert_eq!(sent["deliveries"][0]["kind"], "offer_sent");
    assert_eq!(sent["deliveries"][0]["status"], "pending");

    let email = world.email(&sent, "offer_sent").await;
    assert_eq!(
        world.deliver_with(sender.clone(), &email).await,
        Outcome::Sent
    );
    // A second run of the same job sends nothing.
    assert_eq!(
        world.deliver_with(sender.clone(), &email).await,
        Outcome::Nothing
    );
    assert_eq!(sender.sent().len(), 2);
    let message = &sender.sent()[1].email;
    assert_eq!(message.to()[0].address(), "c0@example.com");
    let token = link_token(message.text_body()).to_owned();
    let key = OfferLinkKey::new(LINK_KEY);
    assert_eq!(OfferLink::verify(&key, &token), Some(link_of(&sent, 1)));
    let rows = world.dispatch_state().await.join("\n");
    assert!(!rows.contains(&token), "the link is never stored");

    let audit = world.audit("offer.sent").await;
    assert_eq!(audit.len(), 1);
    assert!(
        audit[0].contains(&world.recruiter.id.to_string()),
        "{audit:?}"
    );
    assert!(
        audit[0].contains("\"recipient_changed_since_approval\": false"),
        "{audit:?}"
    );
    assert!(!audit[0].contains("example.com"), "{audit:?}");
    assert_eq!(world.audit("offer.email_sent").await.len(), 2);

    // Only an offer that is approved and unsent can be sent.
    assert_problem(
        &world.dispatch(recruiter, &sent, "send").await,
        409,
        "offer-state-conflict",
    );
}

#[tokio::test]
async fn an_api_key_sends_and_resends_to_the_contact_the_approval_covered() {
    let world = World::new().await;
    let key = world.key("integration", world.owner.id).await;
    let applied = world.apply().await;
    let approved = world.approved(&applied, 0).await;
    for operation in ["send", "resend"] {
        let uri = format!("{}/{operation}", world.offer_uri(&approved));
        assert_status(
            &world.call_key(&key, "POST", &uri, Some(json!({}))).await,
            200,
        );
    }
}

#[tokio::test]
async fn only_a_user_dispatches_to_a_contact_the_approval_did_not_cover() {
    let world = World::new().await;
    let key = world.key("integration", world.owner.id).await;
    let applied = world.apply().await;
    let approved = world.approved(&applied, 0).await;
    world
        .change_contact(
            &world.owner.token,
            &applied,
            json!({ "email": "new@example.com" }),
        )
        .await;

    for (operation, at, action) in [("send", 0, "offer.sent"), ("resend", 1, "offer.resent")] {
        if operation == "resend" {
            let other = json!({ "email": "newer@example.com" });
            world
                .change_contact(&world.owner.token, &applied, other)
                .await;
        }
        let before = world.dispatch_state().await;
        let uri = format!("{}/{operation}", world.offer_uri(&approved));
        assert_problem(
            &world.call_key(&key, "POST", &uri, Some(json!({}))).await,
            403,
            "recipient-change-needs-user",
        );
        assert_eq!(world.dispatch_state().await, before, "{operation} {at}");

        let recruiter = &world.recruiter.token;
        assert_status(&world.dispatch(recruiter, &approved, operation).await, 200);
        let audit = world.audit(action).await;
        assert!(
            audit[0].contains("\"recipient_changed_since_approval\": true"),
            "{audit:?}"
        );
        assert!(
            audit[0].contains(&world.recruiter.id.to_string()),
            "{audit:?}"
        );
        let authorized = world
            .scalar(
                "SELECT (recipient_authorized_by IS NOT NULL
                   AND recipient_authorized_sha256 = recipient_email_sha256)::text
                 FROM job_offers",
            )
            .await;
        assert_eq!(authorized.as_deref(), Some("true"), "{operation}");
    }

    let updated = world.audit("candidate.updated").await;
    assert!(
        updated
            .iter()
            .all(|row| row.contains("\"email_changed\": true")),
        "{updated:?}"
    );
}

/// Spec §7.6, **A correction ends every link**: A to B to A.
#[tokio::test]
async fn a_correction_ends_the_link_and_the_queued_email_even_when_it_is_undone() {
    let mail = Mail::new().await;
    let world = &mail.world;
    let applied = world.apply().await;
    let approved = world.approved(&applied, 0).await;
    let recruiter = &world.recruiter.token;
    let sent = assert_status(&world.dispatch(recruiter, &approved, "send").await, 200);
    let queued = world.email(&sent, "offer_sent").await;

    for email in ["b@example.com", "c0@example.com"] {
        let body = json!({ "email": email });
        world
            .change_contact(&world.owner.token, &applied, body)
            .await;
    }

    assert_eq!(
        world.email_state(&queued).await,
        "skipped:recipient_changed"
    );
    assert_eq!(mail.deliver(&queued).await, Outcome::Nothing);
    assert!(mail.sender.sent().is_empty());
    let version = world
        .scalar("SELECT link_version::text FROM job_offers")
        .await;
    assert_eq!(version.as_deref(), Some("3"));

    assert_status(&world.dispatch(recruiter, &approved, "resend").await, 200);
    let again = world.email(&sent, "offer_sent").await;
    assert_eq!(mail.deliver(&again).await, Outcome::Sent);
    let message = &mail.sender.sent()[0].email;
    assert_eq!(message.to()[0].address(), "c0@example.com");
    let key = OfferLinkKey::new(LINK_KEY);
    assert_eq!(
        OfferLink::verify(&key, link_token(message.text_body())),
        Some(link_of(&sent, 4))
    );
}

/// ADR 0024 A2: a write that keeps the candidate's activity still ends the links, at its own time.
#[tokio::test]
async fn a_correction_that_keeps_the_activity_ends_the_link_at_the_time_of_the_write() {
    let mail = Mail::new().await;
    let world = &mail.world;
    let applied = world.apply().await;
    let approved = world.approved(&applied, 0).await;
    let recruiter = &world.recruiter.token;
    let sent = assert_status(&world.dispatch(recruiter, &approved, "send").await, 200);
    let queued = world.email(&sent, "offer_sent").await;
    let at = "2027-03-04T05:06:07Z";
    let activity = "SELECT last_activity_at::text || ' ' || retention_until::text FROM candidates";
    let before = world.scalar(activity).await;
    let ids = world
        .scalar(
            "SELECT concat_ws(' ', organization_id, business_unit_id, candidate_id)
             FROM job_offers",
        )
        .await
        .unwrap();
    let mut ids = ids.split(' ').map(|id| id.parse::<uuid::Uuid>().unwrap());
    let organization = ids.next().unwrap();
    let (unit, candidate) = (ids.next().unwrap(), ids.next().unwrap());
    let unit = BusinessUnitId::from_uuid(unit);
    let candidate = CandidateId::from_uuid(candidate);
    let mut tx = testing::tenant_tx(&world.app.pool, OrganizationId::from_uuid(organization)).await;
    let mut fields = repo::candidates::get(&mut tx, unit, candidate)
        .await
        .unwrap()
        .unwrap()
        .fields()
        .unwrap();
    fields.email = Some("b@example.com".to_owned());

    repo::candidates::update_dated(
        &mut tx,
        &testing::digest_keys(),
        unit,
        candidate,
        &fields,
        None,
        at.parse().unwrap(),
    )
    .await
    .unwrap()
    .unwrap();
    tx.commit().await.unwrap();

    assert_eq!(
        world.email_state(&queued).await,
        "skipped:recipient_changed"
    );
    let ended = world
        .scalar("SELECT link_version::text || ' ' || (extract(epoch FROM updated_at)::bigint)::text FROM job_offers")
        .await;
    let at: jiff::Timestamp = at.parse().unwrap();
    assert_eq!(ended, Some(format!("2 {}", at.as_second())));
    assert_eq!(world.scalar(activity).await, before);
}

#[tokio::test]
async fn a_delivery_skips_what_must_not_go_and_retries_what_could() {
    let mail = Mail::new().await;
    let world = &mail.world;
    let applied = world.apply().await;
    let approved = world.approved(&applied, 0).await;
    let recruiter = &world.recruiter.token;
    let sent = assert_status(&world.dispatch(recruiter, &approved, "send").await, 200);
    let first = world.email(&sent, "offer_sent").await;
    assert_status(&world.dispatch(recruiter, &approved, "resend").await, 200);
    assert_eq!(world.email_state(&first).await, "skipped:link_superseded");

    let second = world.email(&sent, "offer_sent").await;
    mail.sender.fail_next(EmailError::Unavailable);
    assert_eq!(mail.deliver(&second).await, Outcome::Retry);
    assert_eq!(world.email_state(&second).await, "pending");
    mail.sender.fail_next(EmailError::Rejected {
        permanent: true,
        cause: ats_core::email::RejectionCause::Other,
    });
    assert_eq!(mail.deliver(&second).await, Outcome::Failed);
    assert_eq!(world.email_state(&second).await, "failed");
    assert!(world.audit("offer.email_sent").await.is_empty());

    assert_status(&world.dispatch(recruiter, &approved, "resend").await, 200);
    let third = world.email(&sent, "offer_sent").await;
    assert_status(&world.op(recruiter, &approved, "withdraw", None).await, 200);
    assert_eq!(mail.deliver(&third).await, Outcome::Skipped);
    assert_eq!(world.email_state(&third).await, "skipped:offer_withdrawn");
    assert!(mail.sender.sent().is_empty());
}

/// Resend refuses a reused key with another payload (`409`), so a retry must post the bytes of
/// the first attempt: otherwise a delivered offer can end `failed`.
#[tokio::test]
async fn a_retried_offer_email_posts_the_same_request() {
    let world = World::new().await;
    let applied = world.apply().await;
    let approved = world.approved(&applied, 0).await;
    let recruiter = &world.recruiter.token;
    let sent = assert_status(&world.dispatch(recruiter, &approved, "send").await, 200);
    let attempt = async |email: &str, status: u16| {
        let mock = MockResend::start(Fixture {
            status,
            headers: Default::default(),
            body: json!({}),
        })
        .await;
        let outcome = world
            .deliver_with(Arc::new(email_support::sender(&mock)), email)
            .await;
        (outcome, mock.requests().remove(0))
    };

    let first = world.email(&sent, "offer_sent").await;
    let (outcome, lost) = attempt(&first, 500).await;
    assert_eq!(outcome, Outcome::Retry);
    let (outcome, retried) = attempt(&first, 200).await;
    assert_eq!(outcome, Outcome::Sent);
    assert_eq!(lost.body, retried.body);
    assert_eq!(
        lost.header("idempotency-key"),
        retried.header("idempotency-key")
    );
    let header = |request: &Captured| {
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        text(&body["headers"]["Message-ID"])
    };
    let stored = world
        .scalar(&format!(
            "SELECT message_id FROM offer_emails WHERE id = '{first}'"
        ))
        .await
        .expect("a message id");
    assert_eq!(header(&retried), format!("<{stored}>"));

    // A resend is another message.
    assert_status(&world.dispatch(recruiter, &approved, "resend").await, 200);
    let second = world.email(&sent, "offer_sent").await;
    let (_, resent) = attempt(&second, 200).await;
    assert_ne!(
        resent.header("idempotency-key"),
        retried.header("idempotency-key")
    );
    assert_ne!(header(&resent), header(&retried));
}

/// Spec §7.8: an approver is emailed only while they hold the unit's offer now.
#[tokio::test]
async fn an_approval_request_skips_an_approver_who_lost_the_unit() {
    let mail = Mail::new().await;
    let world = &mail.world;
    let applied = world.apply().await;
    let pending = world.pending(&applied, 0, &[world.manager.id]).await;
    let request = world.email(&pending, "approval_request").await;
    testing::system_execute(
        &world.app.pool,
        &format!(
            "DELETE FROM business_unit_memberships WHERE user_id = '{}'",
            world.manager.id
        ),
    )
    .await;

    assert_eq!(mail.deliver(&request).await, Outcome::Skipped);
    assert_eq!(
        world.email_state(&request).await,
        "skipped:recipient_no_access"
    );
    assert!(mail.sender.sent().is_empty());
}

/// A sent offer's email, with the clock moved to `before` short of the offer's expiry.
async fn offer_email_near_expiry(before: Duration) -> (Mail, String) {
    let mail = Mail::new().await;
    let world = &mail.world;
    let applied = world.apply().await;
    let approved = world.approved(&applied, 0).await;
    let response = world
        .dispatch(&world.recruiter.token, &approved, "send")
        .await;
    let sent = assert_status(&response, 200);
    let email = world.email(&sent, "offer_sent").await;
    let expires_at: jiff::Timestamp = text(&sent["expires_at"]).parse().unwrap();
    let now = ats_core::ai::Clock::now(world.app.clock.as_ref());
    let left = expires_at.duration_since(now).unsigned_abs();
    world.app.clock.advance(left - before);
    (mail, email)
}

/// Spec §7.8: an offer's link is not mailed from the instant the offer expires.
#[tokio::test]
async fn an_expired_offer_is_not_mailed() {
    let (mail, email) = offer_email_near_expiry(Duration::from_secs(1)).await;
    assert_eq!(mail.deliver(&email).await, Outcome::Sent);

    let (mail, email) = offer_email_near_expiry(Duration::ZERO).await;
    assert_eq!(mail.deliver(&email).await, Outcome::Failed);
    assert_eq!(mail.world.email_state(&email).await, "failed");
    let attempts = format!("SELECT attempts::text FROM offer_emails WHERE id = '{email}'");
    assert_eq!(mail.world.scalar(&attempts).await.as_deref(), Some("0"));
    assert!(mail.sender.sent().is_empty());
}

/// Spec §7.8: the receipt of an accepted offer still goes out after the offer's expiry.
#[tokio::test]
async fn a_receipt_goes_out_after_the_offers_expiry() {
    let mail = Mail::new().await;
    let world = &mail.world;
    let applied = world.apply().await;
    let approved = world.approved(&applied, 0).await;
    let recruiter = &world.recruiter.token;
    let sent = assert_status(&world.dispatch(recruiter, &approved, "send").await, 200);
    let token = link_of(&sent, 1).token(&OfferLinkKey::new(LINK_KEY));
    let state = world.state(&token).await;
    let answer = world.answer(&token, "accept", &signature(&state)).await;
    assert_status(&answer, 200);
    world
        .app
        .clock
        .advance(Duration::from_secs(366 * 24 * 3600));

    let receipt = world.email(&sent, "offer_accepted_receipt").await;
    assert_eq!(mail.deliver(&receipt).await, Outcome::Sent);
}

/// Spec §7.8: an archived unit's offers are told only to who manages units.
#[tokio::test]
async fn a_user_email_of_an_archived_unit_goes_only_to_who_manages_units() {
    let mail = Mail::new().await;
    let world = &mail.world;
    let applied = world.apply().await;
    let approvers = [world.manager.id, world.owner.id];
    let pending = world.pending(&applied, 0, &approvers).await;
    let requests = approval_requests(world, &pending).await;
    testing::create_business_unit(&world.app.pool, world.org, "Other").await;
    let archive = format!("/v1/business-units/{}/archive", world.unit);
    let archived = world.call(&world.owner.token, "POST", &archive, None).await;
    assert_status(&archived, 200);

    for request in requests {
        assert_only_the_owner_is_told(&mail, &request).await;
    }
}

#[tokio::test]
async fn an_answer_in_an_archived_unit_is_told_only_to_who_manages_units() {
    let mail = Mail::new().await;
    let world = &mail.world;
    let applied = world.apply().await;
    let approvers = [world.manager.id, world.owner.id];
    let pending = world.pending(&applied, 0, &approvers).await;
    let approved = assert_status(&world.approve(&world.manager.token, &pending).await, 200);
    let approved = assert_status(&world.approve(&world.owner.token, &approved).await, 200);
    let response = world
        .dispatch(&world.recruiter.token, &approved, "send")
        .await;
    let sent = assert_status(&response, 200);
    let token = link_of(&sent, 1).token(&OfferLinkKey::new(LINK_KEY));
    assert_status(&world.answer(&token, "decline", &refusal()).await, 200);
    testing::create_business_unit(&world.app.pool, world.org, "Other").await;
    let archive = format!("/v1/business-units/{}/archive", world.unit);
    let archived = world.call(&world.owner.token, "POST", &archive, None).await;
    assert_status(&archived, 200);

    let id = text(&sent["id"]);
    let rows = world
        .scalar(&format!(
            "SELECT string_agg(id::text, ',') FROM offer_emails
             WHERE offer_id = '{id}' AND kind = 'offer_answered'"
        ))
        .await
        .expect("answer emails");
    for email in rows.split(',') {
        assert_only_the_owner_is_told(&mail, email).await;
    }
    assert!(!mail.sender.sent().is_empty());
}

async fn assert_only_the_owner_is_told(mail: &Mail, email: &str) {
    let world = &mail.world;
    let to_owner = format!(
        "SELECT (recipient->>'id' = '{}')::text FROM offer_emails WHERE id = '{email}'",
        world.owner.id
    );
    if world.scalar(&to_owner).await.as_deref() == Some("true") {
        assert_eq!(mail.deliver(email).await, Outcome::Sent);
    } else {
        assert_eq!(mail.deliver(email).await, Outcome::Skipped);
        assert_eq!(
            world.email_state(email).await,
            "skipped:recipient_no_access"
        );
    }
}

/// The rows of the offer's approval requests, oldest first.
async fn approval_requests(world: &World, offer: &Value) -> Vec<String> {
    let id = text(&offer["id"]);
    world
        .scalar(&format!(
            "SELECT string_agg(id::text, ',' ORDER BY created_at) FROM offer_emails
             WHERE offer_id = '{id}' AND kind = 'approval_request'"
        ))
        .await
        .expect("an approval request")
        .split(',')
        .map(str::to_owned)
        .collect()
}

#[tokio::test]
async fn an_approval_request_of_a_decided_or_recalled_offer_is_not_sent() {
    let mail = Mail::new().await;
    let world = &mail.world;
    let applied = world.apply().await;

    let decided = world.pending(&applied, 0, &[world.manager.id]).await;
    let request = approval_requests(world, &decided).await.remove(0);
    assert_status(&world.approve(&world.manager.token, &decided).await, 200);
    assert_eq!(mail.deliver(&request).await, Outcome::Skipped);
    assert_eq!(
        world.email_state(&request).await,
        "skipped:recipient_no_access"
    );

    let other = world.apply().await;
    let recalled = world.pending(&other, 1, &[world.manager.id]).await;
    let request = approval_requests(world, &recalled).await.remove(0);
    let recruiter = &world.recruiter.token;
    assert_status(&world.op(recruiter, &recalled, "recall", None).await, 200);
    assert_eq!(mail.deliver(&request).await, Outcome::Skipped);
    assert!(mail.sender.sent().is_empty());
}

#[tokio::test]
async fn a_resubmitted_offer_asks_its_approver_once() {
    let mail = Mail::new().await;
    let world = &mail.world;
    let applied = world.apply().await;
    let pending = world.pending(&applied, 0, &[world.manager.id]).await;
    let recruiter = &world.recruiter.token;
    let recalled = assert_status(&world.op(recruiter, &pending, "recall", None).await, 200);
    world.app.clock.advance(Duration::from_secs(1));
    let resubmitted = world.submit(&recalled).await;

    let requests = approval_requests(world, &resubmitted).await;
    let [stale, current] = requests.as_slice() else {
        panic!("{requests:?}");
    };
    assert_eq!(mail.deliver(stale).await, Outcome::Skipped);
    assert_eq!(mail.deliver(current).await, Outcome::Sent);
    assert_eq!(mail.sender.sent().len(), 1);
}

#[tokio::test]
async fn a_delivery_that_outran_its_claim_sends_nothing() {
    let mail = Mail::new().await;
    let world = &mail.world;
    let email = world.sent_email(0).await;
    // The claim lasts 45 seconds and a send may take 15: 31 seconds after the claim is too late.
    let start = Instant::now();
    let reads = std::sync::atomic::AtomicU64::new(0);
    let late = Arc::new(move || {
        let read = reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        start + Duration::from_secs(31 * read.min(1))
    });

    let outcome = world.deliver_on(mail.sender.clone(), &email, late).await;

    assert_eq!(outcome, Outcome::Retry);
    assert!(mail.sender.sent().is_empty());
    assert_eq!(world.email_state(&email).await, "sending");

    world.leave_sending(&email, 1, "-1 second").await;
    assert_eq!(mail.deliver(&email).await, Outcome::Sent);
    assert_eq!(mail.sender.sent().len(), 1);
    assert_eq!(world.email_state(&email).await, "sent");
}

#[tokio::test]
async fn a_candidate_without_an_email_is_sent_to_and_told_nothing() {
    let world = World::new().await;
    for (opening, contact) in [
        json!({ "phone": "+15125550100" }),
        json!({ "linkedin_url": "https://www.linkedin.com/in/no-email-send" }),
    ]
    .into_iter()
    .enumerate()
    {
        let applied = world.apply_with(contact).await;
        let approved = world.approved(&applied, opening).await;
        let recruiter = &world.recruiter.token;
        for operation in ["send", "resend"] {
            let sent = assert_status(&world.dispatch(recruiter, &approved, operation).await, 200);
            assert_eq!(sent["link_delivery"], "no_email");
            let deliveries = sent["deliveries"].as_array().unwrap();
            assert!(
                deliveries
                    .iter()
                    .all(|d| d["status"] == "skipped" && d["skip_reason"] == "no_email"),
                "{deliveries:?}"
            );
        }
    }
    let queued = world
        .scalar(
            "SELECT count(*)::text FROM underway.task
             WHERE task_queue_name = 'offers.email' AND input::text LIKE '%' || (
                 SELECT id::text FROM offer_emails WHERE kind = 'offer_sent' LIMIT 1) || '%'",
        )
        .await;
    assert_eq!(queued.as_deref(), Some("0"));
}

#[tokio::test]
async fn a_share_hands_one_user_a_link_that_ends_every_other() {
    let mail = Mail::new().await;
    let world = &mail.world;
    let key = world.key("integration", world.owner.id).await;
    let applied = world.apply().await;
    let approved = world.approved(&applied, 0).await;
    let recruiter = &world.recruiter.token;
    let unsent = world.dispatch(recruiter, &approved, "share").await;
    assert_problem(&unsent, 409, "offer-state-conflict");
    assert_status(&world.dispatch(recruiter, &approved, "send").await, 200);
    let emailed = world.email(&approved, "offer_sent").await;

    let before = world.dispatch_state().await;
    let uri = format!("{}/share", world.offer_uri(&approved));
    assert_status(
        &world.call_key(&key, "POST", &uri, Some(json!({}))).await,
        403,
    );
    let phone = json!({ "contact": "phone" });
    assert_problem(
        &world.op(recruiter, &approved, "share", Some(phone)).await,
        409,
        "offer-contact-unavailable",
    );
    for days in [0, 31] {
        let body = json!({ "expires_in_days": days });
        assert_status(
            &world.op(recruiter, &approved, "share", Some(body)).await,
            422,
        );
    }
    assert_eq!(world.dispatch_state().await, before);

    let response = world.dispatch(recruiter, &approved, "share").await;
    let shared = assert_status(&response, 200);
    assert_eq!(response.headers["cache-control"], "no-store");
    assert_eq!(shared["offer"]["link_delivery"], "shared");
    let token = link_token(shared["url"].as_str().unwrap()).to_owned();
    let link_key = OfferLinkKey::new(LINK_KEY);
    assert_eq!(
        OfferLink::verify(&link_key, &token),
        Some(link_of(&approved, 2))
    );
    assert_eq!(world.email_state(&emailed).await, "skipped:link_superseded");
    let grant = world
        .scalar(
            "SELECT g.shared_by::text FROM link_share_grants g
             JOIN job_offers o ON o.share_grant_id = g.id
             WHERE g.link_version = 2 AND g.binding_sha256 IS NOT NULL",
        )
        .await;
    assert_eq!(grant, Some(world.recruiter.id.to_string()));
    let audit = world.audit("offer.shared").await;
    assert!(
        audit[0].contains(&world.recruiter.id.to_string()),
        "{audit:?}"
    );
    let stored = world.dispatch_state().await.join("\n");
    assert!(!stored.contains(&token), "the link is never stored");
    let queued = world
        .scalar("SELECT string_agg(input::text, ' ') FROM underway.task")
        .await
        .expect("queued jobs");
    assert!(!queued.contains(&token), "no job input carries the link");
    assert!(!world.get(&approved).await.to_string().contains(&token));
    for export in world.exports(&applied.candidate, false).await {
        assert!(!export.text.contains(&token));
    }
}

/// Spec §7.2: the start date is refused only once it is past everywhere, at UTC-12.
#[tokio::test]
async fn a_start_date_is_in_the_past_only_before_today_at_utc_minus_twelve() {
    let world = World::new().await;
    let keys = testing::digest_keys();
    let emails = emails(&world.app.pool).await;
    for (opening, start_date, ready) in [(0, "2026-12-23", true), (1, "2026-12-22", false)] {
        let applied = world.apply().await;
        let mut body = world.draft_body(opening, &[world.manager.id]);
        body["start_date"] = json!(start_date);
        let uri = world.offers_of(&applied);
        let recruiter = &world.recruiter.token;
        let draft = assert_status(&world.call(recruiter, "POST", &uri, Some(body)).await, 201);

        let mut tx = testing::tenant_tx(&world.app.pool, world.org).await;
        let mut ctx = world.context(&keys, CreatedBy::User(world.recruiter.id));
        ctx.now = "2026-12-24T01:00:00Z".parse().unwrap();
        let id = JobOfferId::from_uuid(text(&draft["id"]).parse().unwrap());
        match offers::submit(&mut tx, &ctx, id, &emails).await {
            Ok(()) => assert!(ready, "{start_date} was accepted"),
            Err(OfferError::NotReady(issues)) => {
                assert!(!ready, "{start_date} was refused");
                assert!(issues.iter().any(|i| i.code == "offer.start_date_in_past"));
            }
            Err(error) => panic!("{error}"),
        }
    }
}

/// Holds a send until the test releases it.
#[derive(Default)]
struct GatedSender {
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
    inner: RecordingEmailSender,
}

impl EmailSender for GatedSender {
    fn send(&self, email: OutboundEmail) -> BoxFuture<'_, Result<SentEmail, EmailError>> {
        Box::pin(async move {
            self.entered.notify_one();
            self.release.notified().await;
            self.inner.send(email).await
        })
    }
}

/// Spec §7.13: erasure clears every digest of an address, and a result written late restores none.
#[tokio::test]
async fn erasure_clears_the_emails_and_grants_even_under_a_send_in_flight() {
    let world = World::new().await;
    let applied = world.apply().await;
    let approved = world.approved(&applied, 0).await;
    let recruiter = &world.recruiter.token;
    for operation in ["send", "share", "resend"] {
        assert_status(&world.dispatch(recruiter, &approved, operation).await, 200);
    }
    let email = world.email(&approved, "offer_sent").await;
    let gate = Arc::new(GatedSender::default());
    let delivery = world.deliver_with(gate.clone(), &email);
    let erasure = async {
        gate.entered.notified().await;
        let path = format!("{}/candidates/{}/erasure", world.base(), applied.candidate);
        let body = json!({ "confirm": true });
        assert_status(
            &world
                .call(&world.owner.token, "POST", &path, Some(body))
                .await,
            200,
        );
        world
            .app
            .clock
            .advance(std::time::Duration::from_secs(366 * 24 * 3600));
        let erasure = ats_core::privacy::erasure::Erasure::new(
            world.app.pool.clone(),
            testing::digest_keys(),
        );
        let now = ats_core::ai::Clock::now(world.app.clock.as_ref());
        ats_core::privacy::sweep::sweep_organization(&erasure, world.org, now)
            .await
            .expect("sweep");
        gate.release.notify_one();
    };
    let (outcome, ()) = tokio::join!(delivery, erasure);

    assert_eq!(outcome, Outcome::Sent);
    assert_eq!(world.email_state(&email).await, "sent");
    let left = world
        .scalar(
            "SELECT concat_ws(',',
                (SELECT count(*) FROM offer_emails),
                (SELECT count(*) FROM offer_emails WHERE recipient_email_sha256 IS NOT NULL),
                (SELECT count(*) FROM link_share_grants),
                (SELECT count(*) FROM link_share_grants WHERE binding_sha256 IS NOT NULL))",
        )
        .await;
    // The approval request and the two candidate rows stay; their digests do not.
    assert_eq!(left.as_deref(), Some("3,0,1,0"));
}

/// Spec §9 S2: each kind of this part arrives over SMTP.
#[tokio::test]
async fn both_kinds_of_offer_email_arrive_in_mailpit() {
    let mailpit = Mailpit::from_env();
    let from = Mailbox::new("no-reply@veytor.test").unwrap();
    let smtp = Arc::new(SmtpSender::new(&mailpit.smtp_settings(), from).unwrap());
    let world = World::new().await;
    let applied = world.apply().await;
    let pending = world.pending(&applied, 0, &[world.manager.id]).await;
    // An approval request is sent only while the offer waits for that decision.
    let request = world.email(&pending, "approval_request").await;
    assert_eq!(
        world.deliver_with(smtp.clone(), &request).await,
        Outcome::Sent
    );
    let approved = assert_status(&world.approve(&world.manager.token, &pending).await, 200);
    let recruiter = &world.recruiter.token;
    let sent = assert_status(&world.dispatch(recruiter, &approved, "send").await, 200);

    let token = link_of(&sent, 1).token(&OfferLinkKey::new(LINK_KEY));
    let state = world.state(&token).await;
    assert_status(
        &world.answer(&token, "accept", &signature(&state)).await,
        200,
    );

    for (kind, to) in [
        ("approval_request", "manager@example.com"),
        ("offer_sent", "c0@example.com"),
        ("offer_accepted_receipt", "c0@example.com"),
        ("offer_answered", ""),
    ] {
        let email = world.email(&sent, kind).await;
        if kind != "approval_request" {
            assert_eq!(
                world.deliver_with(smtp.clone(), &email).await,
                Outcome::Sent
            );
        }
        let message_id = world
            .scalar(&format!(
                "SELECT message_id FROM offer_emails WHERE id = '{email}'"
            ))
            .await
            .expect("a message id");
        let message = mailpit
            .find_by_message_id(&message_id, std::time::Duration::from_secs(10))
            .await;
        // The submitter or the approver, whichever row is newest.
        if !to.is_empty() {
            assert_eq!(message.to[0].address, to, "{kind}");
        }
        assert!(
            message.text.contains("Backend Engineer"),
            "{}",
            message.text
        );
        assert!(!message.text.contains('{'), "{}", message.text);
        assert!(!message.text.contains("12,000,000") && !message.text.contains("120,000"));
    }
}

// The candidate offer page (spec §7.6).

impl World {
    async fn read_offer(&self, token: &str) -> TestResponse {
        let mut request = common::session_request("GET", "/v1/offers/current", None, None);
        request.headers_mut().insert(
            "authorization",
            axum::http::HeaderValue::from_str(&format!("Offer {token}")).unwrap(),
        );
        common::send(&self.app.router, request).await
    }

    /// Shares a sent offer and returns the token of the new link.
    async fn share_token(&self, offer: &Value) -> String {
        let response = self.dispatch(&self.recruiter.token, offer, "share").await;
        let shared = assert_status(&response, 200);
        link_token(shared["url"].as_str().unwrap()).to_owned()
    }

    async fn sent(&self, applied: &Applied, opening: usize) -> Value {
        let approved = self.approved(applied, opening).await;
        let recruiter = &self.recruiter.token;
        assert_status(&self.dispatch(recruiter, &approved, "send").await, 200)
    }
}

#[tokio::test]
async fn the_link_reads_the_frozen_offer_and_the_disclosure_and_records_one_view() {
    let world = World::new().await;
    let applied = world.apply().await;
    let offer = world.sent(&applied, 0).await;
    let token = link_of(&offer, 1).token(&OfferLinkKey::new(LINK_KEY));

    let response = world.read_offer(&token).await;
    let state = assert_status(&response, 200);
    assert_eq!(response.headers["cache-control"], "no-store");
    assert_eq!(state["status"], "sent_to_candidate");
    assert_eq!(state["job_title"], "Backend Engineer");
    assert_eq!(state["terms"]["base_salary_cents"], 12_000_000);
    assert_eq!(state["letter"]["text"], offer["rendered_letter"]);
    assert_eq!(state["letter"]["sha256"], offer["letter_sha256"]);
    assert_eq!(state["answer"], Value::Null);
    assert_eq!(state["notified_by_email"], true);
    assert_eq!(
        state["notice"]["privacy_portal_url"],
        format!("{}/privacy/offers", common::ORIGIN)
    );
    let text = ats_core::country_packs::current_disclosure(
        ats_core::country_packs::CountryPackRegistry::for_country(
            ats_core::country_packs::CountryCode::parse("US").unwrap(),
        )
        .id(),
        ats_core::country_packs::NoticeLocale::EnUs,
    )
    .unwrap();
    assert_eq!(state["disclosure"]["text"], text.text);
    assert_eq!(state["disclosure"]["sha256"], text.sha256_hex());
    assert!(!response.text.contains(&world.manager.id.to_string()));
    assert_status(&world.read_offer(&token).await, 200);
    assert_eq!(world.audit("offer.viewed").await.len(), 1);

    let shared = world.share_token(&offer).await;
    let state = assert_status(&world.read_offer(&shared).await, 200);
    assert_eq!(state["notified_by_email"], false);
    assert_eq!(world.audit("offer.viewed").await.len(), 2);
}

/// Spec §9 S2: each pack in both locales of the candidate, and `generic` for a country without
/// a pack of its own.
#[tokio::test]
async fn the_disclosure_is_of_the_job_s_country_in_the_candidate_s_locale() {
    use ats_core::country_packs::{CountryPackRegistry, NoticeLocale, current_disclosure};
    let world = World::new().await;
    let applied = world.apply().await;
    let offer = world.sent(&applied, 0).await;
    let token = link_of(&offer, 1).token(&OfferLinkKey::new(LINK_KEY));
    for country in ["US", "DE", "BR", "JP"] {
        for locale in NoticeLocale::ALL {
            testing::system_execute(
                &world.app.pool,
                &format!("UPDATE jobs SET location_country_code = '{country}', location_subdivision_code = NULL"),
            )
            .await;
            testing::system_execute(
                &world.app.pool,
                &format!("UPDATE candidates SET locale = '{}'", locale.as_str()),
            )
            .await;
            let pack = CountryPackRegistry::for_country(
                ats_core::country_packs::CountryCode::parse(country).unwrap(),
            )
            .id();
            let expected = current_disclosure(pack, locale).unwrap();
            let state = assert_status(&world.read_offer(&token).await, 200);
            assert_eq!(state["disclosure"]["text"], expected.text, "{country}");
            assert_eq!(state["disclosure"]["locale"], locale.as_str());
            assert_eq!(state["disclosure"]["version"], expected.version);
        }
    }
}

/// Spec §7.6, **Expiry ends every public operation of the link**. No worker runs here.
#[tokio::test]
async fn an_expired_offer_shows_no_content_until_it_is_dispatched_again() {
    let world = World::new().await;
    let applied = world.apply().await;
    let offer = world.sent(&applied, 0).await;
    let token = link_of(&offer, 1).token(&OfferLinkKey::new(LINK_KEY));
    world
        .app
        .clock
        .advance(std::time::Duration::from_secs(31 * 24 * 3600));

    let response = world.read_offer(&token).await;
    let state = assert_status(&response, 200);
    let mut members: Vec<&String> = state.as_object().unwrap().keys().collect();
    members.sort();
    assert_eq!(
        members,
        [
            "expired",
            "expires_at",
            "language",
            "notice",
            "organization_name"
        ]
    );
    for canary in ["Backend Engineer", "12000000", "120,000", "sha256"] {
        assert!(
            !response.text.contains(canary),
            "{canary}: {}",
            response.text
        );
    }
    assert!(world.audit("offer.viewed").await.is_empty());

    // The year's sessions have expired: the core resends, as the route would.
    for share in [false, true] {
        let keys = testing::digest_keys();
        let mut tx = testing::tenant_tx(&world.app.pool, world.org).await;
        let mut ctx = world.context(&keys, CreatedBy::User(world.recruiter.id));
        ctx.now = ats_core::ai::Clock::now(world.app.clock.as_ref());
        let id = link_of(&offer, 1).offer_id;
        let version = if share {
            offers::share(&mut tx, &ctx, id, world.recruiter.id, None)
                .await
                .expect("share")
                .link_version
        } else {
            offers::resend(&mut tx, &ctx, id, None, &emails(&world.app.pool).await)
                .await
                .expect("resend");
            2
        };
        tx.commit().await.unwrap();
        let revived = link_of(&offer, version).token(&OfferLinkKey::new(LINK_KEY));
        let state = assert_status(&world.read_offer(&revived).await, 200);
        assert_eq!(state["expired"], false, "{state}");
    }
}

/// Spec §7.6: a share that names a contact answers for an anonymized candidate as every share
/// does, before it says that no contact can carry an offer.
#[tokio::test]
async fn a_share_to_a_contact_of_an_anonymized_candidate_is_gone() {
    let mail = Mail::new().await;
    let world = &mail.world;
    let applied = world.apply().await;
    let approved = world.approved(&applied, 0).await;
    let recruiter = &world.recruiter.token;
    assert_status(&world.dispatch(recruiter, &approved, "send").await, 200);
    let candidate = applied.candidate.parse().expect("a candidate ID");
    let now = ats_core::ai::Clock::now(world.app.clock.as_ref());
    testing::anonymize_candidate(
        &world.app.pool,
        ats_core::ids::CandidateId::from_uuid(candidate),
        now,
    )
    .await;

    let before = world.dispatch_state().await;
    let phone = json!({ "contact": "phone" });
    assert_problem(
        &world.op(recruiter, &approved, "share", Some(phone)).await,
        410,
        "candidate-anonymized",
    );
    assert_eq!(world.dispatch_state().await, before);
}

/// Spec §9 S2, criterion 2: unknown, tampered, older, withdrawn, corrected, and anonymized
/// links are told apart by nothing.
#[tokio::test]
async fn every_refused_link_gets_the_same_body() {
    let mut world = World::new().await;
    let key = OfferLinkKey::new(LINK_KEY);
    let mut refused = vec!["nonsense".to_owned()];
    let unknown = OfferLink {
        offer_id: JobOfferId::new(),
        link_version: 1,
    };
    refused.push(unknown.token(&key));

    let applied = world.apply().await;
    let offer = world.sent(&applied, 0).await;
    let token = link_of(&offer, 1).token(&key);
    let mut tampered = token.clone().into_bytes();
    tampered[30] = if tampered[30] == b'A' { b'B' } else { b'A' };
    refused.push(String::from_utf8(tampered).unwrap());
    refused.push(link_of(&offer, 1).token(&OfferLinkKey::new([7; 32])));
    // Older than the current version.
    world.share_token(&offer).await;
    refused.push(token);

    let other = world.apply().await;
    let withdrawn = world.sent(&other, 1).await;
    assert_status(
        &world
            .op(&world.recruiter.token, &withdrawn, "withdraw", None)
            .await,
        200,
    );
    refused.push(link_of(&withdrawn, 1).token(&key));

    let third = world.apply().await;
    let corrected = world.sent(&third, 2).await;
    // The digest guards alone, without the version the correction raises.
    testing::system_execute(
        &world.app.pool,
        &format!(
            "UPDATE candidates SET email = 'moved@example.com' WHERE id = '{}'",
            third.candidate
        ),
    )
    .await;
    refused.push(link_of(&corrected, 1).token(&key));

    // The other openings are held by now, so the anonymized candidate applies to a new job.
    world.job = world.open_job(1).await;
    let gone = world.apply().await;
    let anonymized = world.sent(&gone, 0).await;
    testing::anonymize_candidate(
        &world.app.pool,
        ats_core::ids::CandidateId::from_uuid(gone.candidate.parse().unwrap()),
        common::start_time(),
    )
    .await;
    refused.push(link_of(&anonymized, 1).token(&key));

    let mut bodies = Vec::new();
    for token in &refused {
        let response = world.read_offer(token).await;
        let mut body = assert_problem(&response, 400, "invalid-token");
        body.as_object_mut().unwrap().remove("trace_id");
        bodies.push(body);
    }
    assert!(
        bodies.windows(2).all(|pair| pair[0] == pair[1]),
        "{bodies:?}"
    );
}

/// A link reads the offer of its own organization and nothing of another's.
#[tokio::test]
async fn a_link_reads_only_its_own_organization() {
    let first = World::new().await;
    let second = World::organization(first.app.clone(), "neighbor").await;
    let mut links = Vec::new();
    for world in [&first, &second] {
        let applied = world.apply().await;
        let offer = world.sent(&applied, 0).await;
        links.push(link_of(&offer, 1).token(&OfferLinkKey::new(LINK_KEY)));
    }

    for (token, own, other) in [(&links[0], &first, &second), (&links[1], &second, &first)] {
        let response = first.read_offer(token).await;
        let state = assert_status(&response, 200);
        let portal = |slug: &str| format!("{}/privacy/{slug}", common::ORIGIN);
        let slug = |world: &World| {
            if world.org == first.org {
                "offers"
            } else {
                "neighbor"
            }
        };
        assert_eq!(
            state["notice"]["privacy_portal_url"],
            portal(slug(own)),
            "{state}"
        );
        assert!(!response.text.contains(&portal(slug(other))));
        let views = own.audit("offer.viewed").await;
        let of_own = views
            .iter()
            .filter(|row| row.contains(&own.org.to_string()));
        assert_eq!(of_own.count(), 1, "{views:?}");
    }
}

/// Spec §7.6: the expiry is checked under the locks, not when the request arrived.
#[tokio::test]
async fn a_read_that_waits_past_the_expiry_shows_no_content() {
    let world = World::new().await;
    let applied = world.apply().await;
    let offer = world.sent(&applied, 0).await;
    let link = link_of(&offer, 1);
    let token = link.token(&OfferLinkKey::new(LINK_KEY));
    let mut blocker = world.app.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(world.org.as_uuid().to_string())
        .execute(&mut *blocker)
        .await
        .unwrap();
    let locked = sqlx::query("SELECT 1 FROM job_offers WHERE id = $1 FOR UPDATE")
        .bind(link.offer_id.as_uuid())
        .execute(&mut *blocker)
        .await
        .unwrap();
    assert_eq!(locked.rows_affected(), 1);
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *blocker)
        .await
        .unwrap();

    let release = async {
        let waiting = "SELECT EXISTS (SELECT 1 FROM pg_stat_activity \
                       WHERE $1 = ANY(pg_blocking_pids(pid)))";
        while !sqlx::query_scalar::<_, bool>(waiting)
            .bind(pid)
            .fetch_one(&world.app.pool)
            .await
            .unwrap()
        {
            tokio::task::yield_now().await;
        }
        world
            .app
            .clock
            .advance(std::time::Duration::from_secs(31 * 24 * 3600));
        blocker.commit().await.unwrap();
    };
    let (response, ()) = tokio::join!(world.read_offer(&token), release);

    let state = assert_status(&response, 200);
    assert_eq!(state["expired"], true, "{state}");
    assert_eq!(state["letter"], Value::Null, "{state}");
    assert!(world.audit("offer.viewed").await.is_empty());
}

/// Spec §7.7: an accept reads the clock after its last lock, here the job's.
#[tokio::test]
async fn an_accept_that_waits_past_the_expiry_changes_nothing() {
    let world = World::new().await;
    let applied = world.apply().await;
    let (offer, token, state) = world.open_offer(&applied, 0).await;
    let before = testing::snapshot(&world.app.pool, "applications").await;
    let mut blocker = world.app.pool.begin().await.unwrap();
    sqlx::query("SELECT set_config('talvoro.organization_id', $1, true)")
        .bind(world.org.as_uuid().to_string())
        .execute(&mut *blocker)
        .await
        .unwrap();
    let locked = sqlx::query(
        "SELECT 1 FROM jobs WHERE id = (SELECT job_id FROM job_offers WHERE id = $1) FOR UPDATE",
    )
    .bind(link_of(&offer, 1).offer_id.as_uuid())
    .execute(&mut *blocker)
    .await
    .unwrap();
    assert_eq!(locked.rows_affected(), 1);
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *blocker)
        .await
        .unwrap();

    let release = async {
        let waiting = "SELECT EXISTS (SELECT 1 FROM pg_stat_activity \
                       WHERE $1 = ANY(pg_blocking_pids(pid)))";
        while !sqlx::query_scalar::<_, bool>(waiting)
            .bind(pid)
            .fetch_one(&world.app.pool)
            .await
            .unwrap()
        {
            tokio::task::yield_now().await;
        }
        world
            .app
            .clock
            .advance(std::time::Duration::from_secs(31 * 24 * 3600));
        blocker.commit().await.unwrap();
    };
    let body = signature(&state);
    let (response, ()) = tokio::join!(world.answer(&token, "accept", &body), release);

    assert_problem(&response, 409, "offer-expired");
    assert_eq!(
        world.column(&offer, "status").await.unwrap(),
        "sent_to_candidate"
    );
    assert_eq!(
        testing::snapshot(&world.app.pool, "applications").await,
        before
    );
    assert!(world.audit("offer.accepted").await.is_empty());
}

#[tokio::test]
async fn reads_of_one_offer_stop_at_the_hourly_limit() {
    let world = World::new().await;
    let applied = world.apply().await;
    let offer = world.sent(&applied, 0).await;
    let token = link_of(&offer, 1).token(&OfferLinkKey::new(LINK_KEY));
    let link = link_of(&offer, 1);
    let now = ats_core::ai::Clock::now(world.app.clock.as_ref());
    for _ in 0..offers::access::OFFER_LIMIT {
        let taken = offers::access::take_offer(&world.app.pool, link, now).await;
        assert!(taken.unwrap().is_ok());
    }
    let response = world.read_offer(&token).await;
    assert_status(&response, 429);
    assert!(response.headers.contains_key("retry-after"));

    // The holder of an ended link used up that link's window, not the next one's.
    let shared = world.share_token(&offer).await;
    assert_status(&world.read_offer(&shared).await, 200);
}

#[tokio::test]
async fn reads_from_one_address_stop_at_the_minute_limit() {
    let world = World::new().await;
    let applied = world.apply().await;
    let offer = world.sent(&applied, 0).await;
    let token = link_of(&offer, 1).token(&OfferLinkKey::new(LINK_KEY));
    let ip = common::PEER.parse().unwrap();
    let now = ats_core::ai::Clock::now(world.app.clock.as_ref());
    for _ in 1..offers::access::IP_LIMIT {
        let taken = offers::access::take_ip(&world.app.pool, ip, now).await;
        assert!(taken.unwrap().is_ok());
    }
    assert_status(&world.read_offer(&token).await, 200);
    let response = world.read_offer(&token).await;
    assert_status(&response, 429);
    assert!(response.headers.contains_key("retry-after"));
}

/// ADR 0015 A3: the MAC is checked before the database is asked anything.
#[tokio::test]
async fn a_forged_token_writes_no_counter() {
    let world = World::new().await;
    let link = OfferLink {
        offer_id: JobOfferId::new(),
        link_version: 1,
    };
    let forged = link.token(&OfferLinkKey::new([7; 32]));
    let before = testing::snapshot(&world.app.pool, "password_reset_windows").await;
    assert_problem(&world.read_offer(&forged).await, 400, "invalid-token");
    for (operation, body) in [
        (
            "accept",
            json!({
                "signature_name": "Ada Lovelace",
                "letter_sha256": "00",
                "disclosure_version": 1,
                "disclosure_sha256": "00",
                "agree_to_electronic_signature": true,
            }),
        ),
        ("decline", refusal()),
    ] {
        let response = world.answer(&forged, operation, &body).await;
        assert_problem(&response, 400, "invalid-token");
    }
    let after = testing::snapshot(&world.app.pool, "password_reset_windows").await;
    assert_eq!(after, before);
}

/// Spec §7.6: for a candidate without an email the link is bound to every other key.
#[tokio::test]
async fn any_key_change_ends_the_shared_link_of_a_candidate_without_an_email() {
    let world = World::new().await;
    let applied = world
        .apply_with(json!({
            "phone": "+15125550100",
            "linkedin_url": "https://www.linkedin.com/in/binding",
        }))
        .await;
    let offer = world.sent(&applied, 0).await;
    for change in [
        json!({ "phone": "+15125550199" }),
        json!({ "linkedin_url": null }),
        json!({ "email": "added@example.com" }),
    ] {
        let token = world.share_token(&offer).await;
        assert_status(&world.read_offer(&token).await, 200);
        let owner = &world.owner.token;
        world.change_contact(owner, &applied, change.clone()).await;
        let response = world.read_offer(&token).await;
        assert_problem(&response, 400, "invalid-token");
    }

    let other = world.apply().await;
    let offer = world.sent(&other, 1).await;
    let token = world.share_token(&offer).await;
    let phone = json!({ "phone": "+15125550177" });
    world
        .change_contact(&world.owner.token, &other, phone)
        .await;
    assert_status(&world.read_offer(&token).await, 200);
}

#[tokio::test]
async fn a_withdrawn_offer_that_was_sent_stays_in_the_export() {
    let world = World::new().await;
    let applied = world.apply().await;
    let offer = world.sent(&applied, 0).await;
    let letter = serde_json::to_string(&offer["rendered_letter"]).unwrap();
    let digest = "SELECT encode(letter_sha256, 'hex') FROM job_offers";
    let sent_digest = world.scalar(digest).await;
    assert_status(
        &world
            .op(&world.recruiter.token, &offer, "withdraw", None)
            .await,
        200,
    );
    for export in world.exports(&applied.candidate, true).await {
        assert_eq!(export.json()["offers"].as_array().unwrap().len(), 1);
        assert!(export.text.contains(&letter), "{}", export.text);
        assert!(export.text.contains("12000000"), "{}", export.text);
    }
    assert_eq!(world.scalar(digest).await, sent_digest);
}

/// A resend to a corrected address does not move the offer's provenance to it.
#[tokio::test]
async fn an_offer_resent_to_another_address_stays_with_the_first_one() {
    let world = World::new().await;
    let applied = world.apply().await;
    let offer = world.sent(&applied, 0).await;
    let owner = &world.owner.token;
    let other = json!({ "email": "b@example.com" });
    world.change_contact(owner, &applied, other).await;
    let recruiter = &world.recruiter.token;
    assert_status(&world.dispatch(recruiter, &offer, "resend").await, 200);

    for (email, listed, status) in [
        ("b@example.com", 0, "partial"),
        ("c0@example.com", 1, "complete"),
    ] {
        let body = json!({ "email": email });
        world.change_contact(owner, &applied, body).await;
        // The clock is fixed, so this round's requests are told apart by clearing the others.
        world
            .scalar(
                "WITH cleared AS (UPDATE privacy_requests SET completeness = NULL RETURNING 1)
                 SELECT count(*)::text FROM cleared",
            )
            .await;
        for export in world.exports(&applied.candidate, true).await {
            let body = export.json();
            assert_eq!(body["offers"].as_array().unwrap().len(), listed, "{body}");
            assert_eq!(body["offers_status"], status, "{body}");
        }
    }
}

// The candidate's answer (spec §7.7).

/// The body that signs what `state` shows.
fn signature(state: &Value) -> Value {
    json!({
        "signature_name": "  Ada Lovelace ",
        "letter_sha256": state["letter"]["sha256"],
        "disclosure_version": state["disclosure"]["version"],
        "disclosure_sha256": state["disclosure"]["sha256"],
        "agree_to_electronic_signature": true,
    })
}

fn refusal() -> Value {
    json!({ "reason": "compensation", "note": "note-canary" })
}

impl World {
    async fn answer(&self, token: &str, operation: &str, body: &Value) -> TestResponse {
        let uri = format!("/v1/offers/current/{operation}");
        let mut request = common::session_request("POST", &uri, None, Some(body));
        request.headers_mut().insert(
            "authorization",
            axum::http::HeaderValue::from_str(&format!("Offer {token}")).unwrap(),
        );
        request
            .headers_mut()
            .insert("user-agent", "agent-canary".parse().unwrap());
        common::send(&self.app.router, request).await
    }

    async fn state(&self, token: &str) -> Value {
        assert_status(&self.read_offer(token).await, 200)
    }

    /// A sent offer on `opening`, with its emailed link and what the page shows.
    async fn open_offer(&self, applied: &Applied, opening: usize) -> (Value, String, Value) {
        let offer = self.sent(applied, opening).await;
        let token = link_of(&offer, 1).token(&OfferLinkKey::new(LINK_KEY));
        let state = self.state(&token).await;
        (offer, token, state)
    }

    /// Past the read window, no answer may tell that the offer was answered.
    async fn assert_answers_refused_as_the_read(&self, token: &str, state: &Value) {
        // The request's own path and trace aside, the body is the read's.
        let refusal_of = |response: &TestResponse| {
            let mut problem = assert_problem(response, 400, "invalid-token");
            let fields = problem.as_object_mut().unwrap();
            fields.remove("instance");
            fields.remove("trace_id");
            problem
        };
        let read = refusal_of(&self.read_offer(token).await);
        let mut other = signature(state);
        other["signature_name"] = json!("Someone Else");
        for (operation, body) in [
            ("accept", signature(state)),
            ("accept", other),
            ("decline", refusal()),
        ] {
            let response = self.answer(token, operation, &body).await;
            assert_eq!(refusal_of(&response), read, "{operation}");
        }
    }

    /// Everything an answer writes.
    async fn answer_state(&self) -> Vec<String> {
        let mut rows = self.dispatch_state().await;
        for table in [
            "applications",
            "job_openings",
            "jobs",
            "stage_transitions",
            "stage_automation_runs",
        ] {
            rows.extend(testing::snapshot(&self.app.pool, table).await);
        }
        // A read of the link may add its one view; an answer writes none.
        rows.retain(|row| !row.contains("\"offer.viewed\""));
        rows
    }

    /// Runs the erasures that waited for the unit's legal hold.
    async fn sweep_after_the_hold(&self) {
        self.app
            .clock
            .advance(std::time::Duration::from_secs(366 * 24 * 3600));
        let erasure =
            ats_core::privacy::erasure::Erasure::new(self.app.pool.clone(), testing::digest_keys());
        let swept = ats_core::privacy::sweep::sweep_organization(
            &erasure,
            self.org,
            ats_core::ai::Clock::now(self.app.clock.as_ref()),
        )
        .await
        .expect("sweep");
        assert!(swept.scheduled_erasures > 0);
    }

    async fn column(&self, offer: &Value, column: &str) -> Option<String> {
        let id = text(&offer["id"]);
        self.scalar(&format!(
            "SELECT ({column})::text FROM job_offers WHERE id = '{id}'"
        ))
        .await
    }

    async fn opening_status(&self, offer: &Value) -> Option<String> {
        let id = text(&offer["job_opening_id"]);
        self.scalar(&format!(
            "SELECT status FROM job_openings WHERE id = '{id}'"
        ))
        .await
    }

    async fn email_rows(&self, offer: &Value, kind: &str) -> Vec<String> {
        let id = text(&offer["id"]);
        let rows = self
            .scalar(&format!(
                "SELECT string_agg(status || ':' || COALESCE(skip_reason, ''), ',')
                 FROM offer_emails WHERE offer_id = '{id}' AND kind = '{kind}'"
            ))
            .await;
        rows.map(|rows| rows.split(',').map(str::to_owned).collect())
            .unwrap_or_default()
    }
}

#[tokio::test]
async fn an_accept_signs_fills_hires_and_tells_everyone_once() {
    let mail = Mail::new().await;
    let world = &mail.world;
    let applied = world.apply().await;
    let (offer, token, state) = world.open_offer(&applied, 0).await;
    let before = world.application(&applied).await;

    let response = world.answer(&token, "accept", &signature(&state)).await;
    let accepted = assert_status(&response, 200);
    assert_eq!(response.headers["cache-control"], "no-store");
    assert_eq!(accepted["status"], "accepted");
    assert_eq!(accepted["answer"]["status"], "accepted");
    assert_eq!(accepted["answer"]["signature_name"], "Ada Lovelace");
    assert_eq!(accepted["terms"], state["terms"]);
    assert_eq!(accepted["disclosure"], state["disclosure"]);

    assert_eq!(world.opening_status(&offer).await.unwrap(), "filled");
    let hired = world.application(&applied).await;
    assert_eq!(hired["stage_id"], world.stage("hired").await);
    assert_eq!(
        hired["revision"].as_i64(),
        before["revision"].as_i64().map(|revision| revision + 1)
    );
    let actor = world
        .scalar("SELECT moved_by::text FROM stage_transitions WHERE from_stage_id IS NOT NULL")
        .await
        .unwrap();
    assert!(actor.contains("candidate"), "{actor}");
    assert!(actor.contains(&applied.candidate), "{actor}");

    let digest = world.column(&offer, "letter_sha256").await;
    assert_eq!(world.column(&offer, "signed_letter_sha256").await, digest);
    for (column, expected) in [
        ("answer_proof", "email_link"),
        ("signed_disclosure_pack", "us"),
        ("signed_disclosure_locale", "en-US"),
        ("signature_user_agent", "agent-canary"),
    ] {
        assert_eq!(
            world.column(&offer, column).await.unwrap(),
            expected,
            "{column}"
        );
    }
    assert!(world.column(&offer, "signature_ip").await.is_some());
    assert_eq!(
        world.column(&offer, "answered_email_sha256").await,
        world.column(&offer, "recipient_email_sha256").await
    );
    assert_eq!(
        world.email_rows(&offer, "offer_accepted_receipt").await,
        ["pending:"]
    );
    assert_eq!(
        world.email_rows(&offer, "offer_answered").await,
        ["pending:", "pending:"]
    );
    assert_eq!(world.audit("offer.accepted").await.len(), 1);
    let read = world.get(&offer).await;
    assert_eq!(read["answer"]["signature_name"], "Ada Lovelace");
    assert_eq!(read["answer"]["signed_at"], read["answer"]["answered_at"]);

    // The identical retry writes nothing; anything else conflicts.
    let written = world.answer_state().await;
    let again = assert_status(
        &world.answer(&token, "accept", &signature(&state)).await,
        200,
    );
    assert_eq!(again["answer"], accepted["answer"]);
    let mut other = signature(&state);
    other["signature_name"] = json!("Someone Else");
    for (operation, body) in [("accept", other), ("decline", refusal())] {
        let response = world.answer(&token, operation, &body).await;
        assert_problem(&response, 409, "offer-state-conflict");
    }
    assert_eq!(world.answer_state().await, written);
    assert_eq!(world.state(&token).await["status"], "accepted");

    // The receipt is a short confirmation whose link opens the signed copy.
    let receipt = world.email(&offer, "offer_accepted_receipt").await;
    assert_eq!(
        world.deliver_with(mail.sender.clone(), &receipt).await,
        Outcome::Sent
    );
    let sent = mail.sender.sent();
    let message = &sent.last().unwrap().email;
    for absent in [
        state["letter"]["text"].as_str().unwrap(),
        state["disclosure"]["text"].as_str().unwrap(),
        "120,000",
        "Ada Lovelace",
    ] {
        assert!(
            !message.text_body().contains(absent),
            "{}",
            message.text_body()
        );
    }
    let copy = world.state(link_token(message.text_body())).await;
    assert_eq!(copy["status"], "accepted");
    assert_eq!(copy["letter"], state["letter"]);

    // Past 30 days the copy is gone.
    world
        .app
        .clock
        .advance(std::time::Duration::from_secs(30 * 24 * 3600 + 1));
    world
        .assert_answers_refused_as_the_read(&token, &state)
        .await;
}

#[tokio::test]
async fn two_identical_accepts_at_once_both_answer_with_one_set_of_rows() {
    let world = World::new().await;
    let applied = world.apply().await;
    let (offer, token, state) = world.open_offer(&applied, 0).await;
    let body = signature(&state);
    let (first, second) = tokio::join!(
        world.answer(&token, "accept", &body),
        world.answer(&token, "accept", &body)
    );
    assert_status(&first, 200);
    assert_status(&second, 200);
    assert_eq!(world.audit("offer.accepted").await.len(), 1);
    assert_eq!(
        world
            .email_rows(&offer, "offer_accepted_receipt")
            .await
            .len(),
        1
    );
}

#[tokio::test]
async fn an_answer_that_may_not_be_given_changes_nothing() {
    let world = World::new().await;
    let applied = world.apply().await;
    let (_, token, state) = world.open_offer(&applied, 0).await;
    let before = world.answer_state().await;

    for (field, value) in [
        ("signature_name", json!(" A ")),
        ("signature_name", json!("a".repeat(201))),
        ("signature_name", json!("Ada\u{0}Lovelace")),
        ("letter_sha256", json!("00")),
        ("disclosure_version", json!(2)),
        ("disclosure_sha256", json!("00")),
        ("agree_to_electronic_signature", json!(false)),
    ] {
        let mut body = signature(&state);
        body[field] = value;
        let response = world.answer(&token, "accept", &body).await;
        assert_problem(&response, 422, "validation-failed");
    }
    let long = json!({ "reason": "other", "note": "n".repeat(1_001) });
    assert_status(&world.answer(&token, "decline", &long).await, 422);
    let nul = json!({ "reason": "other", "note": "a\u{0}b" });
    assert_status(&world.answer(&token, "decline", &nul).await, 422);

    // Expiry is checked on the request: no worker or sweep runs.
    world
        .app
        .clock
        .advance(std::time::Duration::from_secs(8 * 24 * 3600));
    for (operation, body) in [("accept", signature(&state)), ("decline", refusal())] {
        let response = world.answer(&token, operation, &body).await;
        assert_problem(&response, 409, "offer-expired");
    }
    assert_eq!(world.answer_state().await, before);

    let forged = world.answer("forged", "accept", &signature(&state)).await;
    assert_problem(&forged, 400, "invalid-token");
    for operation in ["proof", "proof/request", "proof/verify"] {
        let response = world.answer(&token, operation, &json!({})).await;
        assert_eq!(response.status.as_u16(), 404, "{operation}");
    }
}

#[tokio::test]
async fn a_withdrawn_offer_conflicts_and_a_corrected_contact_ends_the_link() {
    let world = World::new().await;
    let applied = world.apply().await;
    let (offer, token, state) = world.open_offer(&applied, 0).await;
    let recruiter = &world.recruiter.token;
    assert_status(&world.op(recruiter, &offer, "withdraw", None).await, 200);
    let before = world.answer_state().await;
    for (operation, body) in [("accept", signature(&state)), ("decline", refusal())] {
        let response = world.answer(&token, operation, &body).await;
        assert_problem(&response, 409, "offer-state-conflict");
    }
    assert_eq!(world.answer_state().await, before);

    // After an accept, a correction of the address ends the signed copy too.
    let other = world.apply().await;
    let (_, token, state) = world.open_offer(&other, 1).await;
    assert_status(
        &world.answer(&token, "accept", &signature(&state)).await,
        200,
    );
    let body = json!({ "email": "corrected@example.com" });
    world.change_contact(&world.owner.token, &other, body).await;
    let unknown = world.read_offer("forged").await;
    let read = world.read_offer(&token).await;
    let retry = world.answer(&token, "accept", &signature(&state)).await;
    for response in [read, retry] {
        assert_eq!(response.status, unknown.status);
        assert_eq!(response.json()["type"], unknown.json()["type"]);
        assert_eq!(response.json()["detail"], unknown.json()["detail"]);
    }
}

#[tokio::test]
async fn a_decline_records_the_reason_and_moves_nothing() {
    let mail = Mail::new().await;
    let world = &mail.world;
    let applied = world.apply().await;
    let (offer, token, state) = world.open_offer(&applied, 0).await;
    let before = world.application(&applied).await;

    let declined = assert_status(&world.answer(&token, "decline", &refusal()).await, 200);
    assert_eq!(declined["status"], "declined");
    assert_eq!(declined["answer"]["signature_name"], Value::Null);
    assert_eq!(world.application(&applied).await, before);
    assert_eq!(world.opening_status(&offer).await.unwrap(), "open");
    assert_eq!(
        world.column(&offer, "decline_reason").await.unwrap(),
        "compensation"
    );
    assert_eq!(
        world.column(&offer, "answer_proof").await.unwrap(),
        "email_link"
    );
    assert!(
        world
            .email_rows(&offer, "offer_accepted_receipt")
            .await
            .is_empty()
    );
    assert_eq!(world.audit("offer.declined").await.len(), 1);
    assert!(!world.audit("offer.declined").await[0].contains("note-canary"));
    let again = world.answer(&token, "decline", &refusal()).await;
    assert_problem(&again, 409, "offer-state-conflict");

    let told = world.email(&offer, "offer_answered").await;
    assert_eq!(
        world.deliver_with(mail.sender.clone(), &told).await,
        Outcome::Sent
    );
    let sent = mail.sender.sent();
    let text_body = sent.last().unwrap().email.text_body().to_owned();
    assert!(text_body.contains("compensation"), "{text_body}");
    assert!(!text_body.contains("note-canary"), "{text_body}");

    for export in world.exports(&applied.candidate, true).await {
        assert!(export.text.contains("note-canary"), "{}", export.text);
    }

    world
        .app
        .clock
        .advance(std::time::Duration::from_secs(30 * 24 * 3600 + 1));
    world
        .assert_answers_refused_as_the_read(&token, &state)
        .await;
}

/// Each step of the accept is made to fail in the database; nothing of the accept stays.
#[tokio::test]
async fn an_accept_that_fails_at_any_step_leaves_nothing() {
    let world = World::new().await;
    let applied = world.apply().await;
    let (_, token, state) = world.open_offer(&applied, 0).await;
    let before = world.answer_state().await;
    testing::system_execute(
        &world.app.pool,
        "CREATE FUNCTION refuse_step() RETURNS trigger LANGUAGE plpgsql AS
         'BEGIN RAISE EXCEPTION ''injected''; END'",
    )
    .await;
    for (event, table, condition) in [
        ("UPDATE", "job_offers", "true"),
        ("UPDATE", "job_openings", "true"),
        ("INSERT", "stage_transitions", "true"),
        (
            "INSERT",
            "offer_emails",
            "NEW.kind = 'offer_accepted_receipt'",
        ),
        ("INSERT", "offer_emails", "NEW.kind = 'offer_answered'"),
        ("INSERT", "audit_logs", "NEW.action = 'offer.accepted'"),
    ] {
        testing::system_execute(
            &world.app.pool,
            &format!(
                "CREATE TRIGGER injected BEFORE {event} ON {table} FOR EACH ROW
                 WHEN ({condition}) EXECUTE FUNCTION refuse_step()"
            ),
        )
        .await;
        let response = world.answer(&token, "accept", &signature(&state)).await;
        assert!(
            response.status.is_server_error(),
            "{table}: {}",
            response.text
        );
        testing::system_execute(
            &world.app.pool,
            &format!("DROP TRIGGER injected ON {table}"),
        )
        .await;
        assert_eq!(world.answer_state().await, before, "{table}");
    }
    assert_status(
        &world.answer(&token, "accept", &signature(&state)).await,
        200,
    );
}

#[tokio::test]
async fn an_accept_of_a_hired_application_only_makes_a_prepared_move_stale() {
    let world = World::new().await;
    let applied = world.apply().await;
    let (offer, token, state) = world.open_offer(&applied, 0).await;
    assert_status(&world.move_to(&applied, "hired").await, 200);
    let read = world.application(&applied).await;
    let (review_uri, selection) = world.spam_selection(&[&applied]).await;
    let to_rejected = json!({
        "from_stage_id": read["stage_id"],
        "to_stage_id": world.stage("rejected").await,
        "expected_revision": read["revision"],
    });
    let uri = format!(
        "{}/applications/{}/move-stage",
        world.base(),
        applied.application
    );
    let live = world
        .call(&world.owner.token, "POST", &uri, Some(to_rejected.clone()))
        .await;
    assert_problem(&live, 409, "offer-live");

    assert_status(
        &world.answer(&token, "accept", &signature(&state)).await,
        200,
    );
    let before = world.review_state().await;
    let response = world
        .call(&world.owner.token, "POST", &review_uri, Some(selection))
        .await;
    let body = assert_problem(&response, 409, "stage-conflict");
    assert_eq!(
        body["items"],
        json!([{"application_id": applied.application,
        "current_stage_id": read["stage_id"], "revision": read["revision"].as_i64().unwrap() + 1}])
    );
    assert_eq!(world.review_state().await, before);
    let stale = world
        .call(&world.owner.token, "POST", &uri, Some(to_rejected))
        .await;
    let problem = assert_problem(&stale, 409, "stage-conflict");
    let revision = read["revision"].as_i64().unwrap() + 1;
    assert!(
        problem
            .to_string()
            .contains(&format!("\"revision\":{revision}")),
        "{problem}"
    );
    assert_eq!(
        world.application(&applied).await["stage_id"],
        read["stage_id"]
    );
    assert_eq!(world.column(&offer, "status").await.unwrap(), "accepted");

    // The last open opening fills the job.
    for (index, expected) in [(1, "open"), (2, "filled")] {
        let applied = world.apply().await;
        let (_, token, state) = world.open_offer(&applied, index).await;
        assert_status(
            &world.answer(&token, "accept", &signature(&state)).await,
            200,
        );
        let job = world.scalar("SELECT status FROM jobs").await;
        assert_eq!(job.as_deref(), Some(expected));
    }
}

#[tokio::test]
async fn an_accept_refuses_a_rejected_application() {
    let world = World::new().await;
    let applied = world.apply().await;
    let (_, token, state) = world.open_offer(&applied, 0).await;
    // The move guard forbids this; the accept does not rely on it.
    let rejected = world.stage("rejected").await;
    testing::system_execute(
        &world.app.pool,
        &format!(
            "UPDATE applications SET current_stage_id = '{rejected}' WHERE id = '{}'",
            applied.application
        ),
    )
    .await;
    let before = world.answer_state().await;
    let response = world.answer(&token, "accept", &signature(&state)).await;
    assert_problem(&response, 409, "offer-state-conflict");
    assert_eq!(world.answer_state().await, before);
}

#[tokio::test]
async fn of_an_accept_and_a_withdrawal_exactly_one_commits() {
    let world = World::new().await;
    for opening in 0..3 {
        let applied = world.apply().await;
        let (offer, token, state) = world.open_offer(&applied, opening).await;
        let body = signature(&state);
        let (accept, withdraw) = tokio::join!(
            world.answer(&token, "accept", &body),
            world.op(&world.recruiter.token, &offer, "withdraw", None)
        );
        let status = world.column(&offer, "status").await.unwrap();
        match status.as_str() {
            "accepted" => {
                assert_status(&accept, 200);
                assert_eq!(withdraw.status.as_u16(), 409, "{}", withdraw.text);
            }
            "withdrawn" => {
                assert_status(&withdraw, 200);
                assert_problem(&accept, 409, "offer-state-conflict");
            }
            other => panic!("{other}"),
        }
    }
}

/// The offer was signed through a link a user handed over: nothing about it reaches the mailbox.
#[tokio::test]
async fn a_shared_link_signs_on_a_staff_statement_and_mails_the_candidate_nothing() {
    let world = World::new().await;
    let hired = world.stage("hired").await;
    let uri = format!("{}/stages/{hired}", world.job_uri());
    let automations = json!({ "entry_automations": [
        { "type": "send_candidate_email", "subject": "Welcome", "body": "Welcome." },
        { "type": "notify_users", "user_ids": [world.owner.id] },
    ] });
    assert_status(
        &world
            .call(&world.owner.token, "PATCH", &uri, Some(automations))
            .await,
        200,
    );
    let applied = world.apply().await;
    let offer = world.sent(&applied, 0).await;
    let token = world.share_token(&offer).await;
    let state = world.state(&token).await;
    let accepted = assert_status(
        &world.answer(&token, "accept", &signature(&state)).await,
        200,
    );
    assert_eq!(accepted["notified_by_email"], false);

    assert_eq!(
        world.column(&offer, "answer_proof").await.unwrap(),
        "staff_statement"
    );
    let grant = world.column(&offer, "share_grant_id").await.unwrap();
    assert_eq!(
        world.column(&offer, "answered_email_sha256").await.unwrap(),
        format!("shared:{grant}")
    );
    assert_eq!(
        world.email_rows(&offer, "offer_accepted_receipt").await,
        ["skipped:shared_record"]
    );
    let runs = world
        .scalar(
            "SELECT string_agg((automation_json ->> 'type') || ':' || status || ':'
                 || COALESCE(outcome_code, ''), ',' ORDER BY automation_json ->> 'type')
             FROM stage_automation_runs",
        )
        .await;
    assert_eq!(
        runs.as_deref(),
        Some("notify_users:pending:,send_candidate_email:skipped:shared_record")
    );
    // The mailbox holder is not shown to be the signer.
    let exports = world.exports(&applied.candidate, true).await;
    let own = &exports[1].text;
    assert!(
        !own.contains("Ada Lovelace") && !own.contains("agent-canary"),
        "{own}"
    );
    assert!(own.contains("partial"), "{own}");
}

/// Spec §7.13: the answer follows the address it was made under.
#[tokio::test]
async fn the_export_lists_an_answer_only_to_the_address_that_made_it() {
    let world = World::new().await;
    let applied = world.apply().await;
    let offer = world.sent(&applied, 0).await;
    let email = world
        .scalar(&format!(
            "SELECT email FROM candidates WHERE id = '{}'",
            applied.candidate
        ))
        .await
        .unwrap();
    let change = |to: String| json!({ "email": to });
    let owner = &world.owner.token;
    world
        .change_contact(owner, &applied, change("b@example.com".into()))
        .await;
    let recruiter = &world.recruiter.token;
    assert_status(&world.dispatch(recruiter, &offer, "resend").await, 200);
    let version = world.column(&offer, "link_version").await.unwrap();
    let token = link_of(&offer, version.parse().unwrap()).token(&OfferLinkKey::new(LINK_KEY));
    let state = world.state(&token).await;
    assert_status(
        &world.answer(&token, "accept", &signature(&state)).await,
        200,
    );
    world.change_contact(owner, &applied, change(email)).await;
    for export in world.exports(&applied.candidate, true).await {
        let text = &export.text;
        assert!(text.contains("12000000"), "{text}");
        assert!(
            !text.contains("Ada Lovelace") && !text.contains("agent-canary"),
            "{text}"
        );
        assert!(text.contains("partial"), "{text}");
    }
    assert_eq!(
        world.get(&offer).await["answer"]["signature_name"],
        "Ada Lovelace"
    );
}

/// Spec §7.16: a plain share signs for a candidate with no email and any one other key.
#[tokio::test]
async fn a_candidate_without_an_email_signs_through_a_share() {
    let world = World::new().await;
    for (opening, key) in [
        json!({ "phone": "+15125550100" }),
        json!({ "tax_id": { "kind": "ssn", "value": "536-22-8765" } }),
        json!({ "linkedin_url": "https://www.linkedin.com/in/only-a-profile" }),
    ]
    .into_iter()
    .enumerate()
    {
        let applied = world.apply_with(key.clone()).await;
        let offer = world.sent(&applied, opening).await;
        let token = world.share_token(&offer).await;
        let state = world.state(&token).await;
        assert_eq!(state["notified_by_email"], false, "{key}");
        let response = world.answer(&token, "accept", &signature(&state)).await;
        assert_status(&response, 200);
        assert_eq!(
            world.column(&offer, "answer_proof").await.unwrap(),
            "staff_statement"
        );
        assert_eq!(
            world.email_rows(&offer, "offer_accepted_receipt").await,
            ["skipped:no_email"]
        );
    }
}

#[tokio::test]
async fn the_signed_copy_keeps_the_signed_disclosure_and_fails_closed() {
    let mail = Mail::new().await;
    let world = &mail.world;
    let applied = world.apply().await;
    let (offer, token, state) = world.open_offer(&applied, 0).await;
    assert_status(
        &world.answer(&token, "accept", &signature(&state)).await,
        200,
    );
    world
        .change_contact(&world.owner.token, &applied, json!({ "locale": "pt-BR" }))
        .await;
    // The released job may move to another country, with another pack.
    testing::system_execute(
        &world.app.pool,
        "UPDATE jobs SET location_country_code = 'BR', location_subdivision_code = 'BR-SP'",
    )
    .await;
    assert_eq!(world.state(&token).await["disclosure"], state["disclosure"]);
    let receipt = world.email(&offer, "offer_accepted_receipt").await;
    assert_eq!(
        world.deliver_with(mail.sender.clone(), &receipt).await,
        Outcome::Sent
    );
    let sent = mail.sender.sent();
    let link = link_token(sent.last().unwrap().email.text_body());
    assert_eq!(world.state(link).await["disclosure"], state["disclosure"]);
    testing::system_execute(
        &world.app.pool,
        "UPDATE offer_emails SET status = 'pending', completed_at = NULL, message_id = NULL
         WHERE kind = 'offer_accepted_receipt'",
    )
    .await;

    testing::system_execute(
        &world.app.pool,
        "UPDATE job_offers SET signed_disclosure_sha256 = decode(repeat('00', 32), 'hex')",
    )
    .await;
    assert_eq!(world.read_offer(&token).await.status.as_u16(), 500);
    assert_eq!(
        world.deliver_with(mail.sender.clone(), &receipt).await,
        Outcome::Failed
    );
}

#[tokio::test]
async fn erasure_clears_the_answer_and_its_evidence() {
    let world = World::new().await;
    let accepted = world.apply().await;
    let (signed, token, state) = world.open_offer(&accepted, 0).await;
    assert_status(
        &world.answer(&token, "accept", &signature(&state)).await,
        200,
    );
    let declined = world.apply().await;
    let (refused, other, _) = world.open_offer(&declined, 1).await;
    assert_status(&world.answer(&other, "decline", &refusal()).await, 200);
    for applied in [&accepted, &declined] {
        let uri = format!("{}/candidates/{}/erasure", world.base(), applied.candidate);
        let body = json!({ "confirm": true });
        let response = world
            .call(&world.owner.token, "POST", &uri, Some(body))
            .await;
        assert_status(&response, 200);
    }
    // The Country Pack's legal hold keeps the evidence until it ends.
    for column in ["signature_name", "signature_ip", "answered_email_sha256"] {
        assert!(world.column(&signed, column).await.is_some(), "{column}");
    }
    world.sweep_after_the_hold().await;
    for offer in [&signed, &refused] {
        for column in [
            "signature_name",
            "signature_ip",
            "signature_user_agent",
            "signed_letter_sha256",
            "signed_disclosure_locale",
            "answered_email_sha256",
            "decline_note",
        ] {
            assert_eq!(world.column(offer, column).await, None, "{column}");
        }
    }
    assert!(
        world
            .column(&signed, "signed_disclosure_sha256")
            .await
            .is_some()
    );
    assert!(world.column(&signed, "base_salary_cents").await.is_some());
    assert_eq!(world.column(&refused, "decline_reason").await, None);
    assert_problem(&world.read_offer(&token).await, 400, "invalid-token");
}

#[tokio::test]
async fn an_answer_in_one_organization_leaves_another_unchanged() {
    let world = World::new().await;
    let other = World::organization(world.app.clone(), "other").await;
    let applied = world.apply().await;
    let (_, token, state) = world.open_offer(&applied, 0).await;
    let theirs = other.apply().await;
    let (offer, _, _) = other.open_offer(&theirs, 0).await;
    let org = other.org.as_uuid();
    let rows = |world: &World| {
        let pool = world.app.pool.clone();
        async move {
            let mut rows = Vec::new();
            for table in ["job_offers", "offer_emails", "applications", "audit_logs"] {
                rows.extend(testing::snapshot(&pool, table).await);
            }
            rows.retain(|row| row.contains(&org.to_string()));
            rows
        }
    };
    let before = rows(&other).await;
    assert!(!before.is_empty());
    assert_status(
        &world.answer(&token, "accept", &signature(&state)).await,
        200,
    );
    assert_eq!(rows(&other).await, before);
    assert_eq!(
        other.column(&offer, "status").await.unwrap(),
        "sent_to_candidate"
    );
}

/// Spec §7.15, test (b): the two serialize on the application row.
#[tokio::test]
async fn of_an_accept_and_a_move_to_rejected_exactly_one_commits() {
    let world = World::new().await;
    for opening in 0..3 {
        let applied = world.apply().await;
        let (offer, token, state) = world.open_offer(&applied, opening).await;
        let body = signature(&state);
        // Prepared before either runs, as a staff page would hold it.
        let read = world.application(&applied).await;
        let rejection = json!({
            "from_stage_id": read["stage_id"],
            "to_stage_id": world.stage("rejected").await,
            "expected_revision": read["revision"],
        });
        let uri = format!(
            "{}/applications/{}/move-stage",
            world.base(),
            applied.application
        );
        let (accept, moved) = tokio::join!(
            world.answer(&token, "accept", &body),
            world.call(&world.owner.token, "POST", &uri, Some(rejection))
        );
        assert_status(&accept, 200);
        assert_eq!(moved.status.as_u16(), 409, "{}", moved.text);
        assert_eq!(world.column(&offer, "status").await.unwrap(), "accepted");
        assert_eq!(
            world.application(&applied).await["stage_id"],
            world.stage("hired").await
        );
    }
}

/// Spec §9 S2, criterion 4: the signature covers the terms as last approved.
#[tokio::test]
async fn an_accept_of_the_digest_before_a_changed_term_is_refused() {
    let world = World::new().await;
    let applied = world.apply().await;
    let mut body = world.draft_body(0, &[world.manager.id]);
    body["sign_on_bonus_cents"] = json!(1_000);
    let recruiter = &world.recruiter.token;
    let uri = world.offers_of(&applied);
    let draft = assert_status(&world.call(recruiter, "POST", &uri, Some(body)).await, 201);
    let first = world.submit(&draft).await;
    assert_status(&world.approve(&world.manager.token, &first).await, 200);
    assert_status(&world.op(recruiter, &first, "reopen", None).await, 200);
    let change = json!({ "sign_on_bonus_cents": 2_000 });
    let uri = world.offer_uri(&draft);
    assert_status(
        &world.call(recruiter, "PATCH", &uri, Some(change)).await,
        200,
    );
    let second = world.submit(&draft).await;
    let approved = assert_status(&world.approve(&world.manager.token, &second).await, 200);
    let sent = assert_status(&world.dispatch(recruiter, &approved, "send").await, 200);
    let token = link_of(&sent, 1).token(&OfferLinkKey::new(LINK_KEY));
    let state = world.state(&token).await;
    assert_eq!(state["terms"]["sign_on_bonus_cents"], 2_000);

    let letter = state["letter"]["text"].as_str().unwrap();
    let of_the_letter_alone = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(letter));
    for stale in [text(&first["letter_sha256"]), of_the_letter_alone] {
        let mut body = signature(&state);
        body["letter_sha256"] = json!(stale);
        let response = world.answer(&token, "accept", &body).await;
        assert_problem(&response, 422, "validation-failed");
    }
    assert_status(
        &world.answer(&token, "accept", &signature(&state)).await,
        200,
    );
    assert_eq!(
        world.column(&sent, "signed_letter_sha256").await.unwrap(),
        format!("\\x{}", text(&second["letter_sha256"]))
    );
}

/// Spec §9 S2, criterion 4: a receipt handed to the sender before a correction or an erasure
/// opens nothing after it.
#[tokio::test]
async fn a_delivered_receipt_link_ends_with_a_correction_or_an_erasure() {
    let mail = Mail::new().await;
    let world = &mail.world;
    let mut bodies = Vec::new();
    for (opening, erase) in [(0, false), (1, true)] {
        let applied = world.apply().await;
        let (offer, token, state) = world.open_offer(&applied, opening).await;
        assert_status(
            &world.answer(&token, "accept", &signature(&state)).await,
            200,
        );
        let receipt = world.email(&offer, "offer_accepted_receipt").await;
        assert_eq!(
            world.deliver_with(mail.sender.clone(), &receipt).await,
            Outcome::Sent
        );
        let sent = mail.sender.sent();
        let link = link_token(sent.last().unwrap().email.text_body()).to_owned();
        if erase {
            // A committed erasure: a request made under the legal hold is only scheduled.
            testing::anonymize_candidate(
                &world.app.pool,
                ats_core::ids::CandidateId::from_uuid(applied.candidate.parse().unwrap()),
                common::start_time(),
            )
            .await;
        } else {
            let change = json!({ "email": "corrected@example.com" });
            world
                .change_contact(&world.owner.token, &applied, change)
                .await;
        }
        let response = world.read_offer(&link).await;
        let mut body = assert_problem(&response, 400, "invalid-token");
        body.as_object_mut().unwrap().remove("trace_id");
        bodies.push(body);
    }
    assert_eq!(bodies[0], bodies[1]);
}

/// Spec §9 S2, criterion 9: no phone-bound dispatch in v1, also for an enrolled, solely held
/// phone with a code channel that could deliver.
#[tokio::test]
async fn an_enrolled_phone_is_refused_a_phone_share_and_signs_a_plain_one() {
    let world = World::new().await;
    let applied = world.apply_with(json!({ "phone": "+15125550100" })).await;
    let offer = world.sent(&applied, 0).await;
    testing::system_execute(
        &world.app.pool,
        &format!(
            "UPDATE candidates SET phone_enrolled_at = now(), \
             phone_enrollment_seq = nextval('identity_order_seq') WHERE id = '{}'",
            applied.candidate
        ),
    )
    .await;
    let channel = std::sync::Arc::new(ats_core::identity::RecordingCodeChannel::new());
    let router = world.app.router_with_code_channel(channel.clone());
    let before = world.dispatch_state().await;
    let counters = testing::snapshot(&world.app.pool, "password_reset_windows").await;

    let uri = format!("{}/share", world.offer_uri(&offer));
    let body = json!({ "contact": "phone" });
    let response = call(&router, "POST", &uri, &world.recruiter.token, Some(body)).await;
    assert_problem(&response, 409, "offer-contact-unavailable");
    assert_eq!(world.dispatch_state().await, before);
    assert_eq!(
        testing::snapshot(&world.app.pool, "password_reset_windows").await,
        counters
    );
    assert!(channel.sent().is_empty());

    let token = world.share_token(&offer).await;
    let state = world.state(&token).await;
    assert_status(
        &world.answer(&token, "accept", &signature(&state)).await,
        200,
    );
    assert_eq!(
        world.column(&offer, "answer_proof").await.unwrap(),
        "staff_statement"
    );
}

#[tokio::test]
async fn an_answer_through_a_share_is_exported_only_for_its_grant() {
    let world = World::new().await;
    let applied = world.apply_with(json!({ "phone": "+15125550101" })).await;
    let offer = world.sent(&applied, 0).await;
    world.share_token(&offer).await;
    let first = world.column(&offer, "share_grant_id").await.unwrap();
    let token = world.share_token(&offer).await;
    let second = world.column(&offer, "share_grant_id").await.unwrap();
    let state = world.state(&token).await;
    let mut body = signature(&state);
    body["signature_name"] = json!("Signer Canary");
    assert_status(&world.answer(&token, "accept", &body).await, 200);

    let other = world.apply_with(json!({ "phone": "+15125550102" })).await;
    let other_offer = world.sent(&other, 1).await;
    world.share_token(&other_offer).await;
    let foreign = world.column(&other_offer, "share_grant_id").await.unwrap();

    let path = format!("{}/candidates/{}/export", world.base(), applied.candidate);
    let owner = &world.owner.token;
    let export = |body: Option<Value>| world.call(owner, "POST", &path, body);

    let granted = export(Some(json!({ "share_grant_id": second }))).await;
    assert_status(&granted, 200);
    for present in ["Signer Canary", "agent-canary"] {
        assert!(granted.text.contains(present), "{}", granted.text);
    }
    for body in [Some(json!({ "share_grant_id": first })), None] {
        let withheld = export(body).await;
        let document = assert_status(&withheld, 200);
        assert_eq!(document["offers_status"], "partial");
        assert_eq!(document["offers"][0]["answer"], Value::Null);
        for absent in ["Signer Canary", "agent-canary"] {
            assert!(!withheld.text.contains(absent), "{}", withheld.text);
        }
    }

    let requests = "SELECT count(*)::text FROM privacy_requests";
    let before = world.scalar(requests).await;
    let refused = export(Some(json!({ "share_grant_id": foreign }))).await;
    assert_problem(&refused, 422, "validation-failed");
    assert!(refused.text.contains("/share_grant_id"), "{}", refused.text);
    assert_eq!(world.scalar(requests).await, before);

    world
        .change_contact(owner, &applied, json!({ "phone": "+15125550103" }))
        .await;
    let stale = export(Some(json!({ "share_grant_id": second }))).await;
    assert_problem(&stale, 422, "validation-failed");
    assert_eq!(world.scalar(requests).await, before);
}

// Recovery of lost offer emails (spec §7.8).

/// A clock `minutes` after the one that dates the rows.
fn after(world: &World, minutes: i64) -> ManualClock {
    let now = ats_core::ai::Clock::now(world.app.clock.as_ref());
    ManualClock::new(now + SignedDuration::from_mins(minutes))
}

async fn recover(world: &World, clock: &ManualClock, queue: &dyn OfferEmailQueue) -> bool {
    recovery::recover(&world.app.pool, clock, queue, Duration::from_secs(5))
        .await
        .is_ok()
}

impl World {
    /// An offer of the job's `opening` sent to its candidate, and the row of its email. That is
    /// the organization's only undelivered row.
    async fn sent_email(&self, opening: usize) -> String {
        let applied = self.apply().await;
        let approved = self.approved(&applied, opening).await;
        assert_status(
            &self
                .dispatch(&self.recruiter.token, &approved, "send")
                .await,
            200,
        );
        self.execute(&format!(
            "UPDATE offer_emails SET status = 'sent', completed_at = now()
             WHERE organization_id = '{}' AND kind = 'approval_request'",
            self.org.as_uuid()
        ))
        .await;
        self.email(&approved, "offer_sent").await
    }

    /// The tasks of the row that can still run.
    async fn live_tasks(&self, email: &str) -> i64 {
        self.scalar(&format!(
            "SELECT count(*)::text FROM underway.task
             WHERE task_queue_name = 'offers.email' AND state = 'pending'
               AND input -> 'step_input' ->> 'email_id' = '{email}'"
        ))
        .await
        .expect("a count")
        .parse()
        .expect("a number")
    }

    async fn execute(&self, sql: &str) {
        testing::system_execute(&self.app.pool, sql).await;
    }

    /// Every attempt of every task is used up, as by lock timeouts.
    async fn lose_tasks(&self) {
        self.execute(
            "UPDATE underway.task SET state = 'failed' WHERE task_queue_name = 'offers.email'",
        )
        .await;
    }

    async fn leave_sending(&self, email: &str, attempts: i32, claim: &str) {
        self.execute(&format!(
            "UPDATE offer_emails SET status = 'sending', attempts = {attempts},
                    claim_token = gen_random_uuid(), claimed_until = now() + interval '{claim}'
             WHERE id = '{email}'"
        ))
        .await;
    }
}

#[tokio::test]
async fn an_email_whose_task_is_lost_is_enqueued_again_and_delivered_once() {
    let Mail { world, sender } = &Mail::new().await;
    let pending = world.sent_email(0).await;
    let abandoned = world.sent_email(1).await;
    world.leave_sending(&abandoned, 1, "-1 second").await;
    world.lose_tasks().await;
    let queue = emails(&world.app.pool).await;
    let clock = after(world, 16);

    let (first, second) = tokio::join!(
        recover(world, &clock, &queue),
        recover(world, &clock, &queue)
    );
    assert!(first && second);

    for email in [&pending, &abandoned] {
        let tasks = world.live_tasks(email).await;
        assert!((1..=2).contains(&tasks), "{tasks} tasks");
        assert_eq!(
            world.deliver_with(sender.clone(), email).await,
            Outcome::Sent
        );
        // What a second task of an overlapping recovery would find.
        assert_eq!(
            world.deliver_with(sender.clone(), email).await,
            Outcome::Nothing
        );
    }
    assert_eq!(sender.sent().len(), 2);
}

#[tokio::test]
async fn the_recovery_leaves_every_row_that_needs_no_new_task() {
    let world = World::new().await;
    let queue = emails(&world.app.pool).await;
    let email = world.sent_email(0).await;

    // A live task.
    assert!(recover(&world, &after(&world, 16), &queue).await);
    assert_eq!(world.live_tasks(&email).await, 1);

    // A running task, with a heartbeat that is fresh, or expired with attempts left.
    for heartbeat in ["now()", "now() - interval '1 day'"] {
        world
            .execute(&format!(
                "UPDATE underway.task SET state = 'in_progress', last_heartbeat_at = {heartbeat}
                 WHERE task_queue_name = 'offers.email'"
            ))
            .await;
        assert!(recover(&world, &after(&world, 16), &queue).await);
        assert_eq!(world.live_tasks(&email).await, 0, "{heartbeat}");
    }

    world.lose_tasks().await;
    // A row younger than 15 minutes.
    let now = after(&world, 14);
    assert!(recover(&world, &now, &queue).await);
    assert_eq!(world.live_tasks(&email).await, 0);

    // A live claim.
    world.leave_sending(&email, 1, "40 seconds").await;
    assert!(recover(&world, &after(&world, 16), &queue).await);
    assert_eq!(world.live_tasks(&email).await, 0);

    for done in [
        "status = 'sent', completed_at = now()",
        "status = 'failed', completed_at = now()",
        "status = 'skipped', skip_reason = 'no_email', completed_at = now()",
    ] {
        world
            .execute(&format!(
                "UPDATE offer_emails SET claim_token = NULL, claimed_until = NULL,
                        {done} WHERE id = '{email}'"
            ))
            .await;
        assert!(recover(&world, &after(&world, 16), &queue).await);
        assert_eq!(world.live_tasks(&email).await, 0, "{done}");
    }
}

#[tokio::test]
async fn a_recovered_row_with_no_send_left_ends_failed_and_sends_nothing() {
    let Mail { world, sender } = &Mail::new().await;
    let email = world.sent_email(0).await;
    world.leave_sending(&email, 5, "-1 second").await;
    world.lose_tasks().await;
    let queue = emails(&world.app.pool).await;

    assert!(recover(world, &after(world, 16), &queue).await);

    assert_eq!(world.live_tasks(&email).await, 1);
    assert_eq!(
        world.deliver_with(sender.clone(), &email).await,
        Outcome::Failed
    );
    assert_eq!(world.email_state(&email).await, "failed");
    assert!(sender.sent().is_empty());
}

#[tokio::test]
async fn an_email_that_is_lost_again_and_again_is_reported_as_overdue() {
    let world = World::new().await;
    let queue = emails(&world.app.pool).await;
    let email = world.sent_email(0).await;
    let overdue = async |minutes| {
        world.lose_tasks().await;
        recovery::recover(
            &world.app.pool,
            &after(&world, minutes),
            &queue,
            Duration::from_secs(5),
        )
        .await
        .expect("a recovery")
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
    };

    assert!(overdue(16).await.is_empty());
    assert_eq!(overdue(61).await, vec![email.clone()]);
    // Overdue is not the end: the row is enqueued all the same.
    assert_eq!(world.live_tasks(&email).await, 1);
}

/// Accepts a number of tasks, and refuses every one after them.
struct FailingAfter {
    left: Mutex<usize>,
    inner: OfferEmailProducer,
}

impl OfferEmailQueue for FailingAfter {
    fn enqueue<'a>(
        &'a self,
        connection: &'a mut sqlx::PgConnection,
        input: &'a OfferEmailInput,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>> {
        let mut left = self.left.lock().unwrap();
        let Some(rest) = left.checked_sub(1) else {
            return Box::pin(async { Err(DbError::Query("refused".into())) });
        };
        *left = rest;
        self.inner.enqueue(connection, input)
    }
}

#[tokio::test]
async fn the_recovery_commits_its_rows_in_batches() {
    let world = World::new().await;
    let email = world.sent_email(0).await;
    // 101 rows created at the same instant, so the second batch starts inside a tie.
    world
        .execute(&format!(
            "INSERT INTO offer_emails (id, organization_id, business_unit_id, offer_id, kind,
                    recipient, link_version, recipient_email_sha256, status, created_at)
             SELECT gen_random_uuid(), organization_id, business_unit_id, offer_id, kind,
                    recipient, link_version, recipient_email_sha256, status, created_at
             FROM offer_emails, generate_series(1, 100) WHERE id = '{email}'"
        ))
        .await;
    world.lose_tasks().await;
    let live = "SELECT count(DISTINCT input -> 'step_input' ->> 'email_id')::text
                FROM underway.task WHERE task_queue_name = 'offers.email' AND state = 'pending'";
    let queue = FailingAfter {
        left: Mutex::new(100),
        inner: emails(&world.app.pool).await,
    };

    assert!(!recover(&world, &after(&world, 16), &queue).await);
    assert_eq!(world.scalar(live).await.as_deref(), Some("100"));

    assert!(recover(&world, &after(&world, 16), &queue.inner).await);
    assert_eq!(world.scalar(live).await.as_deref(), Some("101"));
}

/// Refuses the tasks of one organization, and records every one it is asked for.
struct FailingFor {
    organization: uuid::Uuid,
    inner: OfferEmailProducer,
    asked: Mutex<Vec<OfferEmailInput>>,
}

impl OfferEmailQueue for FailingFor {
    fn enqueue<'a>(
        &'a self,
        connection: &'a mut sqlx::PgConnection,
        input: &'a OfferEmailInput,
    ) -> Pin<Box<dyn Future<Output = Result<(), DbError>> + Send + 'a>> {
        self.asked.lock().unwrap().push(*input);
        if input.organization_id == self.organization {
            return Box::pin(async { Err(DbError::Query("refused".into())) });
        }
        self.inner.enqueue(connection, input)
    }
}

#[tokio::test]
async fn each_row_is_enqueued_under_its_organization_and_one_failure_holds_no_other() {
    let first = World::new().await;
    let second = World::organization(first.app.clone(), "second").await;
    let mut worlds = [&first, &second];
    // The failing organization is the one the recovery reads first.
    worlds.sort_by_key(|world| world.org.as_uuid());
    let [failing, other] = worlds;
    let kept = failing.sent_email(0).await;
    let recovered = other.sent_email(0).await;
    first.lose_tasks().await;
    let queue = FailingFor {
        organization: failing.org.as_uuid(),
        inner: emails(&first.app.pool).await,
        asked: Mutex::default(),
    };

    assert!(!recover(&first, &after(&first, 16), &queue).await);

    let asked: Vec<_> = queue
        .asked
        .lock()
        .unwrap()
        .iter()
        .map(|input| (input.organization_id, input.email_id.to_string()))
        .collect();
    assert_eq!(
        asked,
        vec![
            (failing.org.as_uuid(), kept.clone()),
            (other.org.as_uuid(), recovered.clone())
        ]
    );
    assert_eq!(failing.live_tasks(&kept).await, 0);
    assert_eq!(other.live_tasks(&recovered).await, 1);
}

/// jiff reads dates and times that PostgreSQL cannot hold.
#[tokio::test]
async fn a_start_date_or_a_cursor_out_of_range_is_refused_as_malformed_input() {
    use base64::Engine as _;
    let world = World::new().await;
    let applied = world.apply().await;
    let token = &world.recruiter.token;
    let mut body = world.draft_body(0, &[]);
    body["start_date"] = json!("-009999-01-01");
    let created = world
        .call(token, "POST", &world.offers_of(&applied), Some(body))
        .await;
    let draft = world.draft(&applied, 0, &[]).await;
    let updated = world
        .call(
            token,
            "PATCH",
            &world.offer_uri(&draft),
            Some(json!({ "start_date": "0000-12-31" })),
        )
        .await;
    for response in [created, updated] {
        let problem = assert_problem(&response, 422, "validation-failed");
        assert_eq!(problem["errors"][0]["pointer"], "/start_date", "{problem}");
    }

    let id = draft["id"].as_str().unwrap();
    for at in [i64::MIN, -300_000_000_000_000_000, -1, i64::MAX] {
        let cursor = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(format!("{at}.{id}"));
        for uri in [
            format!("{}/offers?cursor={cursor}", world.base()),
            format!("/v1/me/offer-approvals?cursor={cursor}"),
        ] {
            let response = world.call(&world.owner.token, "GET", &uri, None).await;
            assert_problem(&response, 400, "malformed-request");
        }
    }
}

/// The candidate export's schema is written by hand, apart from the providers that fill the
/// document. The frontend typecheck compares the schema with the portal's envelope.
#[tokio::test]
async fn the_export_has_exactly_the_members_of_its_schema() {
    let world = World::new().await;
    let applied = world.apply().await;
    let document: Value = serde_json::from_str(&ats_api::openapi::to_json()).expect("JSON");
    let schema = &document["components"]["schemas"]["CandidateExport"];
    // Present only on a partial export.
    let mut expected: Vec<&String> = schema["properties"]
        .as_object()
        .expect("properties")
        .keys()
        .filter(|name| *name != "offers_note")
        .collect();
    expected.sort();
    for export in world.exports(&applied.candidate, true).await {
        let body = export.json();
        let mut members: Vec<&String> = body.as_object().expect("a document").keys().collect();
        members.sort();
        assert_eq!(members, expected);
    }
}
