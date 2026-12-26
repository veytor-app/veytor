//! Gate decision proposals (MCP spec §6.3a, §7.3a, section 9 S3 item 4): a key proposes, only
//! the person decides.

mod common;

use std::time::Duration;

use ats_core::ai::Clock;
use ats_core::auth::OrgRole;
use ats_core::auth::password::PasswordHasher;
use ats_core::auth::permissions::BusinessUnitRole;
use ats_core::ids::{ApiKeyId, BusinessUnitId, OrganizationId, UserId};
use ats_core::repo;
use ats_core::testing;
use serde_json::{Value, json};
use uuid::Uuid;

use common::mcp::{PASSWORD, in_days, message, new_key, tool, with_session};
use common::{AuthApp, TestResponse, call, session_for};

const SECRET_COMMENT: &str = "comment-that-is-never-logged";

struct Person {
    id: UserId,
    session: String,
    key_id: String,
    key: String,
}

struct World {
    app: AuthApp,
    org: OrganizationId,
    unit: BusinessUnitId,
    owner: Person,
    /// Submits.
    recruiter: Person,
    /// Approves.
    manager: Person,
}

async fn person(
    app: &AuthApp,
    org: OrganizationId,
    email: &str,
    role: OrgRole,
) -> (UserId, String) {
    let hash = app.passwords.hash(PASSWORD).unwrap();
    let id = testing::insert_user(&app.pool, org, email, role, Some(&hash)).await;
    (id, session_for(&app.pool, org, id).await)
}

async fn keyed(app: &AuthApp, (id, session): (UserId, String)) -> Person {
    let (key_id, key) = new_key(app, &session).await;
    Person {
        id,
        session,
        key_id,
        key,
    }
}

impl World {
    async fn new() -> Self {
        let app = AuthApp::new().await;
        common::assert_rls_applies(&app.pool).await;
        let (org, unit) = testing::create_organization(&app.pool, "acme").await;
        let owner = person(&app, org, "owner@example.com", OrgRole::Owner).await;
        let owner = keyed(&app, owner).await;
        let mut members = Vec::new();
        for (email, role) in [
            ("recruiter@example.com", BusinessUnitRole::Recruiter),
            ("manager@example.com", BusinessUnitRole::HiringManager),
        ] {
            let (id, session) = person(&app, org, email, OrgRole::Member).await;
            testing::insert_membership(&app.pool, org, id, unit, role).await;
            members.push(keyed(&app, (id, session)).await);
        }
        let manager = members.pop().unwrap();
        let recruiter = members.pop().unwrap();
        Self {
            app,
            org,
            unit,
            owner,
            recruiter,
            manager,
        }
    }

    fn job_uri(&self, job: &str) -> String {
        format!("/v1/business-units/{}/jobs/{job}", self.unit)
    }

    async fn post(&self, session: &str, uri: &str, body: Option<Value>) -> TestResponse {
        call(&self.app.router, "POST", uri, session, body).await
    }

    async fn job(&self, job: &str) -> Value {
        let response = call(
            &self.app.router,
            "GET",
            &self.job_uri(job),
            &self.owner.session,
            None,
        )
        .await;
        assert_eq!(response.status, 200, "{}", response.text);
        response.json()
    }

