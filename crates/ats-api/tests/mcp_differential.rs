//! MCP spec §9 S3 item 5 (§10): the same sequence of operations through REST, with each person's
//! session, and through `/mcp`, with each person's key, on two organizations built alike, gives
//! the same outcome at every step and the same rows at the end. A talent pool search, which
//! changes no domain row, must also find the same page through both doors.
//!
//! **The declared projection:** the rows of `jobs`, `job_openings`, `job_approvals`,
//! `applications`, `stage_transitions`, `stage_automation_runs`, and the `audit_logs` rows of the
//! operations themselves (`job.*`, `application.stage_moved` and `talent_pool.searched`), the
//! AI audit entries of the searches without their salted digests and chain, with the IDs the test knows
//! replaced by their names, other IDs and every timestamp blanked, and how the caller came
//! (`via`, `via_api_key_id`, `confirmed_proposal_id`) removed. That evidence is asserted apart.

mod common;
#[path = "../../ats-core/tests/talent_world/mod.rs"]
mod talent_world;

use std::cell::Cell;
use std::collections::HashMap;

use ats_core::auth::OrgRole;
use ats_core::auth::password::PasswordHasher;
use ats_core::auth::permissions::BusinessUnitRole;
use ats_core::ids::{BusinessUnitId, OrganizationId};
use ats_core::testing;
use proptest::prelude::*;
use proptest::test_runner::{Config, TestRunner};
use serde_json::{Value, json};
use uuid::Uuid;

use common::mcp::{PASSWORD, new_key, tool};
use common::{AuthApp, TestResponse, call, session_for, start_time};
use talent_world::{Profile, World};

/// What the AI audit entry of a search says about the call, without its digests and chain.
const AI_COLUMNS: [&str; 9] = [
    "candidate_id",
    "purpose",
    "feature",
    "llm_purpose",
    "provider",
    "model",
    "prompt_version",
    "weights",
    "actor",
];

const TABLES: [&str; 8] = [
    "jobs",
    "job_openings",
    "job_approvals",
    "applications",
    "stage_transitions",
    "stage_automation_runs",
    "audit_logs",
    "ai_scoring_audit_logs",
];

/// Recruits: creates and submits jobs, moves applications, and may not approve.
const SUBMITTER: usize = 0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Door {
    Rest,
    Mcp,
}

#[derive(Debug, Clone, Copy)]
enum Draft {
    Complete,
    TitleOnly,
    EmptyTitle,
    UnknownMember,
}

#[derive(Debug, Clone, Copy)]
enum Query {
    Text,
    Filtered,
    Empty,
    Blocked,
    ForgedCursor,
}

#[derive(Debug, Clone)]
enum Step {
    Create {
        actor: usize,
        draft: Draft,
    },
    /// Not an MCP mutation: through REST on both sides, so that there is something to decide.
    Submit {
        job: usize,
    },
    Move {
        actor: usize,
        application: usize,
        to: usize,
        stale_stage: bool,
        stale_revision: bool,
    },
    Decide {
        actor: usize,
        job: usize,
        approve: bool,
        comment: Option<bool>,
        unknown_approval: bool,
    },
    /// Not a mutation: it leaves audit rows.
    Search {
        actor: usize,
        query: Query,
        limit: u32,
        /// Ask with the cursor of the door's previous page.
        next: bool,
    },
    /// Not a mutation: it leaves the MCP-only audit row.
    Dossier {
        actor: usize,
        application: usize,
    },
}

