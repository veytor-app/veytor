//! ATS-015 S1: the offers API, the human approval gate, and the dispatch lock (offers spec §7.2 to
//! §7.5 and §7.13 to §7.16). Races use two requests on two connections; no test waits on a clock.

mod common;

use ats_core::auth::OrgRole;
use ats_core::auth::permissions::{ApiKeyGrant, BusinessUnitRole};
use ats_core::ids::{ApiKeyId, BusinessUnitId, JobOfferId, OrganizationId, UserId};
use ats_core::offers::{self, Context, OfferError};
use ats_core::repo::candidates::CreatedBy;
use ats_core::testing;
use proptest::prelude::*;
use proptest::test_runner::{Config, TestRunner};
use serde_json::{Value, json};

use common::{AuthApp, TestResponse, call};

struct Person {
    id: UserId,
    token: String,
}

struct World {
    app: AuthApp,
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
        let (org, unit) = testing::create_organization(&app.pool, "offers").await;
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

    /// The test-only send of the next slice's route: the same core transition.
    async fn send(&self, offer: &Value, actor: CreatedBy) -> Result<(), OfferError> {
        let keys = testing::digest_keys();
        let mut tx = testing::tenant_tx(&self.app.pool, self.org).await;
        let ctx = Context {
            unit: self.unit,
            actor,
            keys: &keys,
            trace_id: None,
            now: common::start_time(),
        };
        let id = JobOfferId::from_uuid(text(&offer["id"]).parse().unwrap());
        offers::send(&mut tx, &ctx, id).await?;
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
async fn a_submit_racing_a_rejection_commits_exactly_one() {
    let world = World::on(AuthApp::with_repeatable_read(None).await).await;
    for _ in 0..4 {
        let applied = world.apply().await;
        let draft = world.draft(&applied, 0, &[world.manager.id]).await;
        let (submit, movement) = tokio::join!(
            world.op(&world.recruiter.token, &draft, "submit", None),
            world.move_to(&applied, "rejected")
        );
        if submit.status == 200 {
            assert_problem(&movement, 409, "offer-live");
        } else {
            assert_problem(&submit, 409, "offer-state-conflict");
            assert_status(&movement, 200);
        }
        assert_status(
            &world
                .op(&world.recruiter.token, &draft, "withdraw", None)
                .await,
            200,
        );
    }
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

#[tokio::test]
async fn a_submit_racing_a_job_closure_never_leaves_an_offer_on_a_closed_job() {
    for close_first in [false, true] {
        let world = World::on(AuthApp::with_repeatable_read(None).await).await;
        let applied = world.apply().await;
        let draft = world.draft(&applied, 0, &[world.manager.id]).await;
        let close = format!("{}/close", world.job_uri());
        let submit = world.op(&world.recruiter.token, &draft, "submit", None);
        let closing = world.call(&world.owner.token, "POST", &close, None);
        let (submit, closing) = if close_first {
            let (closing, submit) = tokio::join!(closing, submit);
            (submit, closing)
        } else {
            tokio::join!(submit, closing)
        };
        assert_eq!(
            usize::from(submit.status == 200) + usize::from(closing.status == 200),
            1,
            "{} {}",
            submit.text,
            closing.text
        );
    }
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
        let mut applied = world.apply_with(contact).await;
        let candidate = applied.candidate.clone();
        let mut digests = Vec::new();
        for (index, state) in states.into_iter().enumerate() {
            if index > 0 {
                world.job = world.open_job(1).await;
                applied = world.apply_existing(candidate.clone()).await;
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

        let path = format!("{}/candidates/{candidate}/export", world.base());
        let export = world.call(&world.owner.token, "POST", &path, None).await;
        assert_status(&export, 200);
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

        let path = format!("{}/candidates/{candidate}/erasure", world.base());
        let body = json!({ "confirm": true });
        let erased = world
            .call(&world.owner.token, "POST", &path, Some(body))
            .await;
        assert_status(&erased, 200);
        // The unit's Country Pack holds the records, so the erasure waits for the hold to end.
        assert_eq!(erased.json()["status"], "scheduled");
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
        assert_eq!(offers.len(), states.len());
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
        let applied = world.apply_with(contact).await;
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
                        Step::Send => {
                            let sent = world
                                .send(&offer, CreatedBy::User(world.recruiter.id))
                                .await
                                .is_ok();
                            prop_assert_eq!(sent, current["status"] == "approved");
                        }
                    }
                    let after = world.get(&offer).await;
                    if ["approved", "sent_to_candidate"]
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
                world
                    .op(&world.recruiter.token, &offer, "withdraw", None)
                    .await;
                Ok(())
            })
        })
        .unwrap();
}