    /// Submits the job and returns the pending approval's ID.
    async fn submit(&self, session: &str, job: &str) -> String {
        let response = self
            .post(session, &format!("{}/submit", self.job_uri(job)), None)
            .await;
        assert_eq!(response.status, 200, "{}", response.text);
        response.json()["pending_approval"]["id"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    /// A job submitted by `session`: its ID and its pending approval's.
    async fn pending_job(&self, session: &str) -> (String, String) {
        let body = json!({
            "title": "Data engineer",
            "description": "Build and run the services.",
            "contract_type": "full_time",
            "location_subdivision_code": "US-TX",
            "requirements_json": { "criteria": [
                { "name": "Rust", "weight": 100, "must_have": true },
            ] },
            "openings": [{}],
        });
        let uri = format!("/v1/business-units/{}/jobs", self.unit);
        let response = self.post(session, &uri, Some(body)).await;
        assert_eq!(response.status, 201, "{}", response.text);
        let job = response.json()["id"].as_str().unwrap().to_owned();
        let approval = self.submit(session, &job).await;
        (job, approval)
    }

    fn arguments(&self, job: &str, approval: &str, decision: &str) -> Value {
        json!({
            "gate": "job_approval",
            "business_unit_id": self.unit.as_uuid(),
            "job_id": job,
            "approval_id": approval,
            "decision": decision,
            "comment": SECRET_COMMENT,
        })
    }

    async fn propose_as(&self, key: &str, job: &str, approval: &str, decision: &str) -> Value {
        tool(
            &self.app,
            key,
            "ats_submit_human_gate_decision",
            self.arguments(job, approval, decision),
        )
        .await
    }

    /// A proposal of the manager's key: its ID.
    async fn propose(&self, job: &str, approval: &str) -> String {
        let result = self
            .propose_as(&self.manager.key, job, approval, "approve")
            .await;
        proposal_id(&result)
    }

    async fn confirm(&self, session: &str, proposal: &str) -> TestResponse {
        self.post(
            session,
            &format!("/v1/me/gate-proposals/{proposal}/confirm"),
            None,
        )
        .await
    }

    async fn cancel(&self, session: &str, proposal: &str) -> TestResponse {
        let uri = format!("/v1/me/gate-proposals/{proposal}");
        call(&self.app.router, "DELETE", &uri, session, None).await
    }

    async fn status(&self, proposal: &str) -> String {
        sqlx::query_scalar::<_, String>(&format!(
            "SELECT status FROM mcp_gate_proposals WHERE id = '{}'",
            Uuid::parse_str(proposal).unwrap()
        ))
        .fetch_one(&mut *self.system().await)
        .await
        .unwrap()
    }

    async fn system(&self) -> sqlx::Transaction<'static, sqlx::Postgres> {
        let mut tx = self.app.pool.begin().await.unwrap();
        sqlx::query("SELECT set_config('talvoro.system_access', 'on', true)")
            .execute(&mut *tx)
            .await
            .unwrap();
        tx
    }

    /// The details and actor of the job's audit rows of `action`.
    async fn audit(&self, action: &str) -> Vec<Value> {
        let response = call(
            &self.app.router,
            "GET",
            "/v1/audit-logs?limit=100",
            &self.owner.session,
            None,
        )
        .await;
        assert_eq!(response.status, 200, "{}", response.text);
        assert!(!response.text.contains(SECRET_COMMENT), "{}", response.text);
        response.json()["items"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|entry| entry["action"] == action)
            .cloned()
            .collect()
    }
}

fn proposal_id(result: &Value) -> String {
    assert_eq!(result["isError"], false, "{result}");
    let content = &result["structuredContent"];
    assert_eq!(content["status"], "pending_confirmation", "{result}");
    let id = content["proposal_id"].as_str().unwrap().to_owned();
    assert_eq!(
        content["confirm_path"],
        format!("/v1/me/gate-proposals/{id}/confirm")
    );
    id
}

fn assert_conflict(response: &TestResponse, code: &str) {
    assert_eq!(response.status, 409, "{}", response.text);
    assert_eq!(response.json()["code"], code, "{}", response.text);
}

#[tokio::test]
async fn a_key_alone_decides_nothing_and_the_persons_session_confirms() {
    let world = World::new().await;
    let (job, approval) = world.pending_job(&world.recruiter.session).await;

    let proposal = world.propose(&job, &approval).await;

    assert_eq!(world.job(&job).await["status"], "pending_approval");
    assert!(world.audit("job.approved").await.is_empty());
    let created = world.audit("mcp_gate_proposal.created").await;
    assert_eq!(created.len(), 1, "{created:?}");
    assert_eq!(
        created[0]["details"]["via_api_key_id"],
        world.manager.key_id
    );
    assert_eq!(created[0]["details"]["decision"], "approve");

    let listed = call(
        &world.app.router,
        "GET",
        "/v1/me/gate-proposals",
        &world.manager.session,
        None,
    )
    .await;
    assert_eq!(listed.status, 200, "{}", listed.text);
    let items = listed.json()["items"].clone();
    assert_eq!(items[0]["id"], proposal);
    assert_eq!(items[0]["subject_id"], job);
    assert_eq!(items[0]["status"], "pending");
    assert_eq!(items[0]["comment"], SECRET_COMMENT);
    assert!(
        world
            .manager
            .key
            .starts_with(items[0]["via_key_prefix"].as_str().unwrap())
    );

    // A key never confirms, and neither does another user.
    let mut with_key = common::session_request(
        "POST",
        &format!("/v1/me/gate-proposals/{proposal}/confirm"),
        None,
        None,
    );
    with_key.headers_mut().insert(
        "authorization",
        format!("Bearer {}", world.manager.key).parse().unwrap(),
    );
    let refused = common::send(&world.app.router, with_key).await;
    assert!(
        [401, 403].contains(&refused.status.as_u16()),
        "{}",
        refused.text
    );
    let other = world.confirm(&world.owner.session, &proposal).await;
    assert_eq!(other.status, 404, "{}", other.text);
    let other = world.cancel(&world.owner.session, &proposal).await;
    assert_eq!(other.status, 404, "{}", other.text);
    assert_eq!(world.job(&job).await["status"], "pending_approval");

    let confirmed = world.confirm(&world.manager.session, &proposal).await;
    assert_eq!(confirmed.status, 200, "{}", confirmed.text);
    assert_eq!(confirmed.json()["status"], "open");
    let approved = world.audit("job.approved").await;
    assert_eq!(approved.len(), 1, "{approved:?}");
    assert_eq!(approved[0]["actor"]["id"], world.manager.id.to_string());
    assert_eq!(approved[0]["details"]["confirmed_proposal_id"], proposal);
    assert_eq!(
        approved[0]["details"]["via_api_key_id"],
        world.manager.key_id
    );

    let again = world.confirm(&world.manager.session, &proposal).await;
    assert_conflict(&again, "proposal-used");
}

#[tokio::test]
async fn a_rejection_is_confirmed_too_and_a_playground_call_names_no_key() {
    let world = World::new().await;
    let (job, approval) = world.pending_job(&world.recruiter.session).await;
    let body = message(
        "tools/call",
        json!({
            "name": "ats_submit_human_gate_decision",
            "arguments": world.arguments(&job, &approval, "reject"),
        }),
    );
    let response = with_session(&world.app, &world.manager.session, &body).await;
    assert_eq!(response.status, 200, "{}", response.text);
    let proposal = proposal_id(&response.json()["result"]);
    let created = world.audit("mcp_gate_proposal.created").await;
    assert_eq!(created[0]["details"]["via"], "mcp", "{created:?}");

    let confirmed = world.confirm(&world.manager.session, &proposal).await;

    assert_eq!(confirmed.status, 200, "{}", confirmed.text);
    assert_eq!(confirmed.json()["status"], "draft");
    let rejected = world.audit("job.rejected").await;
    assert_eq!(rejected[0]["details"]["confirmed_proposal_id"], proposal);
    assert!(rejected[0]["details"].get("via_api_key_id").is_none());
}

#[tokio::test]
async fn a_proposal_the_route_would_refuse_is_refused_the_same_way() {
    let world = World::new().await;
    let (job, approval) = world.pending_job(&world.owner.session).await;
    let (_, admin) = person(&world.app, world.org, "admin@example.com", OrgRole::Admin).await;
    let (own_job, own_approval) = world.pending_job(&admin).await;
    let (_, admin_key) = new_key(&world.app, &admin).await;

    for (key, job, approval, status, slug) in [
        (
            &admin_key,
            &own_job,
            &own_approval,
            403,
            "self-approval-not-allowed",
        ),
        (&world.recruiter.key, &job, &approval, 403, "forbidden"),
        (
            &world.manager.key,
            &job,
            &own_approval,
            409,
            "job-state-conflict",
        ),
    ] {
        let result = world.propose_as(key, job, approval, "approve").await;
        assert_eq!(result["isError"], true, "{result}");
        let problem = &result["structuredContent"];
        assert_eq!(problem["status"], status, "{result}");
        assert_eq!(
            problem["type"],
            format!("urn:talvoro:problem:{slug}"),
            "{result}"
        );
    }
    // The reject route refuses a body without a usable `comment` before it looks at the
    // permission, and a `null` one is not the same error as a missing one.
    let uri = format!("{}/reject", world.job_uri(&job));
    for comment in [None, Some(Value::Null)] {
        let mut arguments = world.arguments(&job, &approval, "reject");
        let mut body = json!({ "approval_id": approval });
        match comment {
            Some(comment) => {
                arguments["comment"] = comment.clone();
                body["comment"] = comment;
            }
            None => {
                arguments.as_object_mut().unwrap().remove("comment");
            }
        }
        let result = tool(
            &world.app,
            &world.recruiter.key,
            "ats_submit_human_gate_decision",
            arguments,
        )
        .await;
        let route = world.post(&world.recruiter.session, &uri, Some(body)).await;
        assert_eq!(route.status, 422, "{}", route.text);
        for member in ["status", "type", "errors"] {
            assert_eq!(
                result["structuredContent"][member],
                route.json()[member],
                "{result}"
            );
        }
    }
    assert!(world.audit("mcp_gate_proposal.created").await.is_empty());
}

#[tokio::test]
async fn an_expired_or_replaced_or_cancelled_or_resubmitted_proposal_decides_nothing() {
    let world = World::new().await;
    let manager = &world.manager.session;
    let (job, approval) = world.pending_job(&world.recruiter.session).await;

    let replaced = world.propose(&job, &approval).await;
    let cancelled = world.propose(&job, &approval).await;
    assert_conflict(&world.confirm(manager, &replaced).await, "proposal-stale");
    let response = world.cancel(manager, &cancelled).await;
    assert_eq!(response.status, 204, "{}", response.text);
    assert_eq!(world.status(&cancelled).await, "cancelled");
    assert_conflict(&world.confirm(manager, &cancelled).await, "proposal-stale");

    let stale = world.propose(&job, &approval).await;
    let withdrawn = world
        .post(
            &world.recruiter.session,
            &format!("{}/withdraw", world.job_uri(&job)),
            Some(json!({ "approval_id": approval })),
        )
        .await;
    assert_eq!(withdrawn.status, 200, "{}", withdrawn.text);
    let approval = world.submit(&world.recruiter.session, &job).await;
    assert_conflict(&world.confirm(manager, &stale).await, "proposal-stale");
    assert_eq!(world.status(&stale).await, "superseded");

    let expired = world.propose(&job, &approval).await;
    world.app.clock.advance(Duration::from_secs(60 * 60));
    assert_conflict(&world.confirm(manager, &expired).await, "proposal-expired");
    assert_eq!(world.status(&expired).await, "expired");

    let cancelled_late = world.propose(&job, &approval).await;
    world.app.clock.advance(Duration::from_secs(60 * 60));
    let response = world.cancel(manager, &cancelled_late).await;
    assert_eq!(response.status, 204, "{}", response.text);
    assert_eq!(world.status(&cancelled_late).await, "expired");
    assert_eq!(world.job(&job).await["status"], "pending_approval");
}

#[tokio::test]
async fn a_proposal_of_an_expired_key_is_stale() {
    let world = World::new().await;
    let (job, approval) = world.pending_job(&world.recruiter.session).await;
    let short = world
        .post(
            &world.manager.session,
            "/v1/me/mcp-keys",
            Some(json!({
                "name": "short",
                "expires_at": (Clock::now(world.app.clock.as_ref())
                    + jiff::SignedDuration::from_secs(60))
                .to_string(),
                "current_password": PASSWORD,
            })),
        )
        .await;
    assert_eq!(short.status, 201, "{}", short.text);
    let key = short.json()["key"].as_str().unwrap().to_owned();
    let proposal = proposal_id(&world.propose_as(&key, &job, &approval, "approve").await);
    assert!(in_days(&world.app, 1) > Clock::now(world.app.clock.as_ref()).to_string());
    world.app.clock.advance(Duration::from_secs(61));

    let response = world.confirm(&world.manager.session, &proposal).await;

    assert_conflict(&response, "proposal-stale");
    assert_eq!(world.job(&job).await["status"], "pending_approval");
}

#[derive(Debug, Clone, Copy)]
enum Revocation {
    OwnKeyRoute,
    AdminKeyRoute,
    PasswordChange,
    PasswordReset,
    Deactivation,
}

#[tokio::test]
async fn every_way_to_revoke_a_key_cancels_its_pending_proposals_at_once() {
    for revocation in [
        Revocation::OwnKeyRoute,
        Revocation::AdminKeyRoute,
        Revocation::PasswordChange,
        Revocation::PasswordReset,
        Revocation::Deactivation,
    ] {
        let world = World::new().await;
        let manager = &world.manager;
        let (job, approval) = world.pending_job(&world.recruiter.session).await;
        let proposal = world.propose(&job, &approval).await;
        let mut session = manager.session.clone();

        let response = match revocation {
            Revocation::OwnKeyRoute => {
                let uri = format!("/v1/me/mcp-keys/{}", manager.key_id);
                call(&world.app.router, "DELETE", &uri, &manager.session, None).await
            }
            Revocation::AdminKeyRoute => {
                let uri = format!("/v1/mcp-keys/{}", manager.key_id);
                call(
                    &world.app.router,
                    "DELETE",
                    &uri,
                    &world.owner.session,
                    None,
                )
                .await
            }
            Revocation::PasswordChange => {
                world
                    .post(
                        &manager.session,
                        "/v1/me/password",
                        Some(json!({
                            "current_password": PASSWORD,
                            "new_password": "another long password 42",
                        })),
                    )
                    .await
            }
            Revocation::PasswordReset => {
                let now = Clock::now(world.app.clock.as_ref());
                let token =
                    testing::insert_password_reset(&world.app.pool, world.org, manager.id, now)
                        .await;
                let request = common::session_request(
                    "POST",
                    "/v1/auth/password-reset/confirm",
                    None,
                    Some(&json!({
                        "token": token.expose(),
                        "new_password": "another long password 42",
                    })),
                );
                let response = common::send(&world.app.router, request).await;
                session = session_for(&world.app.pool, world.org, manager.id).await;
                response
            }
            Revocation::Deactivation => {
                let uri = format!("/v1/users/{}/deactivate", manager.id);
                world.post(&world.owner.session, &uri, None).await
            }
        };
        assert!(
            response.status.is_success(),
            "{revocation:?} {}",
            response.text
        );

        assert_eq!(world.status(&proposal).await, "cancelled", "{revocation:?}");
        if !matches!(revocation, Revocation::Deactivation) {
            assert_conflict(&world.confirm(&session, &proposal).await, "proposal-stale");
        }
        assert_eq!(world.job(&job).await["status"], "pending_approval");
    }
}

#[tokio::test]
async fn two_concurrent_confirmations_commit_one_decision() {
    let world = World::new().await;
    let (job, approval) = world.pending_job(&world.recruiter.session).await;
    let proposal = world.propose(&job, &approval).await;

    let (first, second) = tokio::join!(
        world.confirm(&world.manager.session, &proposal),
        world.confirm(&world.manager.session, &proposal),
    );

    let (won, lost) = if first.status == 200 {
        (first, second)
    } else {
        (second, first)
    };
    assert_eq!(won.status, 200, "{}", won.text);
    assert_conflict(&lost, "proposal-used");
    assert_eq!(world.audit("job.approved").await.len(), 1);
}

/// A revocation that holds the person's authorization lock is finished first: the confirmation
/// waits for it (ADR 0020 B1) and then finds the key revoked.
#[tokio::test]
async fn a_confirmation_racing_a_revocation_waits_and_is_refused() {
    let world = World::new().await;
    let (job, approval) = world.pending_job(&world.recruiter.session).await;
    let proposal = world.propose(&job, &approval).await;
    let key = ApiKeyId::from_uuid(Uuid::parse_str(&world.manager.key_id).unwrap());

    let mut holder = testing::tenant_tx(&world.app.pool, world.org).await;
    repo::authorization::lock_user(&mut holder, world.manager.id)
        .await
        .unwrap();
    // Only the key: what the confirmation itself must see, whatever cancels the proposal.
    assert!(
        repo::mcp_keys::revoke(&mut holder, key, Clock::now(world.app.clock.as_ref()))
            .await
            .unwrap()
    );
    let response = release_once_waiting(
        &world,
        holder,
        world.confirm(&world.manager.session, &proposal),
    )
    .await;

    assert_conflict(&response, "proposal-stale");
    assert_eq!(world.job(&job).await["status"], "pending_approval");
}

/// Commits `holder` once `request` waits on it, and returns what the request then answers.
async fn release_once_waiting<T: std::fmt::Debug>(
    world: &World,
    mut holder: ats_core::tenancy::TenantTx,
    request: impl Future<Output = T>,
) -> T {
    let holder_pid = testing::backend_pid(&mut holder).await;
    tokio::pin!(request);
    let blocked = async {
        loop {
            let waiting: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pg_stat_activity
                 WHERE $1 = ANY(pg_blocking_pids(pid)))",
            )
            .bind(holder_pid)
            .fetch_one(&world.app.pool)
            .await
            .unwrap();
            if waiting {
                return;
            }
            tokio::task::yield_now().await;
        }
    };
    tokio::select! {
        response = &mut request => panic!("answered before waiting: {response:?}"),
        () = blocked => {}
    }
    holder.commit().await.unwrap();
    request.await
}