fn step() -> impl Strategy<Value = Step> {
    let actor = 0..2usize;
    let draft = prop_oneof![
        3 => Just(Draft::Complete),
        1 => Just(Draft::TitleOnly),
        1 => Just(Draft::EmptyTitle),
        1 => Just(Draft::UnknownMember),
    ];
    let rarely = || prop::bool::weighted(0.15);
    prop_oneof![
        2 => (actor.clone(), draft).prop_map(|(actor, draft)| Step::Create { actor, draft }),
        2 => (0..16usize).prop_map(|job| Step::Submit { job }),
        4 => (actor.clone(), 0..8usize, 0..6usize, rarely(), rarely()).prop_map(
            |(actor, application, to, stale_stage, stale_revision)| Step::Move {
                actor, application, to, stale_stage, stale_revision,
            }),
        4 => (
            prop::bool::weighted(0.8), 0..16usize, any::<bool>(),
            prop::option::of(prop::bool::weighted(0.85)), rarely(),
        ).prop_map(|(manager, job, approve, comment, unknown_approval)| Step::Decide {
            actor: usize::from(manager), job, approve, comment, unknown_approval,
        }),
        2 => (
            actor.clone(),
            prop_oneof![
                4 => Just(Query::Text),
                2 => Just(Query::Filtered),
                1 => Just(Query::Empty),
                1 => Just(Query::Blocked),
                1 => Just(Query::ForgedCursor),
            ],
            1..4u32,
            any::<bool>(),
        ).prop_map(|(actor, query, limit, next)| Step::Search { actor, query, limit, next }),
        1 => (actor, 0..8usize)
            .prop_map(|(actor, application)| Step::Dossier { actor, application }),
    ]
}

struct Person {
    session: String,
    key: String,
}

struct Job {
    id: String,
    /// The latest submission's approval, decided or not.
    approval: Option<String>,
    pending: bool,
}

struct Application {
    id: String,
    candidate: String,
    job: usize,
}

struct Side {
    door: Door,
    org: OrganizationId,
    unit: BusinessUnitId,
    people: [Person; 2],
    jobs: Vec<Job>,
    applications: Vec<Application>,
    /// Per seeded job, its stages that a key may enter.
    stages: Vec<Vec<String>>,
    /// The `next_cursor` of the latest search that had one.
    cursor: Option<String>,
    /// Every page a search found, without its cursor.
    found: Vec<Value>,
    /// The IDs that have a counterpart on the other side.
    names: HashMap<String, String>,
}

/// How a step ended: success, or the Problem Details `type`, `status`, and `code`.
type Outcome = Option<(Value, Value, Value)>;

fn problem(details: &Value) -> Outcome {
    Some((
        details["type"].clone(),
        details["status"].clone(),
        details["code"].clone(),
    ))
}

fn rest(response: &TestResponse) -> Outcome {
    if response.status.is_success() {
        None
    } else {
        problem(&response.json())
    }
}

fn mcp(result: &Value) -> Outcome {
    if result["isError"] == false {
        None
    } else {
        problem(&result["structuredContent"])
    }
}

fn id_of(value: &Value) -> String {
    value["id"].as_str().expect("an id").to_owned()
}

fn job_content(draft: Draft) -> Value {
    match draft {
        Draft::Complete => json!({
            "title": "Data engineer",
            "description": "Build and run the services.",
            "contract_type": "full_time",
            "location_subdivision_code": "US-TX",
            "requirements_json": { "criteria": [
                { "name": "Rust", "weight": 100, "must_have": true },
            ] },
            "openings": [{}],
        }),
        Draft::TitleOnly => json!({ "title": "Analyst" }),
        Draft::EmptyTitle => json!({ "title": "" }),
        Draft::UnknownMember => json!({ "title": "Analyst", "status": "open" }),
    }
}

impl Side {
    fn name(&mut self, id: &str, name: String) {
        self.names.insert(id.to_owned(), name);
    }

    fn path(&self, suffix: &str) -> String {
        format!("/v1/business-units/{}{suffix}", self.unit)
    }

    async fn send(
        &self,
        app: &AuthApp,
        actor: usize,
        method: &str,
        suffix: &str,
        body: Option<Value>,
    ) -> TestResponse {
        let session = &self.people[actor].session;
        call(&app.router, method, &self.path(suffix), session, body).await
    }

    async fn ok(
        &self,
        app: &AuthApp,
        actor: usize,
        method: &str,
        suffix: &str,
        body: Option<Value>,
    ) -> Value {
        let response = self.send(app, actor, method, suffix, body).await;
        assert!(response.status.is_success(), "{suffix} {}", response.text);
        response.json()
    }

    async fn tool(&self, app: &AuthApp, actor: usize, name: &str, mut arguments: Value) -> Value {
        arguments["business_unit_id"] = json!(self.unit.as_uuid());
        tool(app, &self.people[actor].key, name, arguments).await
    }