/// A transaction holding the person's exclusive authorization lock, as a membership or role
/// change does.
async fn changing_access_of(world: &World, user: UserId) -> ats_core::tenancy::TenantTx {
    let mut holder = testing::tenant_tx(&world.app.pool, world.org).await;
    repo::authorization::lock_user(&mut holder, user)
        .await
        .unwrap();
    holder
}

#[tokio::test]
async fn a_confirmation_racing_a_membership_removal_waits_and_is_refused() {
    let world = World::new().await;
    let (job, approval) = world.pending_job(&world.recruiter.session).await;
    let proposal = world.propose(&job, &approval).await;
    let mut holder = changing_access_of(&world, world.manager.id).await;
    repo::memberships::delete_for_user(&mut holder, world.manager.id)
        .await
        .unwrap();

    let response = release_once_waiting(
        &world,
        holder,
        world.confirm(&world.manager.session, &proposal),
    )
    .await;

    assert_eq!(response.status, 403, "{}", response.text);
    assert_eq!(world.job(&job).await["status"], "pending_approval");
    assert!(world.audit("job.approved").await.is_empty());
}

#[tokio::test]
async fn a_proposal_racing_a_membership_removal_waits_and_is_refused() {
    let world = World::new().await;
    let (job, approval) = world.pending_job(&world.recruiter.session).await;
    let mut holder = changing_access_of(&world, world.manager.id).await;
    repo::memberships::delete_for_user(&mut holder, world.manager.id)
        .await
        .unwrap();

    let result = release_once_waiting(
        &world,
        holder,
        world.propose_as(&world.manager.key, &job, &approval, "approve"),
    )
    .await;

    assert_eq!(result["isError"], true, "{result}");
    assert!(world.audit("mcp_gate_proposal.created").await.is_empty());
}