    async fn submit(&mut self, app: &AuthApp, job: usize) -> Outcome {
        let suffix = format!("/jobs/{}/submit", self.jobs[job].id);
        let response = self.send(app, SUBMITTER, "POST", &suffix, None).await;
        if response.status.is_success() {
            let approval = id_of(&response.json()["pending_approval"]);
            let number = self.names.len();
            self.name(&approval, format!("approval-{number}"));
            self.jobs[job].approval = Some(approval);
            self.jobs[job].pending = true;
        }
        rest(&response)
    }

    fn add_job(&mut self, id: String) {
        self.name(&id, format!("job-{}", self.jobs.len()));
        self.jobs.push(Job {
            id,
            approval: None,
            pending: false,
        });
    }

    /// Two open jobs with applications and stage automations, and one draft ready to submit.
    async fn seed(app: &AuthApp, door: Door, slug: &str) -> Self {
        let (org, unit) = testing::create_organization(&app.pool, slug).await;
        let mut people = Vec::new();
        let mut names = HashMap::new();
        names.insert(org.as_uuid().to_string(), "organization".to_owned());
        names.insert(unit.to_string(), "unit".to_owned());
        for (name, role) in [
            ("submitter", BusinessUnitRole::Recruiter),
            ("approver", BusinessUnitRole::HiringManager),
        ] {
            let hash = app.passwords.hash(PASSWORD).unwrap();
            let email = format!("{name}@{slug}.example");
            let user =
                testing::insert_user(&app.pool, org, &email, OrgRole::Member, Some(&hash)).await;
            testing::insert_membership(&app.pool, org, user, unit, role).await;
            names.insert(user.as_uuid().to_string(), name.to_owned());
            let session = session_for(&app.pool, org, user).await;
            let (_, key) = new_key(app, &session).await;
            people.push(Person { session, key });
        }
        let approver = names
            .iter()
            .find(|(_, name)| *name == "approver")
            .map(|(id, _)| id.clone())
            .unwrap();
        let Ok(people) = <[Person; 2]>::try_from(people) else {
            panic!("two people");
        };
        let mut side = Self {
            door,
            org,
            unit,
            people,
            jobs: Vec::new(),
            applications: Vec::new(),
            stages: Vec::new(),
            cursor: None,
            found: Vec::new(),
            names,
        };

        for job in 0..3 {
            let body = job_content(Draft::Complete);
            let created = side.ok(app, SUBMITTER, "POST", "/jobs", Some(body)).await;
            side.add_job(id_of(&created));
            if job == 2 {
                break;
            }
            assert_eq!(side.submit(app, job).await, None);
            let approve = format!("/jobs/{}/approve", side.jobs[job].id);
            let body = json!({ "approval_id": side.jobs[job].approval });
            side.ok(app, 1, "POST", &approve, Some(body)).await;
            side.jobs[job].pending = false;

            let stages = format!("/jobs/{}/stages", side.jobs[job].id);
            let listed = side.ok(app, SUBMITTER, "GET", &stages, None).await;
            let mut open = Vec::new();
            for stage in listed["items"].as_array().unwrap() {
                let key = stage["default_key"].as_str().unwrap().to_owned();
                side.name(&id_of(stage), format!("stage-{job}-{key}"));
                if stage["category"] == "active" {
                    open.push(id_of(stage));
                }
            }
            let automations = json!({ "entry_automations": [
                { "type": "notify_users", "user_ids": [approver], "message": "Look" },
                { "type": "send_candidate_email", "subject": "Update", "body": "Thank you." },
            ] });
            let interview = format!("{stages}/{}", open[2]);
            // Automations name a colleague: the submitter holds `jobs.manage`.
            let saved = side
                .ok(app, SUBMITTER, "PATCH", &interview, Some(automations))
                .await;
            for (index, automation) in saved["entry_automations"]
                .as_array()
                .unwrap()
                .iter()
                .enumerate()
            {
                side.name(&id_of(automation), format!("automation-{job}-{index}"));
            }
            side.stages.push(open);
        }

        for (number, job) in [0, 0, 0, 1].into_iter().enumerate() {
            let body = json!({
                "full_name": format!("Candidate {number}"),
                "email": format!("candidate-{number}@example.com"),
            });
            let candidate = side
                .ok(app, SUBMITTER, "POST", "/candidates", Some(body))
                .await;
            let candidate = id_of(&candidate);
            let body = json!({ "candidate_id": candidate });
            let uri = format!("/jobs/{}/applications", side.jobs[job].id);
            let application = side.ok(app, SUBMITTER, "POST", &uri, Some(body)).await;
            let id = id_of(&application);
            side.name(&candidate, format!("candidate-{number}"));
            side.name(&id, format!("application-{number}"));
            side.applications.push(Application { id, candidate, job });
        }

        // The talent pool. Each profile ranks apart, so that no tie is broken by a random ID.
        let owner = ats_core::ids::UserId::new();
        let world = World::attach(app.pool.clone(), org, unit, owner, start_time());
        for (number, words) in [
            "engineer",
            "engineer engineer",
            "engineer engineer engineer",
        ]
        .into_iter()
        .enumerate()
        {
            let months = 12 * (i32::try_from(number).unwrap() + 1);
            let profile = Profile {
                words,
                months,
                ..Profile::default()
            };
            let candidate = world.profile(profile).await;
            side.name(&candidate.as_uuid().to_string(), format!("talent-{number}"));
        }
        side
    }

    async fn run(&mut self, app: &AuthApp, step: &Step, seen: &Seen) -> Outcome {
        match *step {
            Step::Create { actor, draft } => {
                let (outcome, body) = match self.door {
                    Door::Rest => {
                        let body = Some(job_content(draft));
                        let response = self.send(app, actor, "POST", "/jobs", body).await;
                        (rest(&response), response.json())
                    }
                    Door::Mcp => {
                        let result = self
                            .tool(app, actor, "ats_create_job_draft", job_content(draft))
                            .await;
                        (mcp(&result), result["structuredContent"].clone())
                    }
                };
                if outcome.is_none() {
                    self.add_job(id_of(&body));
                }
                outcome
            }
            Step::Submit { job } => self.submit(app, job % self.jobs.len()).await,
            Step::Move {
                actor,
                application,
                to,
                stale_stage,
                stale_revision,
            } => {
                let application = &self.applications[application % self.applications.len()];
                let (id, job) = (application.id.clone(), application.job);
                let card = self
                    .ok(app, SUBMITTER, "GET", &format!("/applications/{id}"), None)
                    .await;
                let current = card["stage_id"].as_str().unwrap().to_owned();
                // One choice past the job's own stages is a stage of the other job.
                let own = &self.stages[job];
                let to = own
                    .get(to % (own.len() + 1))
                    .unwrap_or(&self.stages[1 - job][1])
                    .clone();
                let from = if stale_stage {
                    own.iter().find(|stage| **stage != current).unwrap().clone()
                } else {
                    current
                };
                let revision = card["revision"].as_i64().unwrap() - i64::from(stale_revision);
                let mut body = json!({
                    "from_stage_id": from, "to_stage_id": to, "expected_revision": revision,
                });
                let outcome = match self.door {
                    Door::Rest => {
                        let uri = format!("/applications/{id}/move-stage");
                        rest(&self.send(app, actor, "POST", &uri, Some(body)).await)
                    }
                    Door::Mcp => {
                        body["application_id"] = json!(id);
                        mcp(&self
                            .tool(app, actor, "ats_move_application_stage", body)
                            .await)
                    }
                };
                if outcome.is_none() {
                    seen.moves.set(seen.moves.get() + 1);
                }
                outcome
            }
            Step::Decide {
                actor,
                job,
                approve,
                comment,
                unknown_approval,
            } => {
                // Mostly a job that waits for a decision, when there is one.
                let waiting: Vec<_> = (0..self.jobs.len())
                    .filter(|&job| self.jobs[job].pending)
                    .collect();
                let job = match waiting.len() {
                    count if count > 0 && job % 4 != 0 => waiting[job % count],
                    _ => job % self.jobs.len(),
                };
                let id = self.jobs[job].id.clone();
                let approval = match &self.jobs[job].approval {
                    Some(approval) if !unknown_approval => approval.clone(),
                    _ => Uuid::nil().to_string(),
                };
                let mut body = json!({ "approval_id": approval });
                if let Some(said) = comment {
                    body["comment"] = json!(if said { "Because." } else { "" });
                }
                let verb = if approve { "approve" } else { "reject" };
                let outcome = match self.door {
                    Door::Rest => {
                        let uri = format!("/jobs/{id}/{verb}");
                        rest(&self.send(app, actor, "POST", &uri, Some(body)).await)
                    }
                    Door::Mcp => {
                        body["gate"] = json!("job_approval");
                        body["job_id"] = json!(id);
                        body["decision"] = json!(verb);
                        let result = self
                            .tool(app, actor, "ats_submit_human_gate_decision", body)
                            .await;
                        match mcp(&result) {
                            None => {
                                seen.proposals.set(seen.proposals.get() + 1);
                                let uri = result["structuredContent"]["confirm_path"]
                                    .as_str()
                                    .unwrap();
                                let session = &self.people[actor].session;
                                let response = call(&app.router, "POST", uri, session, None).await;
                                if response.status.is_success() {
                                    seen.confirmed.set(seen.confirmed.get() + 1);
                                }
                                rest(&response)
                            }
                            refused => refused,
                        }
                    }
                };
                if outcome.is_none() {
                    self.jobs[job].pending = false;
                }
                outcome
            }
            Step::Search {
                actor,
                query,
                limit,
                next,
            } => {
                let mut body = match query {
                    Query::Text => json!({ "semantic_text": "engineer", "filter": {} }),
                    Query::Filtered => json!({
                        "semantic_text": "engineer",
                        "filter": { "experience": { "max_years": 2 } },
                    }),
                    Query::Empty => json!({ "semantic_text": "", "filter": {} }),
                    Query::Blocked => json!({ "semantic_text": "male only", "filter": {} }),
                    Query::ForgedCursor => json!({
                        "semantic_text": "engineer", "filter": {}, "cursor": "forged",
                    }),
                };
                body["limit"] = json!(limit);
                if next
                    && body["cursor"].is_null()
                    && let Some(cursor) = &self.cursor
                {
                    body["cursor"] = json!(cursor);
                }
                let (outcome, mut page) = match self.door {
                    Door::Rest => {
                        let suffix = "/talent-pool/search";
                        let response = self.send(app, actor, "POST", suffix, Some(body)).await;
                        (rest(&response), response.json())
                    }
                    Door::Mcp => {
                        let result = self.tool(app, actor, "ats_search_talent_pool", body).await;
                        (mcp(&result), result["structuredContent"].clone())
                    }
                };
                if outcome.is_none() {
                    let cursor = page.as_object_mut().unwrap().remove("next_cursor");
                    if let Some(Value::String(cursor)) = cursor {
                        self.cursor = Some(cursor);
                    }
                    if page["items"]
                        .as_array()
                        .is_some_and(|items| !items.is_empty())
                    {
                        seen.searches.set(seen.searches.get() + 1);
                    }
                    // The fixture draws each profile's address at random.
                    for item in page["items"].as_array_mut().unwrap() {
                        assert!(item["candidate"]["email"].is_string(), "{item}");
                        item["candidate"]["email"] = json!("<email>");
                    }
                    self.project(&mut page);
                    self.found.push(page);
                }
                outcome
            }
            Step::Dossier { actor, application } => {
                let application = &self.applications[application % self.applications.len()];
                let candidate = application.candidate.clone();
                match self.door {
                    Door::Rest => {
                        let uri = format!("/candidates/{candidate}");
                        let response = self.send(app, actor, "GET", &uri, None).await;
                        rest(&response)
                    }
                    Door::Mcp => {
                        let arguments = json!({ "candidate_id": candidate });
                        let outcome = mcp(&self
                            .tool(app, actor, "ats_get_candidate_dossier", arguments)
                            .await);
                        if outcome.is_none() {
                            seen.dossiers.set(seen.dossiers.get() + 1);
                        }
                        outcome
                    }
                }
            }
        }
    }