#[tokio::test]
async fn a_confirmation_racing_the_owners_demotion_refuses_their_own_submission() {
    let world = World::new().await;
    let (job, approval) = world.pending_job(&world.owner.session).await;
    let result = world
        .propose_as(&world.owner.key, &job, &approval, "approve")
        .await;
    let proposal = proposal_id(&result);
    let mut holder = changing_access_of(&world, world.owner.id).await;
    repo::users::update(&mut holder, world.owner.id, "Owner", OrgRole::Admin)
        .await
        .unwrap()
        .unwrap();

    let response = release_once_waiting(
        &world,
        holder,
        world.confirm(&world.owner.session, &proposal),
    )
    .await;

    assert_eq!(response.status, 403, "{}", response.text);
    assert!(
        response.text.contains("self-approval-not-allowed"),
        "{}",
        response.text
    );
    let status: String = sqlx::query_scalar("SELECT status FROM jobs WHERE id = $1")
        .bind(Uuid::parse_str(&job).unwrap())
        .fetch_one(&mut *world.system().await)
        .await
        .unwrap();
    assert_eq!(status, "pending_approval");
}

#[tokio::test]
async fn a_proposal_is_deleted_30_days_after_it_left_pending() {
    let world = World::new().await;
    let (job, approval) = world.pending_job(&world.recruiter.session).await;
    let proposal = world.propose(&job, &approval).await;
    let response = world.cancel(&world.manager.session, &proposal).await;
    assert_eq!(response.status, 204, "{}", response.text);
    let clock = world.app.clock.as_ref();
    let purge = || ats_core::gate_proposals::purge(&world.app.pool, clock);

    world
        .app
        .clock
        .advance(Duration::from_secs(30 * 24 * 60 * 60));
    assert_eq!(purge().await.unwrap(), 0);
    world.app.clock.advance(Duration::from_secs(1));
    assert_eq!(purge().await.unwrap(), 1);
}