    /// The organization's rows of `table`, as they are stored.
    async fn rows(&self, app: &AuthApp, table: &str) -> Vec<Value> {
        let organization = json!(self.org.as_uuid());
        testing::snapshot(&app.pool, table)
            .await
            .iter()
            .map(|row| serde_json::from_str::<Value>(row).unwrap())
            .filter(|row| row["organization_id"] == organization)
            .collect()
    }

    /// The declared projection of the organization's rows, sorted.
    async fn projection(&self, app: &AuthApp) -> Vec<String> {
        let mut projected = Vec::new();
        for table in TABLES {
            for mut row in self.rows(app, table).await {
                if table == "audit_logs" {
                    let action = row["action"].as_str().unwrap();
                    if !(action.starts_with("job.")
                        || action == "application.stage_moved"
                        || action == "talent_pool.searched")
                    {
                        continue;
                    }
                }
                if table == "ai_scoring_audit_logs" {
                    row.as_object_mut()
                        .unwrap()
                        .retain(|column, _| AI_COLUMNS.contains(&column.as_str()));
                }
                self.project(&mut row);
                projected.push(format!("{table} {row}"));
            }
        }
        projected.sort();
        projected
    }

    fn project(&self, value: &mut Value) {
        match value {
            Value::Object(members) => {
                for key in ["via", "via_api_key_id", "confirmed_proposal_id"] {
                    members.remove(key);
                }
                members.values_mut().for_each(|value| self.project(value));
            }
            Value::Array(items) => items.iter_mut().for_each(|value| self.project(value)),
            Value::String(text) => {
                if Uuid::parse_str(text).is_ok() {
                    *text = self
                        .names
                        .get(text.as_str())
                        .cloned()
                        .unwrap_or_else(|| "<id>".to_owned());
                } else if text.parse::<jiff::Timestamp>().is_ok() {
                    "<time>".clone_into(text);
                }
            }
            _ => {}
        }
    }
}