/// Another organization's unit, job, approval, or proposal ID answers as one that does not
/// exist, and nothing of either organization changes.
#[tokio::test]
async fn no_proposal_reaches_another_organization() {
    let world = World::new().await;
    let (job, approval) = world.pending_job(&world.recruiter.session).await;
    let proposal = world.propose(&job, &approval).await;
    let (other, other_unit) = testing::create_organization(&world.app.pool, "other").await;
    let outsider = person(&world.app, other, "owner@other.example", OrgRole::Owner).await;
    let outsider = keyed(&world.app, outsider).await;

    for unit in [world.unit, other_unit] {
        let mut arguments = world.arguments(&job, &approval, "approve");
        arguments["business_unit_id"] = json!(unit.as_uuid());
        let result = tool(
            &world.app,
            &outsider.key,
            "ats_submit_human_gate_decision",
            arguments,
        )
        .await;
        assert_eq!(result["isError"], true, "{result}");
        assert_eq!(result["structuredContent"]["status"], 404, "{result}");
    }
    let response = world.confirm(&outsider.session, &proposal).await;
    assert_eq!(response.status, 404, "{}", response.text);
    let response = world.cancel(&outsider.session, &proposal).await;
    assert_eq!(response.status, 404, "{}", response.text);
    let listed = call(
        &world.app.router,
        "GET",
        "/v1/me/gate-proposals",
        &outsider.session,
        None,
    )
    .await;
    assert_eq!(listed.json()["items"], json!([]), "{}", listed.text);
    assert_eq!(world.status(&proposal).await, "pending");
    assert_eq!(world.audit("mcp_gate_proposal.created").await.len(), 1);
}