/// What happened through `/mcp`.
#[derive(Default)]
struct Seen {
    moves: Cell<usize>,
    proposals: Cell<usize>,
    confirmed: Cell<usize>,
    dossiers: Cell<usize>,
    /// Searches that found someone.
    searches: Cell<usize>,
}

/// The MCP-only evidence of one side: proposals created, decisions that name their proposal, and
/// dossier reads.
async fn evidence(app: &AuthApp, side: &Side) -> [usize; 3] {
    let rows = side.rows(app, "audit_logs").await;
    let count = |matches: &dyn Fn(&Value) -> bool| rows.iter().filter(|row| matches(row)).count();
    [
        count(&|row| row["action"] == "mcp_gate_proposal.created"),
        count(&|row| row["details"]["confirmed_proposal_id"].is_string()),
        count(&|row| row["action"] == "candidate.dossier_read"),
    ]
}

#[test]
fn rest_and_mcp_have_the_same_effect() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let app = runtime.block_on(AuthApp::new());
    let case = Cell::new(0);
    let total = Seen::default();
    let mut runner = TestRunner::new(Config::with_cases(24));
    runner
        .run(&prop::collection::vec(step(), 1..=40), |steps| {
            case.set(case.get() + 1);
            runtime.block_on(async {
                let seen = Seen::default();
                let slug = |door: &str| format!("{door}-{}", case.get());
                let mut by_rest = Side::seed(&app, Door::Rest, &slug("rest")).await;
                let mut by_mcp = Side::seed(&app, Door::Mcp, &slug("mcp")).await;
                for (number, step) in steps.iter().enumerate() {
                    let expected = by_rest.run(&app, step, &Seen::default()).await;
                    let actual = by_mcp.run(&app, step, &seen).await;
                    prop_assert_eq!(actual, expected, "step {} {:?}", number, step);
                }
                prop_assert_eq!(&by_mcp.found, &by_rest.found);
                prop_assert_eq!(
                    by_mcp.projection(&app).await,
                    by_rest.projection(&app).await
                );
                prop_assert_eq!(evidence(&app, &by_rest).await, [0, 0, 0]);
                prop_assert_eq!(
                    evidence(&app, &by_mcp).await,
                    [
                        seen.proposals.get(),
                        seen.confirmed.get(),
                        seen.dossiers.get()
                    ]
                );
                total.moves.set(total.moves.get() + seen.moves.get());
                total
                    .confirmed
                    .set(total.confirmed.get() + seen.confirmed.get());
                total
                    .dossiers
                    .set(total.dossiers.get() + seen.dossiers.get());
                total
                    .searches
                    .set(total.searches.get() + seen.searches.get());
                Ok(())
            })
        })
        .unwrap();
    // The property compared real effects, not only refusals.
    assert!(total.moves.get() > 0, "no move succeeded");
    assert!(total.confirmed.get() > 0, "no decision was confirmed");
    assert!(total.dossiers.get() > 0, "no dossier was read");
    assert!(total.searches.get() > 0, "no search found anyone");
}
